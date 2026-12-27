use anyhow::Result;
use oxrdf::{NamedNode, Term};
use s3graph::{
    reader::EntityIndex,
    tx::{
        Database,
        projection::{Hit, Statement, TripleContext},
    },
    zipper::{
        Exploration, Ontology, QuestionFeatures, Routing, SearchBudget, SemanticZipper, Source,
        Stop,
        decision::{Decision, DecisionModel, Request},
    },
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

fn iri(v: &str) -> NamedNode {
    NamedNode::new(format!("urn:{v}")).unwrap()
}
fn hit(p: &str, o: &str) -> Hit {
    Hit {
        iri: "urn:rank".into(),
        graph: "urn:g".into(),
        score: 0.9,
        cosine: 0.9,
        context: TripleContext {
            statement: Statement {
                subject: iri("Alpha").into(),
                predicate: iri(p),
                object: iri(o).into(),
            },
            dependencies: vec![],
            text: String::new(),
        },
    }
}
fn fixture() -> Result<(tempfile::TempDir, Database)> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("a","INSERT DATA {GRAPH <urn:g> { <urn:Alpha> <urn:capital> <urn:Beta> ; <urn:river> <urn:Delta> ; <urn:old> <urn:removed> . <urn:Sigma> <urn:near> <urn:Alpha> } GRAPH <urn:h> { <urn:Alpha> <urn:secret> <urn:private> }}")?;
    db.update("b","INSERT DATA {GRAPH <urn:g> {<urn:Alpha> <urn:river> <urn:Delta>, <urn:Gamma> . <urn:Theta> <urn:visits> <urn:Alpha>}}")?;
    db.update(
        "c",
        "DELETE DATA {GRAPH <urn:g> { <urn:Alpha> <urn:old> <urn:removed> }}",
    )?;
    Ok((dir, db))
}
const TIME: Duration = Duration::from_secs(5);
const QUESTION: &str = "What is the capital of Alpha?";
#[test]
fn direct_and_lazy_exits_require_a_verified_answer() -> Result<()> {
    let (_dir, db) = fixture()?;
    let ontology = Ontology::new(&[]);
    let seeds = [hit("capital", "Beta")];
    for direct_first in [false, true] {
        let snap = db.snapshot(None)?;
        let mut z = SemanticZipper::new(
            QUESTION,
            &[],
            &seeds,
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget::default(),
        )?
        .autonomous(&ontology)?
        .with_predicates()?
        .with_routing(Routing {
            direct_first,
            verified_exit: !direct_first,
            ..Default::default()
        })?;
        let p = z.think(TIME)?;
        assert_eq!(p.stop, Stop::Verified);
        assert_eq!(p.best.unwrap().values, [Term::NamedNode(iri("Beta"))]);
        assert_eq!(p.cost.probes, 0);
        let nav = z.navigation().unwrap();
        assert_eq!(nav.verified, 1);
        assert_eq!(nav.direct_exits, usize::from(direct_first));
        assert_eq!(snap.reader.metrics().lazy_exits, u64::from(!direct_first));
        assert_eq!(p.cost.reads, z.think(TIME)?.cost.reads);
    }
    db.update("clear", "CLEAR GRAPH <urn:g>")?;
    let snap = db.snapshot(None)?;
    let mut z = SemanticZipper::new(
        QUESTION,
        &[],
        &seeds,
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&ontology)?
    .with_predicates()?
    .with_routing(Routing {
        direct_first: true,
        verified_exit: true,
        ..Default::default()
    })?;
    let p = z.think(TIME)?;
    assert_ne!(p.stop, Stop::Verified);
    assert!(p.best.is_none());
    Ok(())
}

#[test]
fn batch_agrees_with_scalar_across_scopes_masks_and_local_ids() -> Result<()> {
    let (_dir, db) = fixture()?;
    let ontology = Ontology::new(&[]);
    let mut outputs = vec![];
    for batch_expansion in [false, true] {
        let mut snap = db.snapshot(None)?;
        if batch_expansion {
            let idx = Arc::new(EntityIndex::build(&snap.reader, [iri("Alpha")], 1 << 20)?);
            snap.reader.set_entity_index(Some(idx))?;
        }
        snap.reader.replay();
        let mut z = SemanticZipper::new(
            QUESTION,
            &[],
            &[],
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                max_probes: 2,
                ..Default::default()
            },
        )?
        .autonomous(&ontology)?
        .with_predicates()?
        .with_routing(Routing {
            batch_expansion,
            ..Default::default()
        })?;
        z.focus(iri("Alpha"));
        let p = z.think(TIME)?;
        assert_eq!(p.stop, Stop::Probes);
        let d = z.direction_stats().unwrap();
        assert_eq!((d.inventories, d.predicates), (2, 4));
        let io = snap.reader.metrics();
        assert_eq!(io.expansion_batches, u64::from(batch_expansion));
        assert_eq!(io.entity_probes, if batch_expansion { 2 } else { 0 });
        z.grant_probes(12)?;
        let answer = z.think(TIME)?.best.unwrap();
        outputs.push((answer.sparql, answer.values));
    }
    assert_eq!(outputs[0], outputs[1]);
    Ok(())
}

#[test]
fn speculation_does_not_consume_verification_or_leak_into_other_queries() -> Result<()> {
    let (_dir, db) = fixture()?;
    let ontology = Ontology::new(&[]);
    let seeds = [hit("capital", "Beta")];
    let snap = db.snapshot(None)?;
    let mut z = SemanticZipper::new(
        QUESTION,
        &[],
        &seeds,
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&ontology)?
    .with_predicates()?
    .with_routing(Routing {
        exploration_reads: Some(0),
        ..Default::default()
    })?;
    let p = z.think(TIME)?;
    assert_eq!(p.stop, Stop::Exploration);
    assert_eq!(p.best.unwrap().values, [Term::NamedNode(iri("Beta"))]);
    assert!(p.cost.reads > 0);
    assert_eq!(z.direction_stats().unwrap().inventory_reads, 0);
    let snap = db.snapshot(None)?;
    let mut z = SemanticZipper::new(
        QUESTION,
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&ontology)?
    .with_predicates()?
    .with_routing(Routing {
        batch_expansion: true,
        exploration_reads: Some(1),
        ..Default::default()
    })?;
    z.focus(iri("Alpha"));
    let p = z.think(TIME)?;
    assert!(p.cost.reads <= 1);
    assert!(z.direction_stats().unwrap().partial_inventories > 0);
    assert_eq!(p.stop, Stop::Exploration);
    assert!(matches!(
        snap.reader
            .query("ASK {GRAPH <urn:g> {<urn:Alpha> <urn:capital> <urn:Beta>}}")?,
        s3graph::query::Answer::Ask(true)
    ));
    Ok(())
}

#[derive(Default)]
struct Model(Mutex<Vec<Request>>);
impl DecisionModel for Model {
    fn decide(&self, r: &Request, _: Duration) -> Result<Decision> {
        let mut log = self.0.lock().unwrap();
        let mut p = vec![0.; r.paths.len()];
        if log.is_empty() {
            p[0] = 1.;
        }
        let abstain = if log.is_empty() { 0. } else { 1. };
        log.push(r.clone());
        Ok(Decision::Choice {
            probabilities: p,
            abstain,
        })
    }
}
#[test]
fn model_gets_the_first_move_without_pruning_unseen_relations() -> Result<()> {
    let (_dir, db) = fixture()?;
    let snap = db.snapshot(None)?;
    let model = Model::default();
    let ontology = Ontology::new(&[]);
    let seeds = [hit("river", "Delta")];
    let mut z = SemanticZipper::new(
        QUESTION,
        &[],
        &seeds,
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&ontology)?
    .with_predicates()?
    .with_exploration(&model, Exploration::default())?
    .with_routing(Routing {
        choose_first: true,
        ..Default::default()
    })?;
    let _ = z.think(TIME)?;
    let d = z.direction_stats().unwrap();
    assert!(d.route_calls > 0 && d.direct_routes > 0 && d.inventories >= 2);
    let log = model.0.lock().unwrap();
    let first = &log[0];
    assert!(first.paths.iter().any(|p| p.contains("river")));
    assert!(!first.paths.iter().any(|p| p.contains("capital")));
    assert!(!format!("{log:?}").contains("secret"));
    Ok(())
}

#[test]
fn combined_routes_preserve_verified_plural_answers_and_fallback() -> Result<()> {
    let (_dir, db) = fixture()?;
    let ontology = Ontology::new(&[]);
    let mut snap = db.snapshot(None)?;
    let rd = &mut snap.reader;
    let mut filters = vec![];
    for i in 0..rd.catalog.segment_count() {
        for section in rd.catalog.sections(i) {
            filters.push(rd.section(i, section).section_filters()?);
        }
    }
    rd.set_interleaved(Some(Arc::new(s3graph::reader::Interleaved::build(
        rd,
        filters.into_iter().map(Ok),
        1 << 20,
    )?)))?;
    rd.set_entity_index(Some(Arc::new(EntityIndex::build(
        rd,
        [iri("Alpha")],
        1 << 20,
    )?)))?;
    let opts = Routing {
        verified_exit: true,
        direct_first: true,
        batch_expansion: true,
        choose_first: true,
        exploration_reads: Some(128),
    };
    for (text, p, o, n) in [
        (QUESTION, "capital", "Beta", 1),
        ("Which rivers of Alpha?", "river", "Delta", 2),
    ] {
        rd.replay();
        let model = Model::default();
        let seeds = [hit(p, o)];
        let mut z = SemanticZipper::new(
            text,
            &[],
            &seeds,
            vec![Source::local(rd, "urn:g")?],
            SearchBudget::default(),
        )?
        .autonomous(&ontology)?
        .with_predicates()?
        .with_exploration(&model, Exploration::default())?
        .with_routing(opts)?;
        let outcome = z.think(TIME)?;
        assert_eq!(outcome.stop, Stop::Verified);
        assert_eq!(outcome.best.unwrap().values.len(), n);
        assert_eq!(z.navigation().unwrap().direct_attempts, 1);
        assert_eq!(z.navigation().unwrap().direct_exits, usize::from(n == 2));
        assert_eq!(rd.metrics().lazy_exits, u64::from(n == 1));
        assert!(rd.metrics().entity_probes > 0);
        assert!(model.0.lock().unwrap().is_empty());
    }
    rd.replay();
    let model = Model::default();
    let seeds = [hit("river", "Delta")];
    let mut z = SemanticZipper::new(
        QUESTION,
        &[],
        &seeds,
        vec![Source::local(rd, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&ontology)?
    .with_predicates()?
    .with_exploration(&model, Exploration::default())?
    .with_routing(opts)?;
    let outcome = z.think(TIME)?;
    let d = z.direction_stats().unwrap();
    assert!(d.route_calls > 0 && d.inventory_reads + d.page_reads <= 128);
    assert!(rd.metrics().expansion_batches > 0);
    assert_eq!(outcome.best.unwrap().values, [Term::NamedNode(iri("Beta"))]);
    drop(z);
    // Covered Alpha uses only exact postings. Force a different focus
    // outside the vocabulary to exercise the IBF fallback in the same reader.
    rd.replay();
    let mut z = SemanticZipper::new(
        "Who is near Sigma?",
        &[],
        &[],
        vec![Source::local(rd, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&ontology)?
    .with_predicates()?
    .with_exploration(&model, Exploration::default())?
    .with_routing(opts)?;
    z.focus(iri("Sigma"));
    let p = z.think(TIME)?;
    assert!(rd.metrics().ibf_probes > 0);
    assert!(p.best.is_some());
    Ok(())
}

#[test]
fn rule_free_walk_passes_original_question_to_model_but_never_parses_it() -> Result<()> {
    let (_dir, db) = fixture()?;
    let ontology = Ontology::new(&[]);
    let seeds = [hit("capital", "Beta"), hit("river", "Gamma")];
    let mut reference = None;
    for text in [
        QUESTION,
        "How many rivers of Alpha?",
        "Is Beta the capital of Alpha?",
        "Who was written by Alpha?",
        "When was Alpha founded?",
        "Where does Alpha have the same river as Delta?",
        "Ko je napisao knjigu?",
    ] {
        let snap = db.snapshot(None)?;
        let model = Model::default();
        let mut z = SemanticZipper::new_with_features(
            text,
            &[],
            &seeds,
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget::default(),
            QuestionFeatures::None,
        )?
        .autonomous(&ontology)?
        .with_predicates()?
        .with_exploration(&model, Exploration::default())?
        .with_routing(Routing {
            direct_first: true,
            verified_exit: true,
            choose_first: true,
            batch_expansion: true,
            exploration_reads: Some(128),
        })?;
        let progress = z.think(TIME)?;
        let nav = z.navigation().unwrap();
        assert_eq!(
            (nav.direct_attempts, nav.lazy_exits, nav.direct_exits),
            (0, 0, 0)
        );
        let winner = progress.best.unwrap();
        let query = winner.sparql.clone().unwrap();
        assert!(query.starts_with("SELECT DISTINCT"));
        let reqs = model.0.lock().unwrap();
        assert!(!reqs.is_empty() && reqs.iter().all(|r| r.question == text));
        let menus: Vec<_> = reqs.iter().map(|r| r.paths.clone()).collect();
        let state = (query, winner.values.clone(), menus, progress.cost.probes);
        if let Some(expected) = &reference {
            assert_eq!(&state, expected);
        }
        reference = Some(state);
    }
    Ok(())
}

fn predicate_index(rd: &s3graph::reader::Reader) -> Result<EntityIndex> {
    use sha2::{Digest, Sha256};
    let mut index = EntityIndex::build(rd, [iri("Alpha")], 1 << 20)?;
    let bytes = index.prepare_predicates(rd, 1 << 20, |_, _| {})?;
    let pin = Sha256::digest(&bytes).into();
    index.attach_predicates(bytes.into(), pin, 1 << 20)?;
    Ok(index)
}

#[test]
fn directed_predicate_lists_are_bound_to_the_exact_routes() -> Result<()> {
    use sha2::{Digest, Sha256};
    let (_dir, db) = fixture()?;
    let snap = db.snapshot(None)?;
    let mut index = EntityIndex::build(&snap.reader, [iri("Alpha")], 1 << 20)?;
    let size = index.bytes();
    assert!(
        index
            .prepare_predicates(&snap.reader, 32, |_, _| {})
            .is_err()
    );
    let data = index.prepare_predicates(&snap.reader, 1 << 20, |_, _| {})?;
    assert_eq!(&data[..8], b"S3PRD001");
    let pin = Sha256::digest(&data).into();
    let mut other = EntityIndex::build(&snap.reader, [iri("Beta")], 1 << 20)?;
    assert!(
        other
            .attach_predicates(data.clone().into(), pin, 1 << 20)
            .is_err()
    );
    assert!(
        index
            .attach_predicates(data.clone().into(), pin, data.len())
            .is_err()
    );
    assert!(
        index
            .attach_predicates(data.clone().into(), [0; 32], 1 << 20)
            .is_err()
    );
    index.attach_predicates(data.clone().into(), pin, 1 << 20)?;
    let retained = index.bytes();
    assert!(retained >= size + data.len());
    let mut invalid = data.clone();
    invalid[40..44].fill(255);
    for bytes in [
        invalid,
        data[..data.len() - 1].to_vec(),
        [data, vec![1]].concat(),
    ] {
        let digest = Sha256::digest(&bytes).into();
        assert!(
            index
                .attach_predicates(bytes.into(), digest, 1 << 20)
                .is_err()
        );
        assert_eq!(index.bytes(), retained);
    }
    db.update(
        "new",
        "INSERT DATA { GRAPH <urn:g> { <urn:Alpha> <urn:new> <urn:Gamma> } }",
    )?;
    let mut after = db.snapshot(None)?;
    assert!(
        index
            .prepare_predicates(&after.reader, 1 << 20, |_, _| {})
            .is_err()
    );
    assert!(
        after
            .reader
            .set_entity_index(Some(Arc::new(index)))
            .is_err()
    );
    Ok(())
}

#[test]
fn predicate_index_preserves_masks_graph_scope_and_local_ids() -> Result<()> {
    let (_dir, db) = fixture()?;
    let ontology = Ontology::new(&[]);
    for (version, n, fast) in [(Some(2), 5, 2), (None, 4, 0)] {
        let index = predicate_index(&db.snapshot(version)?.reader)?;
        let mut snap = db.snapshot(version)?;
        snap.reader.set_entity_index(Some(Arc::new(index)))?;
        let mut z = SemanticZipper::new(
            QUESTION,
            &[],
            &[],
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                max_probes: 2,
                ..Default::default()
            },
        )?
        .autonomous(&ontology)?
        .with_predicates()?
        .with_routing(Routing {
            batch_expansion: true,
            ..Default::default()
        })?;
        z.focus(iri("Alpha"));
        z.think(TIME)?;
        assert_eq!(z.direction_stats().unwrap().predicates, n);
        assert_eq!(snap.reader.metrics().relation_inventories, fast);
        if fast > 0 {
            assert_eq!(z.direction_stats().unwrap().inventory_reads, 0);
        }
        for (g, pattern, expected) in [
            ("g", "<urn:Alpha> <urn:old> ?o", version.is_some()),
            ("g", "<urn:Alpha> <urn:river> <urn:Gamma>", true),
            ("g", "<urn:Alpha> <urn:river> <urn:Delta>", true),
            ("g", "?s <urn:near> <urn:Alpha>", true),
            ("g", "?s <urn:river> <urn:Alpha>", false),
            ("g", "<urn:Alpha> <urn:secret> ?o", false),
            ("h", "<urn:Alpha> <urn:secret> ?o", true),
            ("g", "?s <urn:capital> <urn:Beta>", true),
        ] {
            let answer = snap
                .reader
                .query(&format!("ASK {{ GRAPH <urn:{g}> {{ {pattern} }} }}"))?;
            assert!(
                matches!(answer,s3graph::query::Answer::Ask(v) if v==expected),
                "{pattern}"
            );
        }
        assert!(snap.reader.metrics().relation_skips > 0);
        assert!(snap.reader.metrics().relation_hits > 0);
    }
    Ok(())
}

#[test]
fn exhausting_one_relation_still_allows_other_branches_and_verification() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    for city in ["Beta", "Gamma", "Delta"] {
        db.update(
            city,
            &format!("INSERT DATA {{GRAPH <urn:g> {{ <urn:Alpha> <urn:capital> <urn:{city}> }} }}"),
        )?;
    }
    db.update(
        "extra",
        "INSERT DATA {GRAPH <urn:g> { <urn:Alpha> <urn:river> <urn:Sigma> }}",
    )?;
    let index = predicate_index(&db.snapshot(None)?.reader)?;
    let mut snap = db.snapshot(None)?;
    snap.reader.set_entity_index(Some(Arc::new(index)))?;
    let ontology = Ontology::new(&[]);
    let cursor = || {
        SemanticZipper::new(
            QUESTION,
            &[],
            &[],
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                max_probes: 16,
                ..Default::default()
            },
        )?
        .autonomous(&ontology)?
        .with_predicates()?
        .with_routing(Routing {
            batch_expansion: true,
            exploration_reads: Some(64),
            ..Default::default()
        })
    };
    assert!(cursor()?.with_predicate_options(true, None).is_err());
    assert!(cursor()?.with_predicate_options(false, Some(0)).is_err());
    let mut z = cursor()?.with_predicate_options(false, Some(1))?;
    z.focus(iri("Alpha"));
    z.think(TIME)?;
    let stats = z.direction_stats().unwrap();
    assert_eq!(stats.max_relation_reads, 1);
    assert!(stats.relation_stops > 0, "{stats:?}");
    assert!(stats.page_reads > 1 && stats.page_reads <= 64);
    assert!(matches!(
        snap.reader
            .query("ASK { GRAPH <urn:g> {<urn:Alpha> <urn:capital> <urn:Beta>}}")?,
        s3graph::query::Answer::Ask(true)
    ));
    Ok(())
}
