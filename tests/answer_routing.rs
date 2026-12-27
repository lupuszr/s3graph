use anyhow::Result;
use s3graph::{
    planner::VectorMetrics,
    query::Answer,
    reader::{Interleaved, Reader, SectionFilters},
    tx::{
        Database,
        projection::{Hit, Statement, TripleContext},
    },
};
use std::sync::Arc;

fn bank(rd: &Reader) -> Result<Arc<Interleaved>> {
    let mut filters = vec![];
    for i in 0..rd.catalog.segment_count() {
        for s in rd.catalog.sections(i) {
            let f = rd.section(i, s).section_filters()?;
            let (mut b, pin) = f.scratch();
            filters.push(SectionFilters::from_scratch(&b, pin)?);
            b[16] ^= 1;
            assert!(SectionFilters::from_scratch(&b, pin).is_err());
        }
    }
    assert!(Interleaved::build(rd, std::iter::empty(), usize::MAX).is_err());
    Ok(Arc::new(Interleaved::build(
        rd,
        filters.into_iter().map(Ok),
        1 << 20,
    )?))
}
fn rows(rd: &Reader, query: &str) -> Result<Vec<Vec<Option<String>>>> {
    let Answer::Select { mut rows, .. } = rd.query(query)? else {
        anyhow::bail!("expected SELECT")
    };
    rows.sort();
    Ok(rows)
}
#[test]
fn role_dispatch_survives_masks_scope_and_duplicates_but_rejects_stale_slots() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "one",
        r#"INSERT DATA {
        <urn:a> <urn:p> <urn:x> .
        GRAPH <urn:g> {<urn:a> <urn:p> <urn:x>, <urn:y> ; <urn:z> "ok"@en .}
        GRAPH <urn:h> {<urn:a> <urn:p> <urn:y>.}
    }"#,
    )?;
    db.update(
        "two",
        "INSERT DATA {GRAPH <urn:g> {<urn:a> <urn:p> <urn:y> . <urn:x> <urn:p> <urn:b>}}",
    )?;
    db.update(
        "delete",
        "DELETE DATA {GRAPH <urn:g> {<urn:a> <urn:p> <urn:x>}}",
    )?;
    let mut snap = db.snapshot(None)?;
    let index = bank(&snap.reader)?;
    let queries = [
        "SELECT * WHERE { GRAPH ?g { <urn:a> <urn:p> ?o } }",
        "SELECT * WHERE { GRAPH <urn:g> { ?s ?p <urn:x> } }",
        "SELECT * WHERE { GRAPH <urn:g> { <urn:a> ?p \"ok\"@en } }",
        "SELECT * WHERE { GRAPH <urn:g> { <urn:x> ?p ?o } }",
        "SELECT * FROM <urn:g> FROM <urn:h> WHERE { ?s <urn:p> ?o }",
        "SELECT * WHERE { ?s ?p <urn:x> }",
        "SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }",
    ];
    let expected = queries
        .iter()
        .map(|q| rows(&snap.reader, q))
        .collect::<Result<Vec<_>>>()?;
    assert_eq!(expected[0].len(), 2);
    assert!(expected[1].is_empty());
    let mut file = vec![];
    let digest = index.write_prepared(&mut file)?;
    let bytes = bytes::Bytes::from(file);
    let reopened = Interleaved::from_prepared(&snap.reader, bytes.clone(), digest, index.bytes())?;
    for bank in [index.clone(), Arc::new(reopened)] {
        snap.reader.set_interleaved(Some(bank))?;
        snap.reader.replay();
        for (query, expected) in queries.iter().zip(&expected) {
            assert_eq!(&rows(&snap.reader, query)?, expected);
        }
        assert!(snap.reader.metrics().ibf_probes > 0);
    }
    db.update(
        "later",
        "INSERT DATA {GRAPH <urn:g> {<urn:c> <urn:p> <urn:added>}}",
    )?;
    let mut later = db.snapshot(None)?;
    assert!(Interleaved::from_prepared(&later.reader, bytes, digest, 1 << 20).is_err());
    assert!(later.reader.set_interleaved(Some(index)).is_err());
    assert_eq!(
        rows(
            &later.reader,
            "SELECT * WHERE {GRAPH <urn:g> {?s ?p <urn:added>}}"
        )?
        .len(),
        1
    );
    Ok(())
}

fn seed(s: &str, p: &str, o: &str, score: f64) -> Result<Hit> {
    Ok(Hit {
        iri: format!("urn:hit:{score}"),
        graph: "urn:g".into(),
        score,
        cosine: score,
        context: TripleContext {
            statement: Statement {
                subject: s.parse()?,
                predicate: p.parse()?,
                object: o.parse()?,
            },
            text: String::new(),
            dependencies: vec![],
        },
    })
}
#[test]
fn lazy_stops_only_after_success_and_batch_keeps_two_hop_answers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("seed","INSERT DATA {GRAPH <urn:g> {<urn:Mira> <urn:birthPlace> <urn:Town> . <urn:Town> <urn:country> <urn:Old>, <urn:New> . <urn:Book> <urn:author> <urn:Mira>}}")?;
    db.update(
        "more",
        "INSERT DATA {GRAPH <urn:g> {<urn:Town> <urn:country> <urn:New>,<urn:Another>}}",
    )?;
    db.update(
        "mask",
        "DELETE DATA {GRAPH <urn:g> {<urn:Town> <urn:country> <urn:Old>}}",
    )?;
    let mut snap = db.snapshot(None)?;
    let rd = &mut snap.reader;
    let seeds = [
        seed("<urn:Mira>", "<urn:birthPlace>", "<urn:Town>", 0.92)?,
        seed("<urn:Book>", "<urn:author>", "<urn:Mira>", 0.85)?,
    ];
    let question = "Which country was Mira born in?";
    let plan = |rd: &Reader, q: &str, seeds: &[Hit]| {
        rd.answer_from_hits(q, seeds, &[], &mut VectorMetrics::default())
    };
    let base = plan(rd, question, &seeds)?;
    assert_eq!(base[0].answers.len(), 2);
    rd.set_interleaved(Some(bank(rd)?))?;
    rd.set_answer_expansion(true, true);
    rd.replay();
    let found = plan(rd, question, &seeds)?;
    assert_eq!(found[0].answers, base[0].answers);
    assert_eq!(found[0].sparql, base[0].sparql);
    assert_eq!(rd.metrics().expansion_batches, 1);
    assert_eq!(rd.metrics().lazy_exits, 0);
    rd.replay();
    let one = plan(rd, "Who wrote Book?", &seeds[1..])?;
    assert_eq!(one[0].answers[0].to_string(), "<urn:Mira>");
    assert_eq!(rd.metrics().lazy_exits, 1);
    assert_eq!(rd.metrics().expansion_batches, 0);
    rd.replay();
    // A place is not a time even when the root and relation are strong.
    let _ = plan(rd, "When was Mira born?", &seeds[..1])?;
    assert_eq!(rd.metrics().lazy_exits, 0);
    rd.replay();
    let absent = seed("<urn:Absent>", "<urn:author>", "<urn:Mira>", 0.9)?;
    let _ = plan(rd, "Who wrote Absent?", &[absent])?;
    assert_eq!(rd.metrics().lazy_exits, 0);
    Ok(())
}

fn entities(
    rd: &Reader,
    terms: &[&str],
    bytes: usize,
) -> Result<Arc<s3graph::reader::EntityIndex>> {
    Ok(Arc::new(s3graph::reader::EntityIndex::build(
        rd,
        terms.iter().map(|n| oxrdf::NamedNode::new(*n).unwrap()),
        bytes,
    )?))
}

#[test]
fn entity_routes_preserve_role_masks_scope_and_unindexed_fallback() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "first",
        r#"INSERT DATA {
        <urn:x> <urn:p> <urn:a> .
        GRAPH <urn:g> {<urn:x> <urn:p> <urn:a>, <urn:b> . <urn:a> <urn:q> <urn:x> .}
        GRAPH <urn:h> {<urn:x> <urn:p> "hi"@en .}
    }"#,
    )?;
    db.update("next",r#"INSERT DATA {GRAPH <urn:g> { <urn:c> <urn:z> "7" . <urn:x> <urn:p> <urn:b> . <urn:b> <urn:q> <urn:x> }}"#)?;
    let mut old = db.snapshot(None)?;
    let names = ["urn:x", "urn:x", "urn:b", "urn:absent", "urn:q"];
    assert!(entities(&old.reader, &names, 1).is_err());
    let raw = entities(&old.reader, &names, 1 << 20)?;
    old.reader.set_interleaved(Some(bank(&old.reader)?))?;
    let idx = entities(&old.reader, &names, 1 << 20)?;
    assert_eq!(idx.postings(), raw.postings());
    assert!(idx.postings() > 3 && idx.bytes() <= 1 << 20);
    db.update(
        "mask",
        "DELETE DATA {GRAPH <urn:g> {<urn:x> <urn:p> <urn:b>}}",
    )?;
    let mut next = db.snapshot(None)?;
    let queries = [
        "SELECT * WHERE {GRAPH ?g {<urn:x> ?p ?o}}",
        "SELECT * WHERE {GRAPH <urn:g> {?s ?p <urn:x>}}",
        "SELECT * WHERE {GRAPH <urn:g> {<urn:x> ?p <urn:b>}}",
        "SELECT * WHERE {GRAPH <urn:g> {?s <urn:q> <urn:x>}}",
        "SELECT * WHERE {GRAPH <urn:g> {<urn:c> ?p ?o}}",
        "SELECT * WHERE {GRAPH <urn:g> {<urn:q> ?p ?o}}",
        "SELECT * WHERE {<urn:x> <urn:p> ?o}",
        "SELECT * WHERE {GRAPH ?g {?s ?p <urn:absent>}}",
    ];
    let expected = queries
        .iter()
        .map(|q| rows(&next.reader, q))
        .collect::<Result<Vec<_>>>()?;
    assert!(expected[2].is_empty());
    next.reader.set_entity_index(Some(idx.clone()))?;
    next.reader.replay();
    for (q, answers) in queries.iter().zip(expected) {
        assert_eq!(rows(&next.reader, q)?, answers);
    }
    assert!(next.reader.metrics().entity_page_routes > 0);
    old.reader.set_entity_index(Some(raw))?;
    assert_eq!(rows(&old.reader, queries[2])?.len(), 1);
    db.update(
        "fresh",
        "INSERT DATA {GRAPH <urn:g> {<urn:absent> <urn:p> <urn:z>}}",
    )?;
    let mut newer = db.snapshot(None)?;
    assert!(newer.reader.set_entity_index(Some(idx)).is_err());
    assert_eq!(
        rows(
            &newer.reader,
            "SELECT * WHERE {GRAPH <urn:g> {<urn:absent> ?p ?o}}"
        )?
        .len(),
        1
    );
    Ok(())
}

#[test]
fn routed_pages_retain_a_prefix_crossing_multiple_leaves() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut data = String::from("INSERT DATA {GRAPH <urn:g> {<urn:a> <urn:p> <urn:b> . ");
    for n in 0..5600 {
        data.push_str(&format!(
            "<urn:focus> <urn:p> <urn:v{n}> . <urn:v{n}> <urn:q> <urn:focus> . "
        ));
    }
    data.push_str("}}");
    db.update("many", &data)?;
    let mut s = db.snapshot(None)?;
    s.reader
        .set_entity_index(Some(entities(&s.reader, &["urn:focus"], 1 << 20)?))?;
    for pat in [
        "<urn:focus> <urn:p> ?o",
        "?s ?p <urn:focus>",
        "<urn:focus> ?p ?o",
    ] {
        let q = format!("SELECT * WHERE {{GRAPH <urn:g> {{{pat}}}}}");
        assert_eq!(rows(&s.reader, &q)?.len(), 5600);
    }
    assert!(s.reader.metrics().entity_page_routes >= 3);
    Ok(())
}

#[test]
fn direct_first_prefers_covered_relations_and_falls_back_on_ambiguity() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("first","INSERT DATA {GRAPH <urn:g> {<urn:Book> <urn:author> <urn:Mira>, <urn:Lena> . <urn:Mira> <urn:birthPlace> <urn:Town> . <urn:Town> <urn:country> <urn:Land> .}}")?;
    let mut snap = db.snapshot(None)?;
    let rd = &mut snap.reader;
    rd.set_direct_first(true);
    let author = seed("<urn:Book>", "<urn:author>", "<urn:Mira>", 0.9)?;
    let reverse = seed("<urn:Other>", "<urn:author>", "<urn:Book>", 0.899)?;
    let mut m = VectorMetrics::default();
    let plans = rd.answer_from_hits(
        "Who wrote Book?",
        std::slice::from_ref(&author),
        &[],
        &mut m,
    )?;
    assert_eq!(plans[0].answers.len(), 2);
    assert_eq!((m.direct_exits, m.expansion_reads), (1, 0));
    let mut m = VectorMetrics::default();
    rd.answer_from_hits("Who wrote Book?", &[author, reverse], &[], &mut m)?;
    assert_eq!(m.direct_exits, 0);
    assert!(m.plan_probes > 0);
    let mut m = VectorMetrics::default();
    let town = seed("<urn:Mira>", "<urn:birthPlace>", "<urn:Town>", 0.82)?;
    let p = rd.answer_from_hits("Which country was Mira born in?", &[town], &[], &mut m)?;
    assert_eq!(m.direct_exits, 0);
    assert_eq!(p[0].answers[0].to_string(), "<urn:Land>");
    Ok(())
}

#[test]
fn zipper_stops_only_speculation_and_verifies_the_whole_result() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    for i in 0..5 {
        db.update(
            &format!("part{i}"),
            &format!("INSERT DATA {{GRAPH <urn:g> {{<urn:Book> <urn:author> <urn:Person{i}>}}}}"),
        )?;
    }
    let seeds = [seed("<urn:Book>", "<urn:author>", "<urn:Person0>", 0.9)?];
    for n in [0, 1, 2] {
        let mut snap = db.snapshot(None)?;
        let rd = &mut snap.reader;
        rd.set_expansion_budget(Some(n));
        rd.set_answer_expansion(false, true);
        rd.replay();
        let mut m = VectorMetrics::default();
        let plans = rd.answer_from_hits("Who wrote Book?", &seeds, &[], &mut m)?;
        assert_eq!(plans[0].answers.len(), 5);
        assert_eq!(m.expansion_stops, 1);
        assert_eq!(m.expansion_reads, n);
        assert_eq!(rd.metrics().reads, m.expansion_reads + m.verification_reads);
        assert_eq!(rd.metrics().bytes, m.expansion_bytes + m.verification_bytes);
        assert_eq!(rd.metrics().gets, 0);
        assert_eq!(rows(rd, &plans[0].sparql)?.len(), 5);
    }
    let mut snap = db.snapshot(None)?;
    snap.reader.set_expansion_budget(Some(2));
    snap.reader.set_read_limits(s3graph::reader::ReadLimits {
        reads: 0,
        ..Default::default()
    });
    assert!(
        snap.reader
            .answer_from_hits(
                "Who wrote Book?",
                &seeds,
                &[],
                &mut VectorMetrics::default()
            )
            .is_err()
    );
    Ok(())
}

#[test]
fn prepared_directory_preserves_routes_and_rejects_corruption_or_a_different_db() -> Result<()> {
    use s3graph::reader::EntityIndex;
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "a",
        "INSERT DATA { <urn:s> <urn:p> <urn:o> . <urn:o> <urn:q> <urn:s> }",
    )?;
    db.update(
        "b",
        "INSERT DATA {GRAPH <urn:g> { <urn:s> <urn:p> <urn:o> }}",
    )?;
    let mut snap = db.snapshot(None)?;
    let idx = entities(&snap.reader, &["urn:s", "urn:o", "urn:absent"], 1 << 20)?;
    let wire = idx.prepared_bytes()?;
    let digest = |b: &[u8]| <[u8; 32]>::from(Sha256::digest(b));
    let decode = |b: &[u8], budget| EntityIndex::from_prepared(&snap.reader, b, digest(b), budget);
    let loaded = decode(&wire, 1 << 20)?;
    assert_eq!(loaded.terms(), 3);
    assert_eq!(idx.postings(), loaded.postings());
    assert_eq!(loaded.prepared_bytes()?, wire);
    assert!(decode(&wire, 1).is_err());
    assert!(EntityIndex::from_prepared(&snap.reader, &wire, [0; 32], 1 << 20).is_err());
    for end in 0..wire.len() {
        assert!(decode(&wire[..end], 1 << 20).is_err())
    }
    let mut extra = wire.clone();
    extra.push(0);
    assert!(decode(&extra, 1 << 20).is_err());
    let q = "SELECT ?s WHERE {GRAPH <urn:g> { ?s <urn:p> <urn:o> }}";
    let expected = rows(&snap.reader, q)?;
    snap.reader.set_entity_index(Some(Arc::new(loaded)))?;
    assert_eq!(rows(&snap.reader, q)?, expected);
    db.update("c", "INSERT DATA { <urn:t> <urn:q> <urn:o> }")?;
    assert!(
        EntityIndex::from_prepared(&db.snapshot(None)?.reader, &wire, digest(&wire), 1 << 20)
            .is_err()
    );
    Ok(())
}
