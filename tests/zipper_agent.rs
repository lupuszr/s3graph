use anyhow::Result;
use oxrdf::{NamedNode, Term};
use s3graph::{
    tx::{
        Database,
        projection::{Embedder, Hit, Statement, TripleContext},
    },
    zipper::{Ontology, SearchBudget, SemanticZipper, Source, Stop},
};
use std::{sync::Mutex, time::Duration};
const SLICE: Duration = Duration::from_secs(3);
fn node(name: &str) -> NamedNode {
    NamedNode::new(format!("urn:{name}")).unwrap()
}
fn fact(s: &str, p: &str, o: &str) -> Statement {
    Statement {
        subject: node(s).into(),
        predicate: node(p),
        object: node(o).into(),
    }
}
fn hit(s: &str, p: &str, o: &str) -> Hit {
    Hit {
        iri: "urn:ranking".into(),
        graph: "urn:g".into(),
        score: 0.9,
        cosine: 0.9,
        context: TripleContext {
            statement: fact(s, p, o),
            dependencies: vec![],
            text: String::new(),
        },
    }
}
fn setup() -> Result<(tempfile::TempDir, Database)> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "a",
        r#"INSERT DATA { GRAPH <urn:g> {
        <urn:Acme> <urn:founders> <urn:Ana>,<urn:Sam> .
        <urn:Club> <urn:foundedBy> <urn:Acme> .
        <urn:Guild> <urn:foundedBy> <urn:Acme> .
        <urn:Ana> <urn:home> <urn:Belgrade> .
        <urn:Sam> <urn:home> <urn:Rome> .
        <urn:Belgrade> <urn:country> <urn:Serbia> .
        <urn:Rome> <urn:country> <urn:Italy> .
        <urn:Belgrade> <urn:member> <urn:Ana> .
        <urn:Reed> <urn:p1> <urn:Vera> ; <urn:p0> <urn:Rock> .
    }}"#,
    )?;
    Ok((dir, db))
}
#[test]
fn rivals_are_verified_even_for_multiple_results_and_a_truncated_sample() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let seeds = [
        hit("Club", "foundedBy", "Acme"),
        hit("Acme", "founders", "Ana"),
    ];
    let mut z = SemanticZipper::new(
        "Who founded Acme?",
        &[],
        &seeds,
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            fanout: 1,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?;
    let result = z.think(SLICE)?;
    assert!(result.cost.truncated > 0);
    let best = result.best.unwrap();
    assert_eq!(best.values.len(), 2);
    assert!(best.values.contains(&node("Ana").into()) && best.values.contains(&node("Sam").into()));
    assert!(
        best.sparql
            .unwrap()
            .contains("<urn:Acme> <urn:founders> ?item")
    );
    assert!(z.navigation().unwrap().verified > 0);
    Ok(())
}
#[test]
fn count_and_boolean_are_evaluated_over_the_snapshot() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    for (text, obj, expected) in [
        ("How many founders does Acme have?", "Ana", "2"),
        ("Does Acme have Ana as founder?", "Ana", "true"),
        ("Does Acme have Lily as founder?", "Lily", "false"),
    ] {
        let seeds = [hit("Acme", "founders", obj)];
        let mut z = SemanticZipper::new(
            text,
            &[],
            &seeds,
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                fanout: 1,
                max_depth: 1,
                ..Default::default()
            },
        )?
        .autonomous(&schema)?;
        let answer = z.think(SLICE)?.best.unwrap();
        let Term::Literal(val) = &answer.values[0] else {
            panic!()
        };
        assert_eq!(val.value(), expected);
        assert!(answer.sparql.is_some());
    }
    Ok(())
}
#[test]
fn three_hops_survive_pause_and_graph_replacement() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let mut z = SemanticZipper::new(
        "Which country is home to a founder of Acme?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        Default::default(),
    )?
    .autonomous(&schema)?;
    z.focus(node("Acme"));
    assert!(z.think(Duration::ZERO)?.best.is_none());
    assert_eq!(z.stream(SLICE, |_, _| false)?.stop, Stop::Paused);
    db.update("clear", "CLEAR GRAPH <urn:g>")?;
    let best = z.think(SLICE)?.best.unwrap();
    assert!(
        best.values.contains(&node("Italy").into()) && best.values.contains(&node("Serbia").into()),
        "{best:?}"
    );
    let query = best.sparql.unwrap();
    assert!(query.contains("?v0") && query.contains("?v1"));
    assert!(z.navigation().unwrap().followed > 0);
    Ok(())
}
#[test]
fn stale_seed_is_only_a_hint_and_jumps_preserve_the_pin() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let fake = [hit("Missing", "founders", "Fake")];
    let mut z = SemanticZipper::new(
        "Who founded Acme?",
        &[],
        &fake,
        vec![Source::local(&snap.reader, "urn:g")?],
        Default::default(),
    )?
    .autonomous(&schema)?;
    assert!(z.think(SLICE)?.best.is_none());
    let mut other = hit("Acme", "founders", "Alice");
    other.graph = "urn:other".into();
    assert!(z.jump(0, &[other]).is_err());
    z.jump(0, &[hit("Acme", "founders", "Alice")])?;
    let answer = z.think(SLICE)?.best.unwrap();
    assert!(answer.values.contains(&node("Ana").into()));
    assert!(!answer.values.contains(&node("Alice").into()));
    assert!(z.navigation().unwrap().jumped > 0);
    Ok(())
}
#[derive(Default)]
struct Recorder(Mutex<Vec<String>>);
impl Embedder for Recorder {
    fn dimensions(&self) -> usize {
        2
    }
    fn model(&self) -> &str {
        "fixture"
    }
    fn embed(&self, docs: &[&str]) -> Result<Vec<Vec<f32>>> {
        self.0
            .lock()
            .unwrap()
            .extend(docs.iter().map(|s| s.to_string()));
        Ok(vec![vec![1., 0.]; docs.len()])
    }
}
#[test]
fn inverse_domain_and_cyclic_class_hierarchy_inform_navigation() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let mut inverse = fact("p1", "inverse", "p2");
    inverse.predicate = NamedNode::new("http://www.w3.org/2002/07/owl#inverseOf")?;
    let mut domain = fact("p2", "domain", "Employee");
    domain.predicate = oxrdf::vocab::rdfs::DOMAIN.into_owned();
    let mut parent = fact("Employee", "sub", "Person");
    parent.predicate = oxrdf::vocab::rdfs::SUB_CLASS_OF.into_owned();
    let mut cycle = fact("Person", "sub", "Employee");
    cycle.predicate = parent.predicate.clone();
    let schema = [inverse, domain, parent, cycle];
    let vocab = Ontology::new(&schema);
    let spy = Recorder::default();
    let mut z = SemanticZipper::new(
        "Who is linked to Reed?",
        &schema,
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            max_embeddings: 4,
            ..Default::default()
        },
    )?
    .autonomous(&vocab)?
    .with_embeddings(&spy, &spy)?;
    z.focus(node("Reed"));
    let r = z.think(SLICE)?;
    assert_eq!(r.best.unwrap().values, [Term::from(node("Vera"))]);
    let seen = spy.0.lock().unwrap();
    assert!(
        seen.iter()
            .any(|s| s.contains("Employee") && s.contains("Inverse"))
    );
    assert_eq!(r.cost.embeddings, seen.len());
    assert!(seen.len() <= 4);
    Ok(())
}

#[test]
fn verification_respects_pinned_http_source_and_request_cap() -> Result<()> {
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
    let (_dir, db) = setup()?;
    let local = db.snapshot(None)?;
    let remote_dir = tempfile::tempdir()?;
    let remote = Database::local(remote_dir.path())?.into_graph_store()?;
    let v = remote
        .update(
            "old",
            "INSERT DATA { GRAPH <urn:r> { <urn:Vera> <urn:country> <urn:Germany> } }",
        )?
        .version;
    remote.update("new", "CLEAR GRAPH <urn:r>")?;
    let mut server = Server(
        Command::new(env!("CARGO_BIN_EXE_s3graph"))
            .arg("serve")
            .arg(remote_dir.path())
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
    let schema = Ontology::new(&[]);
    let mut z = SemanticZipper::new(
        "Which country is linked to Reed?",
        &[],
        &[],
        vec![
            Source::local(&local.reader, "urn:g")?,
            Source::http(&url, v, "urn:r")?,
        ],
        SearchBudget {
            max_depth: 2,
            max_probes: 32,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?;
    z.focus(node("Reed"));
    let r = z.think(SLICE)?;
    let answer = r.best.unwrap();
    assert_eq!(answer.values, [Term::from(node("Germany"))]);
    assert!(r.cost.http >= 2);
    assert_eq!(
        answer.trails[0]
            .iter()
            .map(|e| e.source)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    assert!(
        answer
            .sparql
            .unwrap()
            .contains("<urn:Vera> <urn:country> ?item")
    );
    let mut capped = SemanticZipper::new(
        "Which country?",
        &[],
        &[],
        vec![Source::http(&url, v, "urn:r")?],
        SearchBudget {
            max_gets: 1,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?;
    capped.focus(node("Vera"));
    let r = capped.think(SLICE)?;
    assert!(r.best.is_none());
    assert_eq!(r.stop, Stop::Requests);
    assert_eq!(r.cost.http, 1);
    Ok(())
}

#[test]
fn probe_grant_continues_from_the_frontier() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let mut z = SemanticZipper::new(
        "Which country is home to a founder of Acme?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            max_probes: 1,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?;
    z.focus(node("Acme"));
    let r = z.think(SLICE)?;
    assert_eq!(r.stop, Stop::Probes);
    assert_eq!(r.cost.probes, 1);
    let addr = z.neighborhood(0, &node("Acme"), false).unwrap()[0].clone();
    z.grant_probes(15)?;
    let final_result = z.think(SLICE)?;
    assert!(std::sync::Arc::ptr_eq(
        &addr,
        &z.neighborhood(0, &node("Acme"), false).unwrap()[0]
    ));
    assert!(
        final_result
            .best
            .unwrap()
            .values
            .contains(&node("Italy").into())
    );
    assert!(final_result.cost.probes <= 16);
    Ok(())
}

#[test]
fn unrelated_true_edges_cannot_answer_a_boolean() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let seeds = [hit("Acme", "founders", "Ana")];
    for text in [
        "Is Ana a vegan?",
        "Does Ana work for Acme?",
        "Is Ana a founder of Lily?",
    ] {
        let mut z = SemanticZipper::new(
            text,
            &[],
            &seeds,
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                max_depth: 1,
                ..Default::default()
            },
        )?
        .autonomous(&schema)?;
        assert!(z.think(SLICE)?.best.is_none(), "{text}");
    }
    Ok(())
}

#[test]
fn an_opaque_ask_predicate_gets_its_meaning_from_the_schema() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let seeds = [hit("Reed", "p1", "Vera")];
    for (label, matched) in [("mentor", true), ("coach", false)] {
        let ontology = [Statement {
            subject: node("p1").into(),
            predicate: oxrdf::vocab::rdfs::LABEL.into_owned(),
            object: oxrdf::Literal::new_simple_literal(label).into(),
        }];
        let schema = Ontology::new(&ontology);
        let mut z = SemanticZipper::new(
            "Does Reed mentor Vera?",
            &ontology,
            &seeds,
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                max_depth: 1,
                ..Default::default()
            },
        )?
        .autonomous(&schema)?;
        let answer = z.think(SLICE)?.best;
        assert_eq!(answer.is_some(), matched);
        if let Some(a) = answer {
            assert!(a.sparql.unwrap().contains("<urn:p1>"));
            assert_eq!(a.values, [Term::from(oxrdf::Literal::from(true))]);
        }
    }
    Ok(())
}

#[test]
fn a_large_answer_is_rejected_instead_of_returning_its_prefix() -> Result<()> {
    use std::fmt::Write;
    let (_dir, db) = setup()?;
    let mut rows = String::from("INSERT DATA { GRAPH <urn:g> { ");
    for i in 0..513 {
        write!(rows, "<urn:Campus> <urn:members> <urn:m{i}> . ")?;
    }
    rows.push_str("} }");
    db.update("many", &rows)?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let mut z = SemanticZipper::new(
        "Who are the members of Campus?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            max_depth: 1,
            fanout: 1,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?;
    z.focus(node("Campus"));
    let r = z.think(SLICE)?;
    assert!(r.best.is_none());
    assert_eq!(z.navigation().unwrap().rejected, 1);
    assert_eq!(r.cost.truncated, 1);
    Ok(())
}

#[test]
fn retained_alternatives_never_return_unverified_anchors() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let hits = [
        hit("Acme", "founders", "Missing"),
        hit("Acme", "unknown", "Other"),
        hit("Acme", "founders", "Sam"),
    ];
    let mut z = SemanticZipper::new(
        "Who founded Acme?",
        &[],
        &hits,
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            max_probes: 32,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?
    .with_predicates()?
    .with_answer_selection(true, None)?;
    assert_eq!(z.think(Duration::ZERO)?.stop, Stop::Time);
    assert_eq!(z.stream(SLICE, |_, _| false)?.stop, Stop::Paused);
    db.update("clear", "CLEAR GRAPH <urn:g>")?;
    let result = z.think(SLICE)?;
    let values = result.best.unwrap().values;
    assert!(values.contains(&Term::from(node("Sam"))) && values.contains(&Term::from(node("Ana"))));
    assert_eq!(values.len(), 2);
    let stats = z.recall_trace().unwrap();
    assert!(stats.supported > 0 && stats.rescored > 0);
    assert!(result.cost.retained <= SearchBudget::default().max_memory);
    Ok(())
}

#[test]
fn beam_visits_competing_continuations_under_one_budget() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let budget = SearchBudget {
        max_probes: 42,
        max_depth: 3,
        ..Default::default()
    };
    let fresh = || {
        SemanticZipper::new(
            "Which country is home to a founder of Acme?",
            &[],
            &[],
            vec![Source::local(&snap.reader, "urn:g")?],
            budget,
        )?
        .autonomous(&schema)?
        .with_predicates()
    };
    assert!(fresh()?.with_path_beam(1).is_err());
    assert!(fresh()?.with_path_beam(17).is_err());
    let mut z = fresh()?.with_path_beam(2)?;
    z.focus(node("Acme"));
    let answer = z.think(SLICE)?;
    assert!(answer.cost.probes <= budget.max_probes);
    let d = z.direction_stats().unwrap();
    assert_eq!(d.beam_peak, 2);
    assert!(d.beam_foci >= 2 && d.beam_pages >= 2);
    assert!(d.beam_layers < budget.max_depth);
    assert!(answer.best.is_some());
    Ok(())
}

#[test]
fn beam_drain_is_not_a_get_limit() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    for start in ["Club", "Acme", "Sam", "Belgrade", "Reed"] {
        let mut z = SemanticZipper::new(
            "What connections are there?",
            &[],
            &[],
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                max_probes: 512,
                ..Default::default()
            },
        )?
        .autonomous(&schema)?
        .with_predicates()?
        .with_path_beam(3)?;
        z.focus(node(start));
        let progress = z.think(SLICE)?;
        assert_eq!(progress.cost.gets, 0);
        assert_eq!(progress.stop, Stop::Drained, "{start}");
        assert_eq!(progress.pending, 0);
    }
    Ok(())
}
