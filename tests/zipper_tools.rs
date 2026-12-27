use anyhow::{Result, ensure};
use oxrdf::{Literal, NamedNode, Term, vocab::rdfs};
use s3graph::{
    tx::{Database, projection::Statement},
    zipper::{
        Exploration, FactOptions, FactScope, Ontology, SearchBudget, SemanticZipper, Shapes,
        Source, Stop,
        decision::{Decision, DecisionModel, FactModel, FactRequest, Request},
    },
};
use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
const T: Duration = Duration::from_secs(4);
fn iri(s: &str) -> NamedNode {
    NamedNode::new(format!("urn:{s}")).unwrap()
}

#[derive(Default)]
struct Script {
    actions: Vec<&'static str>,
    choices: Mutex<Vec<Request>>,
    batches: Mutex<Vec<FactRequest>>,
    interrupt: AtomicBool,
    malformed: bool,
}
impl Script {
    fn new(actions: Vec<&'static str>) -> Self {
        Self {
            actions,
            ..Self::default()
        }
    }
}
impl DecisionModel for Script {
    fn decide(&self, req: &Request, _: Duration) -> Result<Decision> {
        let mut log = self.choices.lock().unwrap();
        let action = self.actions[log.len()];
        assert!((2..=12).contains(&req.paths.len()));
        assert!(!format!("{req:?}").contains("secret"));
        let mut probabilities = vec![0.; req.paths.len()];
        if action != "skip" {
            let i = req
                .paths
                .iter()
                .position(|s| s.starts_with(action))
                .unwrap_or_else(|| panic!("missing {action} in {:?}", req.paths));
            probabilities[i] = 1.;
        }
        log.push(req.clone());
        Ok(Decision::Choice {
            probabilities,
            abstain: if action == "skip" { 1. } else { 0. },
        })
    }
}
impl FactModel for Script {
    fn score(&self, req: &FactRequest, _: Duration) -> Result<Vec<f64>> {
        assert!(!format!("{req:?}").contains("secret"));
        self.batches.lock().unwrap().push(req.clone());
        ensure!(!self.interrupt.swap(false, Ordering::SeqCst), Stop::Time);
        if self.malformed {
            return Ok(vec![f64::NAN]);
        }
        Ok(req
            .facts
            .iter()
            .map(|f| if f.contains("wrong") { 0.5 } else { 0.75 })
            .collect())
    }
}

#[test]
fn schema_review_and_finish_are_bound_to_observed_terms() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("seed",r#"INSERT DATA {GRAPH <urn:g>{<urn:root> <urn:name> "right"@en,"wrong"@en} GRAPH <urn:other>{<urn:root> <urn:name> "secret"}}"#)?;
    let snap = db.snapshot(None)?;
    db.update("clear", "CLEAR GRAPH <urn:g>")?;
    let schema = [
        Statement {
            subject: iri("name").into(),
            predicate: rdfs::RANGE.into_owned(),
            object: rdfs::LITERAL.into_owned().into(),
        },
        Statement {
            subject: iri("name").into(),
            predicate: rdfs::SUB_PROPERTY_OF.into_owned(),
            object: iri("alias").into(),
        },
    ];
    let shapes = Shapes::from_ranges(&schema);
    let ont = Ontology::new(&schema).with_owl();
    let s = Script::new(vec!["Inspect ontology", "Inspect -[name]", "Finish via"]);
    s.interrupt.store(true, Ordering::SeqCst);
    let mut z = SemanticZipper::new(
        "What is the name of root?",
        &schema,
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&ont)?
    .with_predicates()?
    .with_exploration(&s, Exploration::default())?
    .with_fact_tools(&s, Some(&shapes), true)?;
    z.focus(iri("root"));
    assert_eq!(z.think(T)?.stop, Stop::Time);
    assert!(z.reviewed_values().is_none());
    let best = z.think(T)?.best.unwrap();
    assert_eq!(best.values.len(), 2);
    assert_eq!(
        z.reviewed_values().unwrap(),
        [Term::Literal(Literal::new_language_tagged_literal(
            "right", "en"
        )?)]
    );
    let tr = z.exploration_trace().unwrap();
    assert_eq!(
        (
            tr.calls,
            tr.ontology_reads,
            tr.review_calls,
            tr.voted,
            tr.accepted
        ),
        (3, 1, 1, 2, 1)
    );
    let batches = s.batches.lock().unwrap();
    assert_eq!(batches.len(), 2);
    let obs = batches[1].context.as_ref().unwrap();
    assert_eq!(batches[0].context.as_ref(), Some(obs));
    assert!(obs.recent.last().unwrap().contains("Inspect -[name]"));
    let hint = &obs.tools.as_ref().unwrap().schema[0];
    assert!(hint.contains("alias") && hint.contains("SHACL"), "{hint}");
    let calls = s.choices.lock().unwrap();
    let seen = &calls[2]
        .context
        .as_ref()
        .unwrap()
        .tools
        .as_ref()
        .unwrap()
        .evidence[0];
    assert!(seen.contains("reject wrong") && seen.contains("accept right"));
    Ok(())
}

#[test]
fn back_drops_child_votes_and_keeps_trace() -> Result<()> {
    let d = tempfile::tempdir()?;
    let db = Database::local(d.path())?;
    db.update("seed",r#"INSERT DATA {GRAPH <urn:g>{<urn:root> <urn:link> <urn:child>; <urn:code> "ok" . <urn:child> <urn:noise> "detour"}}"#)?;
    let snap = db.snapshot(None)?;
    let ont = Ontology::new(&[]);
    let s = Script::new(vec![
        "Explore relations of -[link]",
        "Follow -[link]",
        "Stay",
        "Inspect -[noise]",
        "Back",
        "Inspect -[code]",
        "Finish via",
    ]);
    let mut z = SemanticZipper::new(
        "What is the code of root?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&ont)?
    .with_predicates()?
    .with_exploration(
        &s,
        Exploration {
            turns: 7,
            branch_check: true,
            ..Default::default()
        },
    )?
    .with_fact_tools(&s, None, true)?;
    z.focus(iri("root"));
    z.think(T)?;
    let calls = s.choices.lock().unwrap();
    let branch = calls[2]
        .context
        .as_ref()
        .unwrap()
        .branch_evidence
        .as_ref()
        .unwrap();
    assert!(branch.iter().any(|path| path.contains("noise")));
    let state = calls[5].context.as_ref().unwrap();
    assert_eq!(state.focus, "root");
    assert!(state.tools.as_ref().unwrap().evidence.is_empty());
    assert!(state.recent.iter().any(|x| x.contains("detour")));
    assert!(!state.inspected.is_empty());
    let v = s.batches.lock().unwrap();
    assert_eq!(v[0].context.as_ref().unwrap().route.len(), 1);
    assert!(v[1].context.as_ref().unwrap().route.is_empty());
    assert_eq!(
        z.reviewed_values().unwrap(),
        [Term::Literal(Literal::new_simple_literal("ok"))]
    );
    Ok(())
}

#[test]
fn discard_then_inspect_another_direction() -> Result<()> {
    let d = tempfile::tempdir()?;
    let db = Database::local(d.path())?;
    db.update(
        "seed",
        r#"INSERT DATA {GRAPH <urn:g>{<urn:root> <urn:code> "ok"; <urn:noise> "wrong"}}"#,
    )?;
    let snap = db.snapshot(None)?;
    let ont = Ontology::new(&[]);
    let s = Script::new(vec![
        "Inspect -[noise]",
        "Discard",
        "Inspect -[code]",
        "Finish via",
    ]);
    let mut z = SemanticZipper::new(
        "What is the code of root?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&ont)?
    .with_predicates()?
    .with_exploration(&s, Exploration::default())?
    .with_fact_tools(&s, None, true)?;
    z.focus(iri("root"));
    z.think(T)?;
    assert_eq!(z.exploration_trace().unwrap().discarded, 1);
    let calls = s.choices.lock().unwrap();
    assert!(!calls[1].paths.iter().any(|x| x.starts_with("Finish")));
    assert!(
        calls[2]
            .context
            .as_ref()
            .unwrap()
            .tools
            .as_ref()
            .unwrap()
            .evidence
            .is_empty()
    );
    assert!(
        s.batches.lock().unwrap()[1]
            .context
            .as_ref()
            .unwrap()
            .recent
            .iter()
            .any(|e| e.contains("Discard"))
    );
    assert_eq!(
        z.reviewed_values().unwrap(),
        [Term::Literal(Literal::new_simple_literal("ok"))]
    );
    Ok(())
}

#[test]
fn incomplete_or_invalid_reviews_never_publish_counts() -> Result<()> {
    let d = tempfile::tempdir()?;
    let db = Database::local(d.path())?;
    db.update("seed","INSERT DATA {GRAPH <urn:g>{<urn:A> <urn:race> <urn:root>. <urn:wrong> <urn:race> <urn:root>}}")?;
    let snap = db.snapshot(None)?;
    let ontology = Ontology::new(&[]);
    for (fanout, malformed) in [(1, false), (2, true), (2, false)] {
        let mut s = Script::new(vec![
            "Inspect <-[race]",
            if fanout == 1 { "skip" } else { "Finish via" },
        ]);
        s.malformed = malformed;
        let mut z = SemanticZipper::new(
            "How many races did root win?",
            &[],
            &[],
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                fanout,
                ..Default::default()
            },
        )?
        .autonomous(&ontology)?
        .with_predicates()?
        .with_exploration(&s, Exploration::default())?
        .with_fact_tools(&s, None, false)?;
        z.focus(iri("root"));
        let result = z.think(T);
        assert!(s.batches.lock().unwrap()[0].context.is_none());
        if malformed {
            assert!(result.is_err());
            assert!(z.reviewed_values().is_none());
            continue;
        }
        assert_eq!(
            result?.best.unwrap().values,
            [Term::Literal(Literal::from(2_i64))]
        );
        if fanout == 1 {
            assert!(
                !s.choices.lock().unwrap()[1]
                    .paths
                    .iter()
                    .any(|p| p.starts_with("Finish"))
            );
            assert!(z.reviewed_values().is_none());
        } else {
            assert_eq!(
                z.reviewed_values().unwrap(),
                [Term::Literal(Literal::from(1_i64))]
            );
        }
    }
    Ok(())
}

#[test]
fn contextual_vote_preserves_winner_and_reports_previous_batch() -> Result<()> {
    let d = tempfile::tempdir()?;
    let db = Database::local(d.path())?;
    db.update(
        "seed",
        r#"INSERT DATA {GRAPH <urn:g>{<urn:root> <urn:code> "ok", "wrong"}}"#,
    )?;
    let snap = db.snapshot(None)?;
    let ontology = Ontology::new(&[]);
    let s = Script::new(vec!["Answer via -[code]"]);
    let mut z = SemanticZipper::new(
        "Which code?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget::default(),
    )?
    .autonomous(&ontology)?
    .with_predicates()?
    .with_exploration(&s, Exploration::default())?;
    z.focus(iri("root"));
    let baseline = z.think(T)?.best.unwrap();
    let receipt = z
        .select_facts(
            FactScope::ContextualWinner,
            &s,
            FactOptions {
                batch: 1,
                ..Default::default()
            },
            T,
        )?
        .unwrap();
    assert!(receipt.complete());
    assert_eq!(
        receipt.values(),
        [Term::Literal(Literal::new_simple_literal("ok"))]
    );
    assert_eq!(baseline.values, z.think(T)?.best.unwrap().values);
    let b = s.batches.lock().unwrap();
    assert_eq!(b.len(), 2);
    assert!(
        b[0].context
            .as_ref()
            .unwrap()
            .recent
            .iter()
            .any(|e| e.contains("Answer via"))
    );
    assert!(
        b[1].context
            .as_ref()
            .unwrap()
            .recent
            .last()
            .unwrap()
            .contains("Reviewed 1")
    );
    Ok(())
}
