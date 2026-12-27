use anyhow::Result;
use oxrdf::{Literal, NamedNode, Term};
use s3graph::{
    tx::Database,
    zipper::{
        FactOptions, FactScope, Ontology, SearchBudget, SemanticZipper, Source, Stop,
        decision::{FactModel, FactRequest},
    },
};
use std::{sync::Mutex, time::Duration};
const T: Duration = Duration::from_secs(4);
fn iri(s: &str) -> NamedNode {
    NamedNode::new(format!("urn:{s}")).unwrap()
}
fn event_scope() -> FactScope {
    FactScope::Predicate {
        source: 0,
        node: iri("runner"),
        predicate: iri("wonBy"),
        inverse: true,
    }
}
#[derive(Default)]
struct Vote(Mutex<Vec<FactRequest>>);
impl FactModel for Vote {
    fn score(&self, r: &FactRequest, _: Duration) -> Result<Vec<f64>> {
        assert!(r.facts.iter().all(|s| !s.contains("secret")));
        self.0.lock().unwrap().push(r.clone());
        Ok(r.facts
            .iter()
            .map(|fact| if fact.contains("2012") { 0.02 } else { 0.95 })
            .collect())
    }
}

#[test]
fn count_voted_events_preserves_snapshot_across_pages_and_masks() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("a","INSERT DATA {GRAPH <urn:g>{<urn:event2008A> <urn:wonBy> <urn:runner>. <urn:removed> <urn:wonBy> <urn:runner> } GRAPH <urn:outside>{<urn:secret> <urn:wonBy> <urn:runner>}}")?;
    db.update("b","INSERT DATA {GRAPH <urn:g>{<urn:event2008A> <urn:wonBy> <urn:runner>. <urn:event2008B> <urn:wonBy> <urn:runner>. <urn:event2012> <urn:wonBy> <urn:runner>}}")?;
    db.update(
        "delete",
        "DELETE DATA {GRAPH <urn:g>{<urn:removed> <urn:wonBy> <urn:runner>}}",
    )?;
    let snapshot = db.snapshot(None)?;
    db.update("clear", "CLEAR GRAPH <urn:g>")?;
    let schema = Ontology::new(&[]);
    let model = Vote::default();
    let mut z = SemanticZipper::new(
        "How many events in 2008?",
        &[],
        &[],
        vec![Source::local(&snapshot.reader, "urn:g")?],
        SearchBudget {
            fanout: 1,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?;
    let f = z
        .select_facts(
            event_scope(),
            &model,
            FactOptions {
                batch: 2,
                ..Default::default()
            },
            T,
        )?
        .unwrap();
    assert!(f.complete());
    assert_eq!(f.calls, 2);
    assert_eq!(f.votes.len(), 3);
    assert_eq!(f.distinct().len(), 2);
    assert_eq!(f.values(), [Term::Literal(Literal::from(2_i64))]);
    assert_eq!(f.cost.probes, 3);
    assert!(
        f.votes
            .iter()
            .all(|v| v.edge.inverse && v.edge.statement.object == Term::NamedNode(iri("runner")))
    );
    assert_eq!(z.navigation().unwrap().verified, 0);
    Ok(())
}

#[test]
fn no_partial_count_or_fabricated_negative() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("add","INSERT DATA {GRAPH <urn:g>{<urn:event2008> <urn:wonBy> <urn:runner>. <urn:event2012> <urn:wonBy> <urn:runner>}}")?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let model = Vote::default();
    for (question, n, expected) in [
        ("How many races?", 3, Stop::Paused),
        ("How many races?", 1, Stop::Probes),
        ("Did they win?", 3, Stop::Drained),
    ] {
        let mut z = SemanticZipper::new(
            question,
            &[],
            &[],
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                fanout: 1,
                max_probes: n,
                ..Default::default()
            },
        )?
        .autonomous(&schema)?;
        let opts = FactOptions {
            limit: if expected == Stop::Paused { 1 } else { 16 },
            threshold: if expected == Stop::Drained { 0.95 } else { 0.5 },
            ..Default::default()
        };
        let f = z.select_facts(event_scope(), &model, opts, T)?.unwrap();
        assert_eq!(f.stop, expected);
        assert!(f.values().is_empty());
        assert!(f.strongest_values().is_empty());
    }
    Ok(())
}

#[test]
fn unlimited_selection_keeps_real_terms_and_handles_more_than_one_batch() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut body = String::from(
        "INSERT DATA { GRAPH <urn:g> { <urn:node> <urn:value> \"x\"@en,\"x\"@fr,\"x\"^^<urn:type>. <urn:node> <urn:loop> <urn:node>. <urn:node> <urn:other> \"x\"@fr. ",
    );
    for n in 0..33 {
        body.push_str(&format!("<urn:node> <urn:item> <urn:num{n}> . "));
    }
    body.push_str("} }");
    db.update("add", &body)?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let mut z = SemanticZipper::new(
        "List facts",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            fanout: 4,
            max_probes: 40,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?;
    z.focus(iri("node"));
    let f = z
        .select_facts(
            FactScope::Focus,
            &Vote::default(),
            FactOptions::default(),
            T,
        )?
        .unwrap();
    assert!(f.complete());
    assert_eq!(f.directions, 5);
    assert_eq!(f.votes.len(), 38);
    assert_eq!(f.calls, 3);
    assert_eq!(f.values().len(), 37);
    assert!(
        f.values()
            .contains(&Term::Literal(Literal::new_language_tagged_literal(
                "x", "fr"
            )?))
    );
    assert!(
        f.values()
            .contains(&Term::Literal(Literal::new_typed_literal("x", iri("type"))))
    );
    Ok(())
}
struct Invalid;
impl FactModel for Invalid {
    fn score(&self, _: &FactRequest, _: Duration) -> Result<Vec<f64>> {
        Ok(vec![f64::NAN])
    }
}
#[test]
fn errors_do_not_release_invalid_answers_or_exceed_budgets() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "a",
        "INSERT DATA {GRAPH <urn:g>{<urn:event> <urn:wonBy> <urn:runner>}}",
    )?;
    let snapshot = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    for max_memory in [1, 1 << 20] {
        let mut z = SemanticZipper::new(
            "List events",
            &[],
            &[],
            vec![Source::local(&snapshot.reader, "urn:g")?],
            SearchBudget {
                max_memory,
                ..Default::default()
            },
        )?
        .autonomous(&schema)?;
        assert!(
            z.select_facts(
                event_scope(),
                &Invalid,
                FactOptions {
                    batch: 0,
                    ..Default::default()
                },
                T
            )
            .is_err()
        );
        assert_eq!(
            z.select_facts(
                event_scope(),
                &Invalid,
                FactOptions::default(),
                Duration::ZERO
            )?
            .unwrap()
            .stop,
            Stop::Time
        );
        let r = z.select_facts(event_scope(), &Invalid, FactOptions::default(), T);
        if max_memory == 1 {
            assert_eq!(r?.unwrap().stop, Stop::Memory)
        } else {
            assert!(r.is_err())
        }
    }
    Ok(())
}

/// Optional live-model experiment. The eight original events come from the
/// public QALD slice. The last three are counterexamples, not benchmark data.
#[test]
#[ignore = "requires a local Tev1 endpoint and QALD fixture"]
fn live_event_perturbations() -> Result<()> {
    use s3graph::zipper::decision::Tev1;
    let model = Tev1::new(std::env::var("S3GRAPH_TEV_SOCKET")?.parse()?, "tev1:0.8b")?;
    let fixture: serde_json::Value =
        serde_json::from_slice(&std::fs::read(std::env::var("S3GRAPH_FACT_FIXTURE")?)?)?;
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let question = "How many gold medals did Michael Phelps win at the 2008 Olympics?";
    let root = NamedNode::new("http://dbpedia.org/resource/Michael_Phelps")?;
    let schema = Ontology::new(&[]);
    let p = NamedNode::new("http://dbpedia.org/ontology/goldMedalist")?;
    let mut samples = vec![];
    for (id, update) in [
        (
            "original",
            fixture["commands"]["seed.ru"].as_str().unwrap().into(),
        ),
        (
            "unrelated",
            fixture["commands"]["extra.ru"].as_str().unwrap().into(),
        ),
        (
            "other_year",
            format!(
                "INSERT DATA {{ GRAPH <urn:dbpedia:facts> {{ <urn:Swimming_at_the_2012_Summer_Olympics> {p} {root} }} }}"
            ),
        ),
        (
            "other_competition",
            format!(
                "INSERT DATA {{ GRAPH <urn:dbpedia:facts> {{ <urn:Swimming_at_the_2008_World_Championships> {p} {root} }} }}"
            ),
        ),
    ] {
        db.update(id, &update)?;
        let snap = db.snapshot(None)?;
        let mut z = SemanticZipper::new(
            question,
            &[],
            &[],
            vec![Source::local(&snap.reader, "urn:dbpedia:facts")?],
            SearchBudget::default(),
        )?
        .autonomous(&schema)?;
        let f = z
            .select_facts(
                FactScope::Predicate {
                    source: 0,
                    node: root.clone(),
                    predicate: p.clone(),
                    inverse: true,
                },
                &model,
                FactOptions::default(),
                Duration::from_secs(30),
            )?
            .unwrap();
        assert!(f.complete());
        assert_eq!(f.votes.len(), 8 + samples.len());
        samples.push(serde_json::json!({"step":id,"update":update,"expected":8,"actual":f.distinct().len(),"facts":f}));
    }
    println!(
        "{}",
        serde_json::json!({"question":question,"series":samples})
    );
    Ok(())
}

#[test]
fn strongest_direction_does_not_mix_answers_from_other_predicates() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("add", "INSERT DATA { GRAPH <urn:g> { <urn:root> <urn:nearby> <urn:A>, <urn:B> . <urn:root> <urn:other> <urn:C> } }")?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let mut z = SemanticZipper::new(
        "How many nearby items?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&schema)?;
    z.focus(iri("root"));
    let f = z
        .select_facts(
            FactScope::Focus,
            &Vote::default(),
            FactOptions::default(),
            T,
        )?
        .unwrap();
    assert!(f.complete());
    assert_eq!(f.strongest_direction(), Some(0));
    assert_eq!(f.strongest_values(), [Term::Literal(Literal::from(2_i64))]);
    assert_eq!(f.values(), [Term::Literal(Literal::from(3_i64))]);
    assert_eq!(f.distinct().len(), 3);
    Ok(())
}

#[test]
fn verified_winner_can_be_scored_without_replacing_the_original_query() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "add",
        "INSERT DATA {GRAPH <urn:g>{<urn:runner> <urn:event> <urn:race2008>, <urn:race2012>}}",
    )?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let model = Vote::default();
    let mut z = SemanticZipper::new(
        "Which events did runner enter in 2008?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&schema)?
    .with_predicates()?;
    z.focus(iri("runner"));
    assert!(
        z.select_facts(FactScope::Winner, &model, FactOptions::default(), T)?
            .is_none()
    );
    let original = z.think(T)?.best.unwrap();
    assert_eq!(original.values.len(), 2);
    let f = z
        .select_facts(FactScope::Winner, &model, FactOptions::default(), T)?
        .unwrap();
    assert!(f.complete());
    assert_eq!(f.values(), [Term::NamedNode(iri("race2008"))]);
    let after = z.think(T)?.best.unwrap();
    assert_eq!(original.values, after.values);
    assert_eq!(original.sparql, after.sparql);
    Ok(())
}

#[test]
fn verified_number_is_not_counted_as_one_literal() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "add",
        "INSERT DATA {GRAPH <urn:g>{<urn:planet> <urn:moons> 7}}",
    )?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let mut z = SemanticZipper::new(
        "How many moons does the planet have?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&schema)?
    .with_predicates()?;
    z.focus(iri("planet"));
    let original = z.think(T)?.best.unwrap();
    let f = z
        .select_facts(
            FactScope::Winner,
            &Vote::default(),
            FactOptions::default(),
            T,
        )?
        .unwrap();
    assert!(f.complete());
    assert_eq!(f.values(), [Term::Literal(Literal::from(7_i64))]);
    assert_eq!(original.values, f.values());
    Ok(())
}
