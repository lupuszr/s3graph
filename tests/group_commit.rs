use anyhow::Result;
use s3graph::{
    query::Answer,
    tx::{Commit, Conflict, Database, GroupUpdate, InsertFilter, RequestError},
};

fn update<'a>(id: &'a str, text: &'a str) -> GroupUpdate<'a> {
    GroupUpdate::Sparql { id, text }
}

const SEED: &str = "INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }";
const DELETE: &str = "DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:p> 1 } }";
const INCREMENT: &str = "DELETE { GRAPH <urn:g> { <urn:s> <urn:p> ?n } }
    INSERT { GRAPH <urn:g> { <urn:s> <urn:p> ?next } }
    WHERE { GRAPH <urn:g> { <urn:s> <urn:p> ?n } BIND(?n+1 AS ?next) }";

fn check(db: &Database, version: u64, n: u64) -> Result<()> {
    let q = format!("ASK {{ GRAPH <urn:g> {{ <urn:s> <urn:p> {n} }} }}");
    assert_eq!(db.snapshot(Some(version))?.query(&q)?, Answer::Ask(true));
    Ok(())
}

#[test]
fn one_publication_preserves_all_versions_and_receipts() -> Result<()> {
    for mut filter in [
        None,
        Some(InsertFilter::new(0)),
        Some(InsertFilter::new(1 << 20)),
    ] {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let old = db.snapshot(None)?;
        let requests = [
            update("seed", SEED),
            update("same", SEED),
            update("seed", SEED),
            update("inc", INCREMENT),
            update("inc", SEED),
            update("bad", "INSERT DATA { <urn:s>"),
            update("again", INCREMENT),
            GroupUpdate::NQuads {
                id: "nq",
                bytes: b"<urn:a> <urn:p> <urn:z> .\n",
            },
            GroupUpdate::NQuads {
                id: "bad-nq",
                bytes: b"broken",
            },
            update("clear", "CLEAR GRAPH <urn:g>"),
            update("reinsert", SEED),
        ];
        let out = db.begin_group()?.commit(&requests, filter.as_mut())?;
        assert_eq!(db.io().head_puts, 1);
        assert_eq!(
            out.iter()
                .map(|r| r.as_ref().ok().map(|c| c.version))
                .collect::<Vec<_>>(),
            [
                Some(1),
                Some(2),
                Some(1),
                Some(3),
                None,
                None,
                Some(4),
                Some(5),
                None,
                Some(6),
                Some(7)
            ]
        );
        assert!(out[2].as_ref().unwrap().replayed);
        assert!(matches!(
            out[4].as_ref().unwrap_err().downcast_ref(),
            Some(RequestError::RequestIdMismatch)
        ));
        assert!(
            out[5]
                .as_ref()
                .unwrap_err()
                .is::<spargebra::SparqlSyntaxError>()
        );
        assert!(matches!(
            out[8].as_ref().unwrap_err().downcast_ref(),
            Some(RequestError::InvalidNQuads)
        ));
        assert_eq!(
            old.query("ASK { GRAPH ?g { ?s ?p ?o } }")?,
            Answer::Ask(false)
        );
        assert_eq!(db.snapshot(None)?.version, 7);
        let times = (1..=7)
            .map(|v| Ok(db.snapshot(Some(v))?.timestamp_micros.unwrap()))
            .collect::<Result<Vec<_>>>()?;
        assert!(times.windows(2).all(|a| a[0] < a[1]));
        assert_eq!(db.snapshot_at(times[2])?.version, 3);
        check(&db, 1, 1)?;
        check(&db, 3, 2)?;
        check(&db, 4, 3)?;
        assert_eq!(
            db.snapshot(Some(6))?
                .query("ASK { GRAPH <urn:g> { ?s ?p ?o } }")?,
            Answer::Ask(false)
        );
        check(&db, 7, 1)?;
        assert_eq!(
            db.snapshot(None)?
                .query("ASK { <urn:a> <urn:p> <urn:z> }")?,
            Answer::Ask(true)
        );
        assert_eq!(db.activity(1)?.graphs["urn:g"].quads, Some(1));
        drop(old);
        let db = Database::local(dir.path())?;
        let replay = db.begin_group()?.commit(&requests, filter.as_mut())?;
        assert!(replay.iter().flatten().all(|c| c.replayed));
        assert_eq!(db.io().head_puts, 0);
        assert!(db.update("inc", INCREMENT)?.replayed);
        assert_eq!(db.restore("restore", 4)?.version, 8);
        check(&db, 8, 3)?;
        assert_eq!(db.gc(5)?.oldest, 4);
        check(&db, 4, 3)?;
        assert!(db.snapshot(Some(3)).is_err());
        assert!(db.update("seed", SEED)?.replayed);
    }
    Ok(())
}

#[test]
fn conflict_restarts_membership_and_where_on_the_new_base() -> Result<()> {
    for mut filter in [
        None,
        Some(InsertFilter::new(0)),
        Some(InsertFilter::new(1 << 20)),
    ] {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let other = Database::local(dir.path())?;
        db.update("seed", SEED)?;
        let stale = db.begin_group()?;
        assert!(other.gc(1).is_err());
        other.update("erase", DELETE)?;
        let requests = [update("reinsert", SEED), update("inc", INCREMENT)];
        assert!(
            stale
                .commit(&requests, filter.as_mut())
                .unwrap_err()
                .is::<Conflict>()
        );
        assert_eq!(db.io().conflicts, 1);
        assert_eq!(db.snapshot(None)?.version, 2);
        assert_eq!(
            db.snapshot(None)?
                .query("ASK { GRAPH <urn:g> { ?s ?p ?o } }")?,
            Answer::Ask(false)
        );
        let results = db
            .begin_group()?
            .commit(&requests, filter.as_mut())?
            .into_iter()
            .collect::<Result<Vec<Commit>>>()?;
        assert!(results.iter().all(|c| !c.replayed));
        check(&db, 3, 1)?;
        check(&db, 4, 2)?;
        db.gc(2)?;
        check(&db, 3, 1)?;
    }
    Ok(())
}

#[test]
fn rejected_request_cannot_leak_partial_changes_or_consume_an_id() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let requests = [
        update(
            "failed",
            "INSERT DATA { <urn:partial> <urn:p> 1 }; DROP GRAPH <urn:missing>",
        ),
        update("failed", SEED),
        update("ok", INCREMENT),
    ];
    let out = db.begin_group()?.commit(&requests, None)?;
    assert!(out[0].is_err());
    assert_eq!(out[1].as_ref().unwrap().version, 1);
    check(&db, 2, 2)?;
    assert_eq!(
        db.snapshot(None)?.query("ASK { <urn:partial> ?p ?o }")?,
        Answer::Ask(false)
    );
    assert_eq!(db.io().head_puts, 1);
    assert!(db.begin_group()?.commit(&[], None)?.is_empty());
    assert_eq!(db.io().head_puts, 1);
    Ok(())
}
