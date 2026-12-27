use anyhow::Result;
use oxrdf::NamedNode;
use s3graph::tx::Database;
use s3graph::zipper::{
    Deliberation, Exploration, Ontology, SearchBudget, SemanticZipper, Source,
    decision::{Decision, DecisionModel, FactModel, FactRequest, Request, ReviewPhase},
};
use std::{sync::Mutex, time::Duration};
#[derive(Default)]
struct Judge {
    extend: bool,
    weak: bool,
    reject: bool,
    tie: bool,
    discard: bool,
    log: Mutex<Vec<Request>>,
}
impl DecisionModel for Judge {
    fn decide(&self, r: &Request, _: Duration) -> Result<Decision> {
        let mut log = self.log.lock().unwrap();
        let obs = r.context.as_ref().unwrap();
        let find = |term: &str| r.paths.iter().position(|s| s.contains(term));
        assert!(!format!("{r:?}").contains("secret"));
        let i = match obs.phase {
            None if self.reject && log.is_empty() => find("Inspect -[name]"),
            None if self.discard => find("Discard"),
            None => None,
            Some(ReviewPhase::Extend) => Some(if self.extend { 0 } else { 1 }),
            Some(ReviewPhase::Select) => find("wanted"),
        };
        log.push(r.clone());
        let mut probabilities = vec![0.; r.paths.len()];
        if let Some(i) = i {
            if self.weak && obs.phase == Some(ReviewPhase::Select) {
                probabilities[i] = 0.500001;
                probabilities[(i + 1) % r.paths.len()] = 0.499999;
            } else {
                probabilities[i] = 1.;
            }
        }
        Ok(Decision::Choice {
            probabilities,
            abstain: if i.is_some() { 0. } else { 1. },
        })
    }
}
impl FactModel for Judge {
    fn score(&self, r: &FactRequest, _: Duration) -> Result<Vec<f64>> {
        Ok(vec![if self.tie { 0.5 } else { 0.1 }; r.facts.len()])
    }
}
fn run(
    m: &Judge,
    opts: Deliberation,
    probes: usize,
    extra: &str,
) -> Result<(
    s3graph::zipper::Progress,
    s3graph::zipper::DeliberationTrace,
)> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("seed",&format!(r#"INSERT DATA {{ GRAPH <urn:g>{{ <urn:root> <urn:name> "first" ; <urn:alternate> "wanted" . {extra} }} GRAPH <urn:other>{{ <urn:root> <urn:name> "secret" }} }}"#))?;
    let snap = db.snapshot(None)?;
    db.update("update", "CLEAR GRAPH <urn:g>")?;
    let ont = Ontology::new(&[]);
    let budget = SearchBudget {
        max_probes: probes,
        ..Default::default()
    };
    let mut z = SemanticZipper::new(
        "What is the name of root?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        budget,
    )?
    .autonomous(&ont)?
    .with_predicates()?
    .with_exploration(m, Exploration::default())?
    .with_fact_tools(m, None, false)?;
    z.focus(NamedNode::new("urn:root")?);
    let result = z.deliberate(Duration::from_secs(4), opts)?;
    assert!(z.deliberate(Duration::from_secs(1), opts).is_err());
    Ok(result)
}
#[test]
fn unshown_late_path_can_win_only_by_executing_on_the_pinned_snapshot() -> Result<()> {
    let m = Judge::default();
    let extra = (0..20)
        .map(|i| format!("<urn:root> <urn:f{i}> \"v{i}\" . "))
        .collect::<String>();
    let (p, t) = run(
        &m,
        Deliberation {
            final_choice: true,
            ..Default::default()
        },
        64,
        &extra,
    )?;
    assert!(
        t.verified_change && t.candidates > 10 && t.calls > 1,
        "{t:?}"
    );
    let a = p.best.unwrap();
    assert_eq!(a.values[0].to_string(), "\"wanted\"");
    assert!(a.sparql.unwrap().contains("<urn:alternate>"));
    let log = m.log.lock().unwrap();
    assert!(
        log.iter()
            .filter(|r| r.context.as_ref().unwrap().phase == Some(ReviewPhase::Select))
            .all(|r| r.paths.len() <= 10 && !r.context.as_ref().unwrap().recent.is_empty())
    );
    Ok(())
}
#[test]
fn one_opt_in_extension_resumes_the_same_probe_budget() -> Result<()> {
    for extend in [false, true] {
        let m = Judge {
            extend,
            ..Default::default()
        };
        let (p, t) = run(
            &m,
            Deliberation {
                extra_probes: 2,
                ..Default::default()
            },
            3,
            "<urn:root> <urn:f> \"v\" .",
        )?;
        assert!(t.extension_offered);
        assert_eq!(t.extended, extend);
        assert_eq!(t.calls, 1);
        assert_eq!(p.cost.probes, if extend { 5 } else { 3 });
        assert_eq!(t.extra_probes, if extend { 2 } else { 0 });
    }
    Ok(())
}
#[test]
fn demotion_requires_unanimous_complete_live_votes() -> Result<()> {
    for (tie, discard, partial) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let m = Judge {
            reject: true,
            discard,
            tie,
            ..Default::default()
        };
        let extra = if partial {
            (0..16)
                .map(|i| format!("<urn:root> <urn:name> \"other{i}\" . "))
                .collect::<String>()
        } else {
            String::new()
        };
        let (p, t) = run(
            &m,
            Deliberation {
                negative_feedback: true,
                ..Default::default()
            },
            64,
            &extra,
        )?;
        let demote = !(tie || discard || partial);
        assert_eq!(t.winner_demoted, demote, "{t:?}");
        assert_eq!(t.verified_change, demote, "{t:?}");
        assert_eq!(
            p.best.unwrap().sparql.unwrap().contains("<urn:alternate>"),
            demote
        );
    }
    Ok(())
}

#[test]
fn a_near_tie_cannot_reverse_a_clear_planner_lead() -> Result<()> {
    let m = Judge {
        weak: true,
        ..Default::default()
    };
    let (p, t) = run(
        &m,
        Deliberation {
            final_choice: true,
            ..Default::default()
        },
        64,
        "",
    )?;
    assert!(t.weak_votes > 0 && !t.verified_change, "{t:?}");
    assert!(p.best.unwrap().sparql.unwrap().contains("<urn:name>"));
    Ok(())
}
