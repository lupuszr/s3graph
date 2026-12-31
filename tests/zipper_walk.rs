use anyhow::Result;
use oxrdf::{NamedNode, Term};
use s3graph::{
    tx::Database,
    zipper::{
        GraphCursor, Ontology, SearchBudget, SemanticZipper, Source, Stop,
        decision::{Decision, DecisionModel, Request},
    },
};
use std::{collections::HashSet, sync::Mutex, time::Duration};

const T: Duration = Duration::from_secs(3);
const G: &str = "urn:one";
fn iri(s: &str) -> NamedNode {
    NamedNode::new(format!("urn:{s}")).unwrap()
}
fn fixture() -> Result<(tempfile::TempDir, s3graph::tx::GraphDatabase)> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.into_graph_store()?;
    let mut body = String::new();
    for i in 0..139 {
        body.push_str(&format!(
            "<urn:a> <urn:group> <urn:b{i:03}> . <urn:b{i:03}> <urn:source> <urn:a> . "
        ));
    }
    for i in 0..71 {
        body.push_str(&format!("<urn:a> <urn:z{i:03}> \"{i}\" . "));
    }
    db.update("start",&format!("INSERT DATA {{ GRAPH <urn:one> {{ {body} }} GRAPH <urn:other> {{ <urn:a> <urn:foreign> <urn:outside> }} }}"))?;
    db.update(
        "append",
        r#"INSERT DATA { GRAPH <urn:one> {
      <urn:a> <urn:group> <urn:b000>, <urn:b139> ; <urn:last> "end"@en ; <urn:gone> "deleted" .
      <urn:parent> <urn:reverse> <urn:a> .
    }}"#,
    )?;
    db.update(
        "mask",
        r#"DELETE DATA { GRAPH <urn:one> {
      <urn:a> <urn:gone> "deleted" ; <urn:z038> "38" ; <urn:group> <urn:b041> .
      <urn:b120> <urn:source> <urn:a> .
    }}"#,
    )?;
    Ok((dir, db))
}

fn exercise(source: Source<'_>) -> Result<()> {
    let mut c = GraphCursor::new(
        source,
        iri("a"),
        SearchBudget {
            fanout: 17,
            max_probes: 64,
            ..Default::default()
        },
    )?;
    let mut expected = (0..71)
        .filter(|i| *i != 38)
        .map(|i| iri(&format!("z{i:03}")))
        .collect::<Vec<_>>();
    expected.extend([iri("group"), iri("last")]);
    expected.sort();
    assert_eq!(c.outgoing_predicates(T)?, expected);
    assert_eq!(c.incoming_predicates(T)?, [iri("reverse"), iri("source")]);
    let mut rows = c.follow(&iri("group"), T)?;
    assert_eq!(rows.len(), 17);
    c.enter(&rows[0])?;
    assert_ne!(c.node(), &iri("a"));
    let _ = c.incoming_predicates(T)?;
    assert!(c.back());
    assert!(!c.back());
    assert!(c.expand(Duration::ZERO).is_err());
    while let Some(page) = c.expand(T)? {
        assert!(page.len() <= 17);
        rows.extend(page);
    }
    assert_eq!(rows.len(), 139);
    assert_eq!(
        rows.iter().map(|x| x.end().clone()).collect::<HashSet<_>>(),
        (0..140)
            .filter(|i| *i != 41)
            .map(|i| Term::from(iri(&format!("b{i:03}"))))
            .collect()
    );
    let mut rev = c.follow_inverse(&iri("source"), T)?;
    while let Some(page) = c.expand(T)? {
        rev.extend(page)
    }
    assert_eq!(rev.len(), 138);
    assert_eq!(
        rev.iter().map(|x| x.end().clone()).collect::<HashSet<_>>(),
        (0..139)
            .filter(|i| *i != 120)
            .map(|i| Term::from(iri(&format!("b{i:03}"))))
            .collect()
    );
    let literal = c.follow(&iri("last"), T)?;
    assert_eq!(literal[0].end().to_string(), "\"end\"@en");
    assert!(c.enter(&literal[0]).is_err());
    c.focus(iri("absent"));
    assert!(c.expand(T)?.is_none());
    assert!(c.outgoing_predicates(T)?.is_empty());
    Ok(())
}
#[test]
fn masks_local_ids_continuations_and_retained_snapshot() -> Result<()> {
    let (_dir, db) = fixture()?;
    let snapshot = db.read(None)?;
    db.update("clear", "CLEAR GRAPH <urn:one>")?;
    exercise(Source::local(&snapshot.reader, G)?)?;
    let now = db.read(None)?;
    let mut c = GraphCursor::new(
        Source::local(&now.reader, G)?,
        iri("a"),
        SearchBudget::default(),
    )?;
    assert!(c.outgoing_predicates(T)?.is_empty());
    Ok(())
}
#[test]
fn pinned_http_graph_has_the_same_inventory_and_pages() -> Result<()> {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
    };
    struct Server(std::process::Child);
    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let (dir, db) = fixture()?;
    let v = db
        .update("marker", "INSERT DATA { <urn:irrelevant> <urn:x> <urn:y> }")?
        .version;
    db.update("clear", "CLEAR GRAPH <urn:one>")?;
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_s3graph"))
            .arg("serve")
            .arg(dir.path())
            .args(["--bind", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut line = String::new();
    BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut line)?;
    let url = format!(
        "{}/sparql",
        line.trim().strip_prefix("Listening on ").unwrap()
    );
    exercise(Source::http(&url, v, G)?)
}
#[test]
fn budget_pause_resumes_one_page_without_rereading_the_previous_page() -> Result<()> {
    let (_dir, db) = fixture()?;
    let snap = db.read(None)?;
    let mut c = GraphCursor::new(
        Source::local(&snap.reader, G)?,
        iri("a"),
        SearchBudget {
            fanout: 1,
            max_probes: 1,
            ..Default::default()
        },
    )?;
    let first = c.follow(&iri("group"), T)?;
    let calls = snap.reader.metrics().calls;
    assert_eq!(c.expand(T).unwrap_err().downcast::<Stop>()?, Stop::Probes);
    c.grant_probes(1)?;
    let second = c.expand(T)?.unwrap();
    assert_ne!(first[0].end(), second[0].end());
    assert_eq!(snap.reader.metrics().calls, calls);
    let mut tiny = GraphCursor::new(
        Source::local(&snap.reader, G)?,
        iri("a"),
        SearchBudget {
            max_memory: 20,
            ..Default::default()
        },
    )?;
    assert_eq!(
        tiny.outgoing_predicates(T)
            .unwrap_err()
            .downcast::<Stop>()?,
        Stop::Memory
    );
    Ok(())
}

#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);
impl DecisionModel for Recorder {
    fn decide(&self, r: &Request, _: Duration) -> Result<Decision> {
        assert!(r.check.is_none());
        assert!((2..=12).contains(&r.paths.len()));
        self.0.lock().unwrap().extend(r.paths.clone());
        let mut probabilities = vec![0.; r.paths.len()];
        let target = r.paths.iter().position(|x| x.contains("<-[reverse]"));
        if let Some(i) = target {
            probabilities[i] = 1.;
        }
        Ok(Decision::Choice {
            probabilities,
            abstain: if target.is_none() { 1. } else { 0. },
        })
    }
}

#[test]
fn direction_model_sees_late_and_inverse_options_before_reading_values() -> Result<()> {
    let (_dir, db) = fixture()?;
    let snap = db.read(None)?;
    let schema = Ontology::new(&[]);
    let judge = Recorder::default();
    let mut z = SemanticZipper::new(
        "What is connected to a?",
        &[],
        &[],
        vec![Source::local(&snap.reader, G)?],
        SearchBudget {
            fanout: 1,
            beam: 4,
            max_probes: 2,
            max_depth: 1,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?
    .with_predicates()?
    .with_direction_model(&judge, 1, true)?;
    z.focus(iri("a"));
    assert_eq!(z.think(T)?.stop, Stop::Probes);
    assert!(judge.0.lock().unwrap().is_empty());
    z.grant_probes(1)?;
    let answer = z.think(T)?;
    assert_eq!(answer.stop, Stop::Probes);
    let stats = z.direction_stats().unwrap();
    assert_eq!(stats.predicates, 74);
    assert_eq!(stats.model_options, 74);
    assert_eq!(stats.followed_choices, 1);
    assert_eq!(stats.pages, 1);
    assert_eq!(judge.0.lock().unwrap().len(), 74);
    assert_eq!(answer.best.unwrap().values, [Term::from(iri("parent"))]);
    Ok(())
}
#[test]
fn bounded_pages_can_be_exhausted_without_pruning_the_tail() -> Result<()> {
    let (_dir, db) = fixture()?;
    let snap = db.read(None)?;
    let schema = Ontology::new(&[]);
    for broad in [true, false] {
        let base = SemanticZipper::new(
            "Which values belong to a?",
            &[],
            &[],
            vec![Source::local(&snap.reader, G)?],
            SearchBudget {
                max_depth: 1,
                fanout: 8,
                max_probes: 200,
                ..Default::default()
            },
        )?
        .autonomous(&schema)?;
        let mut z = if broad {
            base.with_paging()?
        } else {
            base.with_predicates()?
        };
        z.focus(iri("a"));
        let done = z.think(T)?;
        assert_eq!(done.stop, Stop::Drained);
        let stats = z.direction_stats().unwrap();
        assert!(stats.continuations > 30);
        assert_eq!(stats.queued, 0);
        assert_eq!(stats.pages, if broad { 27 + 18 } else { 72 + 18 + 18 });
    }
    Ok(())
}
