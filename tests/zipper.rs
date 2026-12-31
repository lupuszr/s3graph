use anyhow::Result;
use oxrdf::{NamedNode, Term};
use s3graph::{
    tx::{
        Database,
        projection::{Embedder, Statement},
    },
    zipper::{SearchBudget, SemanticZipper, Source, Stop},
};
use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Duration,
};
const SECOND: Duration = Duration::from_secs(3);
fn iri(id: &str) -> NamedNode {
    NamedNode::new(format!("urn:{id}")).unwrap()
}
fn graph() -> Result<(tempfile::TempDir, Database)> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "one",
        r#"INSERT DATA {
        GRAPH <urn:g> {
            <urn:Pera> <urn:employer> <urn:Acme> ; <urn:likes> <urn:Jazz>.
            <urn:Acme> <urn:headquarters> <urn:Berlin>.
            <urn:Berlin> <urn:country> <urn:Germany> ; <urn:friend> <urn:Pera>.
            <urn:Germany> <urn:label> "Deutschland"@de .
        }
        GRAPH <urn:elsewhere> {<urn:Berlin> <urn:country> <urn:France>}
    }"#,
    )?;
    Ok((dir, db))
}
#[test]
fn resume_keeps_snapshot_and_arc_trails_after_write() -> Result<()> {
    let (_dir, db) = graph()?;
    let snapshot = db.snapshot(None)?;
    let mut cursor = SemanticZipper::new(
        "Which country hosts the headquarters of Pera's employer?",
        &[],
        &[],
        vec![Source::local(&snapshot.reader, "urn:g")?],
        Default::default(),
    )?;
    cursor.focus(iri("Pera"));
    let empty = cursor.think(Duration::ZERO)?;
    assert_eq!(empty.stop, Stop::Time);
    assert_eq!(empty.cost.probes, 0);
    let first = cursor.stream(SECOND, |_, _| false)?;
    assert_eq!(first.stop, Stop::Paused);
    let first_answer = first.best.unwrap();
    assert_eq!(first_answer.values, [Term::from(iri("Acme"))]);
    assert!(
        cursor
            .neighborhood(0, &iri("Pera"), false)
            .unwrap()
            .iter()
            .any(|e| std::sync::Arc::ptr_eq(e, &first_answer.trails[0][0]))
    );
    db.update("delete", "CLEAR GRAPH <urn:g>")?;
    let result = cursor.think(SECOND)?;
    let answer = result.best.unwrap();
    assert_eq!(answer.values, [Term::from(iri("Germany"))]);
    assert_eq!(answer.trails[0].len(), 3);
    assert!(answer.trails[0].iter().all(|e| e.graph == iri("g")));
    assert!(result.cost.probes <= 16);
    assert_eq!(cursor.think(SECOND)?.cost.probes, result.cost.probes);
    Ok(())
}
#[test]
fn fail_closed_io_caps_and_restore_normal_reads() -> Result<()> {
    let (_dir, db) = graph()?;
    for (budget, reason) in [
        (
            SearchBudget {
                max_memory: 0,
                ..Default::default()
            },
            Stop::Memory,
        ),
        (
            SearchBudget {
                max_bytes: 0,
                ..Default::default()
            },
            Stop::Bytes,
        ),
        (
            SearchBudget {
                max_probes: 0,
                ..Default::default()
            },
            Stop::Probes,
        ),
    ] {
        let snapshot = db.snapshot(None)?;
        let mut cursor = SemanticZipper::new(
            "Which employer?",
            &[],
            &[],
            vec![Source::local(&snapshot.reader, "urn:g")?],
            budget,
        )?;
        cursor.focus(iri("Pera"));
        let result = cursor.think(SECOND)?;
        assert_eq!(result.stop, reason);
        assert!(result.cost.bytes <= budget.max_bytes);
        assert!(result.cost.retained <= budget.max_memory);
        snapshot.query("ASK { GRAPH <urn:g>{?s ?p ?o}}")?;
    }
    Ok(())
}
#[test]
fn cached_inverse_and_depth() -> Result<()> {
    let (_dir, db) = graph()?;
    let snap = db.snapshot(None)?;
    let mut cursor = SemanticZipper::new(
        "Who has Acme as employer?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            max_depth: 1,
            ..Default::default()
        },
    )?;
    cursor.focus(iri("Acme"));
    let result = cursor.think(SECOND)?;
    let best = result.best.unwrap();
    assert_eq!(best.values, [Term::from(iri("Pera"))]);
    assert!(best.trails[0][0].inverse);
    cursor.focus(iri("Acme"));
    let next = cursor.think(SECOND)?;
    assert_eq!(next.cost.probes, result.cost.probes);
    assert_eq!(next.cost.cache_hits, 2);
    Ok(())
}
struct Encoder(AtomicUsize);
impl Embedder for Encoder {
    fn model(&self) -> &str {
        "test"
    }
    fn dimensions(&self) -> usize {
        2
    }
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        self.0.fetch_add(texts.len(), Ordering::SeqCst);
        Ok(texts
            .iter()
            .map(|s| {
                if s.contains("sound") || s.contains("music") {
                    vec![1., 0.]
                } else {
                    vec![0., 1.]
                }
            })
            .collect())
    }
}
#[test]
fn ontology_drives_embeddings_once_and_limits_are_cumulative() -> Result<()> {
    let (_dir, db) = graph()?;
    let snap = db.snapshot(None)?;
    let q = Encoder(AtomicUsize::new(0));
    let p = Encoder(AtomicUsize::new(0));
    let ontology = vec![Statement {
        subject: iri("likes").into(),
        predicate: oxrdf::vocab::rdfs::LABEL.into_owned(),
        object: "\"music\"@en".parse()?,
    }];
    let mut z = SemanticZipper::new(
        "sound",
        &ontology,
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            max_embeddings: 4,
            max_depth: 1,
            ..Default::default()
        },
    )?
    .with_embeddings(&q, &p)?;
    z.focus(iri("Pera"));
    let r = z.think(SECOND)?;
    assert_eq!(r.best.unwrap().values, [Term::from(iri("Jazz"))]);
    assert_eq!(r.cost.embeddings, 4);
    z.focus(iri("Pera"));
    assert_eq!(z.think(SECOND)?.cost.embeddings, 4);
    assert_eq!(q.0.load(Ordering::SeqCst), 1);
    assert_eq!(p.0.load(Ordering::SeqCst), 3);
    Ok(())
}

#[test]
fn pinned_http_graph_can_continue_a_local_trail() -> Result<()> {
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
    let local = tempfile::tempdir()?;
    let db = Database::local(local.path())?;
    db.update(
        "local",
        "INSERT DATA { GRAPH <urn:people> { <urn:Pera> <urn:employer> <urn:Acme> } }",
    )?;
    let snap = db.snapshot(None)?;
    let foreign = tempfile::tempdir()?;
    let remote = Database::local(foreign.path())?.into_graph_store()?;
    let v = remote
        .update(
            "foreign",
            "INSERT DATA { GRAPH <urn:org> { <urn:Acme> <urn:country> <urn:Germany> } }",
        )?
        .version;
    remote.update("change", "CLEAR GRAPH <urn:org>")?;
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_s3graph"))
            .arg("serve")
            .arg(foreign.path())
            .args(["--bind", "127.0.0.1:0"])
            .stdout(Stdio::piped())
            .spawn()?,
    );
    let mut address = String::new();
    BufReader::new(server.0.stdout.take().unwrap()).read_line(&mut address)?;
    let url = format!(
        "{}/sparql",
        address.trim().strip_prefix("Listening on ").unwrap()
    );
    let mut z = SemanticZipper::new(
        "Which country is Pera's employer in?",
        &[],
        &[],
        vec![
            Source::local(&snap.reader, "urn:people")?,
            Source::http(&url, v, "urn:org")?,
        ],
        SearchBudget {
            max_depth: 2,
            ..Default::default()
        },
    )?;
    z.focus(iri("Pera"));
    let r = z.think(SECOND)?;
    assert!(r.cost.http > 0);
    let a = r.best.unwrap();
    assert_eq!(a.values, [Term::from(iri("Germany"))]);
    assert_eq!(
        a.trails[0].iter().map(|e| e.source).collect::<Vec<_>>(),
        [0, 1]
    );
    let mut blocked = SemanticZipper::new(
        "Which country?",
        &[],
        &[],
        vec![Source::http(&url, v, "urn:org")?],
        SearchBudget {
            max_gets: 0,
            ..Default::default()
        },
    )?;
    blocked.focus(iri("Acme"));
    let progress = blocked.think(SECOND)?;
    assert_eq!(progress.stop, Stop::Requests);
    assert_eq!(progress.cost.http, 0);
    Ok(())
}

#[test]
fn http_rejects_snapshot_substitution() -> Result<()> {
    use std::{
        io::{Read, Write},
        net::TcpListener,
    };
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let url = format!("http://{}/query", listener.local_addr()?);
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buffer = [0u8; 4096];
        let n = stream.read(&mut buffer).unwrap();
        assert!(String::from_utf8_lossy(&buffer[..n]).contains("version=7"));
        stream.write_all(b"HTTP/1.1 200 OK\r\nX-S3graph-Version: 8\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let mut z = SemanticZipper::new(
        "Which country?",
        &[],
        &[],
        vec![Source::http(&url, 7, "urn:g")?],
        Default::default(),
    )?;
    z.focus(iri("Berlin"));
    let err = z.think(SECOND).unwrap_err();
    server.join().unwrap();
    assert!(err.to_string().contains("snapshot mismatch"), "{err:?}");
    Ok(())
}

#[test]
fn late_scores_are_only_published_on_resume() -> Result<()> {
    struct Slow(AtomicUsize);
    impl Embedder for Slow {
        fn model(&self) -> &str {
            "test"
        }
        fn dimensions(&self) -> usize {
            2
        }
        fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(200));
            Ok(vec![vec![1., 0.]; texts.len()])
        }
    }
    let (_dir, db) = graph()?;
    let snap = db.snapshot(None)?;
    let encoder = Encoder(AtomicUsize::new(0));
    let slow = Slow(AtomicUsize::new(0));
    let mut z = SemanticZipper::new(
        "Which employer?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            max_depth: 1,
            ..Default::default()
        },
    )?
    .with_embeddings(&encoder, &slow)?;
    z.focus(iri("Pera"));
    let r = z.stream(Duration::from_millis(100), |_, _| {
        panic!("late answer published")
    })?;
    assert_eq!(r.stop, Stop::Time);
    assert!(r.best.is_none() && r.pending > 0);
    let next = z.stream(SECOND, |_, _| false)?;
    assert_eq!(next.best.unwrap().values, [Term::from(iri("Acme"))]);
    assert_eq!(slow.0.load(Ordering::SeqCst), 1);
    assert_eq!(encoder.0.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn selective_search_keeps_the_complete_planner_set() -> Result<()> {
    use s3graph::tx::projection::{Hit, TripleContext};
    let (_dir, db) = graph()?;
    db.update(
        "other-employer",
        "INSERT DATA { GRAPH <urn:g> { <urn:Pera> <urn:employer> <urn:Other> } }",
    )?;
    let snap = db.snapshot(None)?;
    let hits = [Hit {
        iri: "urn:seed".into(),
        graph: "urn:g".into(),
        score: 0.9,
        cosine: 0.9,
        context: TripleContext {
            statement: Statement {
                subject: iri("Pera").into(),
                predicate: iri("employer"),
                object: iri("Acme").into(),
            },
            text: "Pera employer Acme".into(),
            dependencies: vec![],
        },
    }];
    let model = Encoder(AtomicUsize::new(0));
    let mut cursor = SemanticZipper::new(
        "Who is the employer of Pera?",
        &[],
        &hits,
        vec![Source::local(&snap.reader, "urn:g")?],
        Default::default(),
    )?
    .with_planner()?
    .with_embeddings(&model, &model)?
    .selective();
    let result = cursor.think(SECOND)?;
    let answer = result.best.unwrap();
    assert!(answer.sparql.is_some());
    assert_eq!(answer.values.len(), 2);
    for n in ["Acme", "Other"] {
        assert!(answer.values.contains(&Term::from(iri(n))));
    }
    assert_eq!(result.cost.embeddings, 0);
    assert_eq!(model.0.load(Ordering::SeqCst), 0);
    assert_eq!(result.cost.probes, 0);
    Ok(())
}
