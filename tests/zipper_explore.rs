use anyhow::Result;
use oxrdf::{Literal, NamedNode, Term};
use s3graph::{
    tx::Database,
    zipper::{
        Exploration, OnDefer, Ontology, SearchBudget, SemanticZipper, Source, Stop,
        decision::{Decision, DecisionModel, Request},
    },
};
use std::{sync::Mutex, time::Duration};

const TIME: Duration = Duration::from_secs(4);
const DATA: &str = r#"INSERT DATA { GRAPH <urn:facts> {
    <urn:root> <urn:detour> <urn:dead> ; <urn:code> "ZX" .
    <urn:dead> <urn:noise> "unrelated" .
    <urn:other> <urn:inverse> <urn:root> .
    <urn:other> <urn:result> "wanted" .
} GRAPH <urn:outside> { <urn:root> <urn:secret> "must not leak" } }"#;

#[derive(Default)]
struct Script {
    steps: Vec<&'static str>,
    seen: Mutex<Vec<Request>>,
}
impl Script {
    fn new(steps: Vec<&'static str>) -> Self {
        Self {
            steps,
            ..Default::default()
        }
    }
}
impl DecisionModel for Script {
    fn decide(&self, r: &Request, _: Duration) -> Result<Decision> {
        assert!((2..=12).contains(&r.paths.len()));
        assert!(!format!("{r:?}").contains("must not leak"));
        let mut seen = self.seen.lock().unwrap();
        let step = self.steps[seen.len()];
        let mut p = vec![0.; r.paths.len()];
        if step != "defer" {
            let index = r
                .paths
                .iter()
                .position(|a| a.contains(step))
                .unwrap_or_else(|| panic!("missing {step}: {r:?}"));
            p[index] = 1.;
        }
        seen.push(r.clone());
        Ok(Decision::Choice {
            probabilities: p,
            abstain: if step == "defer" { 1. } else { 0. },
        })
    }
}

fn fixture() -> Result<(tempfile::TempDir, Database)> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("create", DATA)?;
    Ok((dir, db))
}

#[test]
fn model_can_peek_enter_back_and_select_another_verified_path() -> Result<()> {
    let (_dir, db) = fixture()?;
    let snapshot = db.snapshot(None)?;
    db.update("clear", "CLEAR GRAPH <urn:facts>")?;
    let schema = Ontology::new(&[]);
    let model = Script::new(vec![
        "Explore relations of -[detour]",
        "Follow -[detour]",
        "Back to",
        "Answer via -[code]",
    ]);
    let mut z = SemanticZipper::new(
        "What is the code of root?",
        &[],
        &[],
        vec![Source::local(&snapshot.reader, "urn:facts")?],
        SearchBudget {
            max_probes: 1,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?
    .with_predicates()?
    .with_exploration(&model, Exploration::default())?;
    z.focus(NamedNode::new("urn:root")?);
    // Stop halfway through the inventory. No model call until the grant.

    assert_eq!(z.think(TIME)?.stop, Stop::Probes);
    assert!(model.seen.lock().unwrap().is_empty());
    z.grant_probes(30)?;
    let run = z.think(TIME)?;
    let a = run.best.unwrap();
    assert_eq!(a.values, [Term::Literal(Literal::new_simple_literal("ZX"))]);
    assert!(a.sparql.unwrap().contains("<urn:code>"));
    let t = z.exploration_trace().unwrap();
    assert_eq!(
        (t.calls, t.peeks, t.follows, t.returns, t.answers),
        (4, 1, 1, 1, 1)
    );
    assert_eq!(t.promoted, 1);
    let input = model.seen.lock().unwrap();
    let ctx = |i: usize| input[i].context.as_ref().unwrap();
    assert_eq!(ctx(0).focus, ctx(1).focus);
    assert!(ctx(1).inspected[0].contains("noise"));
    assert_eq!(ctx(2).focus, "dead");
    assert_eq!(ctx(3).focus, "root");
    assert!(
        ctx(3)
            .recent
            .iter()
            .any(|event| event.contains("unrelated"))
    );
    assert!(
        !input[3]
            .paths
            .iter()
            .any(|p| p.starts_with("Follow -[detour]"))
    );
    // Only one inventory per physical node, even after a peek and a return.
    assert_eq!(z.direction_stats().unwrap().inventories, 6);
    Ok(())
}

#[test]
fn follows_inverse_and_preserves_parent_context() -> Result<()> {
    let (_dir, db) = fixture()?;
    let snapshot = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let model = Script::new(vec!["Follow <-[inverse]", "Answer via -[result]"]);
    let mut z = SemanticZipper::new(
        "What is the result via inverse?",
        &[],
        &[],
        vec![Source::local(&snapshot.reader, "urn:facts")?],
        SearchBudget::default(),
    )?
    .autonomous(&schema)?
    .with_predicates()?
    .with_exploration(&model, Exploration::default())?;
    z.focus(NamedNode::new("urn:root")?);
    let result = z.think(TIME)?;
    assert!(
        result
            .best
            .unwrap()
            .sparql
            .unwrap()
            .contains("<urn:result>")
    );
    let seen = model.seen.lock().unwrap();
    let c = seen[1].context.as_ref().unwrap();
    assert_eq!(c.focus, "other");
    assert!(c.route[0].contains("<-[inverse]"));
    assert!(seen[1].paths.iter().any(|p| p.starts_with("Back")));
    Ok(())
}

#[test]
fn deferral_and_bounded_scout_are_distinct_actions() -> Result<()> {
    let (_dir, db) = fixture()?;
    let snapshot = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    for on_defer in [OnDefer::Resume, OnDefer::Inspect, OnDefer::Follow] {
        let model = Script::new(vec!["defer", "defer"]);
        let mut z = SemanticZipper::new(
            "Which code?",
            &[],
            &[],
            vec![Source::local(&snapshot.reader, "urn:facts")?],
            SearchBudget::default(),
        )?
        .autonomous(&schema)?
        .with_predicates()?
        .with_exploration(
            &model,
            Exploration {
                on_defer,
                ..Default::default()
            },
        )?;
        z.focus(NamedNode::new("urn:root")?);
        z.think(TIME)?;
        let t = z.exploration_trace().unwrap();
        assert_eq!(t.calls, 1 + usize::from(on_defer != OnDefer::Resume));
        assert_eq!(t.planner_peeks, usize::from(on_defer == OnDefer::Inspect));
        assert_eq!(t.planner_follows, usize::from(on_defer == OnDefer::Follow));
        assert_eq!(t.follows + t.peeks + t.returns + t.answers, 0);
        assert_eq!(t.calls, t.deferrals);
    }
    Ok(())
}

#[test]
fn binary_check_can_return_or_stay_and_then_issue_an_answer() -> Result<()> {
    let (_dir, db) = fixture()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    for selection in ["Back to", "Stay on"] {
        let model = Script::new(vec![
            "Follow <-[inverse]",
            selection,
            if selection == "Stay on" {
                "Answer via -[result]"
            } else {
                "Answer via -[code]"
            },
        ]);
        let mut z = SemanticZipper::new(
            "Which result has the code?",
            &[],
            &[],
            vec![Source::local(&snap.reader, "urn:facts")?],
            SearchBudget::default(),
        )?
        .autonomous(&schema)?
        .with_predicates()?
        .with_exploration(
            &model,
            Exploration {
                branch_check: true,
                ..Default::default()
            },
        )?;
        z.focus(NamedNode::new("urn:root")?);
        z.think(TIME)?;
        let trace = z.exploration_trace().unwrap();
        assert_eq!(trace.calls, 3);
        assert_eq!(trace.checks, 1);
        assert_eq!(trace.stays, usize::from(selection == "Stay on"));
        assert_eq!(trace.returns, usize::from(selection == "Back to"));
        let calls = model.seen.lock().unwrap();
        let ctx = calls[1].context.as_ref().unwrap();
        assert_eq!(calls[1].paths.len(), 2);
        assert!(
            ctx.branch_evidence
                .as_ref()
                .unwrap()
                .iter()
                .any(|s| s.contains("wanted"))
        );
        assert_eq!(
            calls[2].context.as_ref().unwrap().focus,
            if selection == "Stay on" {
                "other"
            } else {
                "root"
            }
        );
    }
    Ok(())
}

#[test]
fn exhausted_budget_does_not_allow_unauthorized_or_cyclic_moves() -> Result<()> {
    let (_dir, db) = fixture()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let model = Script::new(vec!["defer"]);
    let mut z = SemanticZipper::new(
        "Which result?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:facts")?],
        SearchBudget {
            max_probes: 5,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?
    .with_predicates()?
    .with_exploration(
        &model,
        Exploration {
            turns: 1,
            history: false,
            show_samples: false,
            on_defer: OnDefer::Follow,
            ..Default::default()
        },
    )?;
    z.focus(NamedNode::new("urn:root")?);
    let progress = z.think(TIME)?;
    assert_eq!(progress.cost.probes, 5);
    let calls = model.seen.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(calls[0].context.as_ref().unwrap().recent.is_empty());
    assert!(
        calls[0]
            .paths
            .iter()
            .all(|s| s.starts_with("Answer") && !s.contains("ZX"))
    );
    assert_eq!(z.exploration_trace().unwrap().planner_follows, 0);
    Ok(())
}
