use anyhow::Result;
use oxrdf::{NamedNode, Term, vocab::rdf};
use s3graph::tx::{
    Database,
    projection::{Embedder, Hit, Statement, TripleContext, anchors::*},
};
use std::time::Duration;
const GRAPH: &str = "urn:g";
const MODEL: &str = "deterministic-test";
struct Encoder;
impl Embedder for Encoder {
    fn model(&self) -> &str {
        MODEL
    }
    fn dimensions(&self) -> usize {
        3
    }
    fn embed(&self, strings: &[&str]) -> Result<Vec<Vec<f32>>> {
        Ok(strings
            .iter()
            .map(|s| match *s {
                "home" | "City" => vec![1., 0., 0.],
                "Fox" => vec![0.7, 0.6, 0.],
                _ => vec![0., 1., 0.],
            })
            .collect())
    }
}
fn iri(id: &str) -> NamedNode {
    NamedNode::new(format!("urn:{id}")).unwrap()
}
fn graph() -> Result<(tempfile::TempDir, Database)> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "make",
        r#"PREFIX rdfs:<http://www.w3.org/2000/01/rdf-schema#>
    INSERT DATA {
      GRAPH <urn:g>{
        <urn:alias> <urn:redirect> <urn:id> ; <urn:nick> "Fox"@en .
        <urn:id> <urn:home> <urn:Rome> .
        <urn:Rome> a <urn:City> .
        <urn:home> rdfs:label "home" .
        <urn:Alice> <urn:coached> <urn:Alpha>, <urn:Beta> .
        <urn:Bob> <urn:coached> <urn:Alpha>, <urn:Beta> .
        <urn:Alice> <urn:based> <urn:Rome> .
        <urn:Other> <urn:coached> <urn:Alpha> .
      }
      GRAPH <urn:second> {<urn:Extra> <urn:coached> <urn:Alpha>, <urn:Beta> .}
    }"#,
    )?;
    Ok((dir, db))
}
fn hit(s: &str, p: &str, o: &str, score: f64) -> Hit {
    Hit {
        iri: format!("urn:{s}-{p}-{o}"),
        graph: GRAPH.into(),
        cosine: score,
        score,
        context: TripleContext {
            statement: Statement {
                subject: iri(s).into(),
                predicate: iri(p),
                object: iri(o).into(),
            },
            text: String::new(),
            dependencies: vec![],
        },
    }
}
fn input<'a>(question: &'a str, ranked: &'a [Hit]) -> AnchorInput<'a> {
    AnchorInput {
        question,
        graph: GRAPH,
        ranked,
        schema: &[],
        frontier: &[],
        vector: None,
        options: Default::default(),
        extra_reads: 128,
    }
}
#[test]
fn aliases_and_roles_share_vectors_without_leaking_across_graphs() -> Result<()> {
    let (_dir, db) = graph()?;
    let snap = db.snapshot(None)?;
    let rd = &snap.reader;
    let names = Names {
        aliases: vec![iri("nick")],
        redirects: vec![iri("redirect")],
    };
    let l = Lexicon::scan(rd, GRAPH, &[], &names)?;
    let unique = l.inputs().collect::<std::collections::BTreeSet<_>>().len();
    assert!(unique < l.inputs().len());
    let bytes = l.encode(&Encoder)?;
    assert_eq!(bytes.len(), 3 * unique);
    let cache = serde_json::to_vec(&l)?;
    let reload = || serde_json::from_slice::<Lexicon>(&cache).unwrap();
    assert!(reload().attach(MODEL, 3, bytes.slice(1..)).is_err());
    assert!(
        reload()
            .attach(MODEL, 3, vec![0; bytes.len()].into())
            .is_err()
    );
    let idx = l.attach(MODEL, 3, bytes)?;
    let mut req = input("Where is the home of Fox City?", &[]);
    req.options.entities = true;
    req.options.ontology = true;
    assert!(rd.anchors(req).is_err());
    let make = || {
        let mut req = input("Where is the home of Fox City?", &[]);
        req.options.entities = true;
        req.options.ontology = true;
        req.vector = Some((&idx, MODEL, &[1., 0., 0.]));
        req
    };
    let b = rd.anchors(make())?;
    let hints = b.stats();
    assert_eq!(hints.entities[0].node, iri("id"));
    assert!(
        hints
            .entities
            .iter()
            .all(|e| e.node != iri("home") && e.node != iri("City"))
    );
    assert_eq!(hints.predicates[0].node, iri("home"));
    assert_eq!(hints.classes[0].node, iri("City"));
    assert!(
        b.hits()
            .iter()
            .any(|h| h.context.statement.predicate == iri("home"))
    );
    let mut other = make();
    other.graph = "urn:second";
    assert!(rd.anchors(other).is_err());
    for (model, q) in [
        (MODEL, &[0., 0., 0.]),
        (MODEL, &[f32::NAN, 0., 0.]),
        ("other", &[1., 0., 0.]),
    ] {
        let mut bad = make();
        bad.vector = Some((&idx, model, q));
        assert!(rd.anchors(bad).is_err());
    }
    Ok(())
}

#[test]
fn diversity_keeps_first_and_does_not_read_or_change_control() -> Result<()> {
    let (_dir, db) = graph()?;
    let snap = db.snapshot(None)?;
    let rd = &snap.reader;
    let mut pool: Vec<_> = (0..10)
        .map(|i| hit("s", "p", &i.to_string(), 0.95 - i as f64 * 0.001))
        .collect();
    pool.push(hit("s", "other", "x", 0.93));
    let reads = rd.metrics().reads;
    let control = rd.anchors(input("Example", &pool))?;
    assert_eq!(control.hits(), &pool[..10]);
    let mut req = input("Example", &pool);
    req.options.diversity = true;
    let b = rd.anchors(req)?;
    assert_eq!(b.hits().len(), 10);
    assert_eq!(b.hits()[0], pool[0]);
    assert_eq!(b.hits()[1], pool[10]);
    assert_eq!(b.stats().distinct_predicates, 2);
    assert_eq!(rd.metrics().reads, reads);
    pool[1].graph = "urn:other".into();
    assert!(rd.anchors(input("Example", &pool)).is_err());
    Ok(())
}

#[test]
fn verified_meeting_retrieves_all_results_on_original_snapshot() -> Result<()> {
    let (_dir, db) = graph()?;
    let snap = db.snapshot(None)?;
    let hits = [
        hit("Alice", "coached", "Alpha", 0.45),
        hit("Bob", "coached", "Beta", 0.44),
    ];
    let make = || {
        let mut opts = input("Who coached Alpha and Beta?", &hits);
        opts.options.bidirectional = true;
        opts
    };
    let mut no = make();
    no.extra_reads = 0;
    let before = snap.reader.metrics().reads;
    let stopped = snap.reader.anchors(no)?;
    assert!(stopped.stats().budget_stopped);
    assert_eq!(snap.reader.metrics().reads, before);
    let batch = snap.reader.anchors(make())?;
    assert!(batch.stats().bridges > 0);
    let mut cursor = batch.zipper(Default::default())?;
    db.update("clear", "CLEAR GRAPH <urn:g>")?;
    let plans = batch.plans(5, None, &mut Default::default())?;
    let joined = plans
        .iter()
        .find(|p| p.sparql.contains("<urn:Alpha>") && p.sparql.contains("<urn:Beta>"))
        .unwrap();
    let mut actual = joined.answers.clone();
    actual.sort_by_key(ToString::to_string);
    assert_eq!(actual, [Term::from(iri("Alice")), Term::from(iri("Bob"))]);
    let result = cursor.think(Duration::from_secs(2))?;
    assert!(result.best.is_some());
    assert_eq!(
        db.snapshot(None)?.reader.anchors(make())?.stats().bridges,
        0
    );
    Ok(())
}

#[test]
fn typed_three_edge_path_has_correct_orientation() -> Result<()> {
    let (_dir, db) = graph()?;
    let snap = db.snapshot(None)?;
    let schema = [Statement {
        subject: iri("City").into(),
        predicate: rdf::TYPE.into_owned(),
        object: NamedNode::new("http://www.w3.org/2002/07/owl#Class")?.into(),
    }];
    let hits = [hit("Alice", "coached", "Alpha", 0.5)];
    let mut opts = input(
        "Which City is the person who coached Alpha based in?",
        &hits,
    );
    opts.options.bidirectional = true;
    opts.schema = &schema;
    let batch = snap.reader.anchors(opts)?;
    assert!(batch.stats().bridges > 0);
    let plans = batch.plans(5, None, &mut Default::default())?;
    let plan = plans
        .iter()
        .find(|p| p.sparql.contains("?via") && p.sparql.contains("<urn:City>"))
        .unwrap();
    assert_eq!(plan.answers, [Term::from(iri("Rome"))]);
    Ok(())
}

#[test]
fn independent_entity_lookup_can_propose_a_join_without_triple_hits() -> Result<()> {
    let (_dir, db) = graph()?;
    let snap = db.snapshot(None)?;
    let rd = &snap.reader;
    let lex = Lexicon::scan(rd, GRAPH, &[], &Names::default())?;
    let v = lex.encode(&Encoder)?;
    let idx = lex.attach(MODEL, 3, v)?;
    let mut req = input("Who knows Alpha and Beta?", &[]);
    req.vector = Some((&idx, MODEL, &[0., 1., 0.]));
    req.options.entities = true;
    req.options.bidirectional = true;
    let batch = rd.anchors(req)?;
    assert!(batch.hits().is_empty());
    assert_eq!(batch.stats().bridges, 1);
    let plans = batch.plans(1, None, &mut Default::default())?;
    assert_eq!(plans[0].answers.len(), 2);
    Ok(())
}
