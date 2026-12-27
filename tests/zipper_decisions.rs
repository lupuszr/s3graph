use anyhow::{Result, ensure};
use oxrdf::NamedNode;
use s3graph::{
    tx::{
        Database,
        projection::{Hit, Statement, TripleContext},
    },
    zipper::{
        Ontology, SearchBudget, SemanticZipper, Source, Stop,
        decision::{Decision, DecisionModel, DecisionOptions, Request},
    },
};
use std::{sync::Mutex, time::Duration};

const G: &str = "urn:g";
fn iri(s: &str) -> NamedNode {
    NamedNode::new(format!("urn:{s}")).unwrap()
}
fn hit(p: &str, o: &str) -> Hit {
    Hit {
        iri: format!("urn:{p}"),
        graph: G.into(),
        score: 0.9,
        cosine: 0.9,
        context: TripleContext {
            statement: Statement {
                subject: iri("Org").into(),
                predicate: iri(p),
                object: iri(o).into(),
            },
            dependencies: vec![],
            text: String::new(),
        },
    }
}
#[derive(Default)]
struct Judge {
    requests: Mutex<Vec<Request>>,
    reject: bool,
    pause: bool,
    invalid: bool,
}
impl DecisionModel for Judge {
    fn decide(&self, r: &Request, remaining: Duration) -> Result<Decision> {
        self.requests.lock().unwrap().push(r.clone());
        if self.invalid {
            return Ok(Decision::Choice {
                probabilities: vec![0.8],
                abstain: 0.2,
            });
        }
        if let Some(j) = r.check {
            ensure!(r.paths[j].contains("linked"), "wrong assessment index");
            return Ok(Decision::Assessment {
                relevant: if self.reject { 0.2 } else { 1. },
                coverage: 1.,
            });
        }
        if self.pause {
            std::thread::sleep(remaining + Duration::from_millis(2))
        }
        let mut probabilities = vec![0.; r.paths.len()];
        let Some(best) = r.paths.iter().position(|p| p.starts_with("Org -[linked]")) else {
            anyhow::bail!("missing directed path {:?}", r.paths)
        };
        probabilities[best] = 1.;
        Ok(Decision::Choice {
            probabilities,
            abstain: 0.,
        })
    }
}
fn setup() -> Result<(tempfile::TempDir, Database)> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    db.update(
        "one",
        r#"INSERT DATA {
       GRAPH <urn:g> { <urn:Org> <urn:related> <urn:A> ; <urn:linked> <urn:B>,<urn:C> . }
       GRAPH <urn:other> { <urn:Org> <urn:linked> <urn:X> . }
    }"#,
    )?;
    Ok((tmp, db))
}
fn options() -> DecisionOptions {
    DecisionOptions {
        after_expansions: 0,
        ..Default::default()
    }
}
#[test]
fn checkpoint_is_resumable_and_answers_are_verified_on_the_pinned_snapshot() -> Result<()> {
    let (_tmp, db) = setup()?;
    let s = db.snapshot(None)?;
    let seeds = [hit("related", "A"), hit("linked", "B")];
    let ontology = Ontology::new(&[]);
    let judge = Judge {
        pause: true,
        ..Default::default()
    };
    let mut z = SemanticZipper::new(
        "Find Org",
        &[],
        &seeds,
        vec![Source::local(&s.reader, G)?],
        SearchBudget {
            max_probes: 0,
            ..Default::default()
        },
    )?
    .autonomous(&ontology)?
    .with_decisions(&judge, DecisionOptions::default())?;
    assert_eq!(z.think(Duration::ZERO)?.stop, Stop::Time);
    assert_eq!(judge.requests.lock().unwrap().len(), 0);
    assert_eq!(z.think(Duration::from_millis(40))?.stop, Stop::Time);
    assert_eq!(judge.requests.lock().unwrap().len(), 1);
    z.grant_probes(1)?;
    db.update("two", "CLEAR GRAPH <urn:g>")?;
    let answer = z.think(Duration::from_secs(2))?.best.unwrap();
    assert_eq!(answer.values.len(), 2);
    assert!(answer.values.contains(&iri("B").into()) && answer.values.contains(&iri("C").into()));
    assert_eq!(z.decision_stats().unwrap().requests, 2);
    assert!(z.decision_stats().unwrap().moves > 0);
    assert_eq!(judge.requests.lock().unwrap().len(), 2);
    assert!(
        judge.requests.lock().unwrap()[0]
            .paths
            .iter()
            .any(|p| p.contains("<-[linked]"))
    );
    assert_eq!(z.think(Duration::from_secs(1))?.cost.probes, 1);
    assert_eq!(judge.requests.lock().unwrap().len(), 2);
    Ok(())
}
#[test]
fn uncertain_checks_keep_the_baseline_and_bad_distributions_fail() -> Result<()> {
    let (_tmp, db) = setup()?;
    let snap = db.snapshot(None)?;
    let ontology = Ontology::new(&[]);
    let seeds = [hit("related", "A"), hit("linked", "B")];
    let cursor = || {
        SemanticZipper::new(
            "Find Org",
            &[],
            &seeds,
            vec![Source::local(&snap.reader, G)?],
            SearchBudget {
                max_probes: 0,
                ..Default::default()
            },
        )?
        .autonomous(&ontology)
    };
    let baseline = cursor()?.think(Duration::from_secs(1))?.best.unwrap();
    let judge = Judge {
        reject: true,
        ..Default::default()
    };
    let mut z = cursor()?.with_decisions(&judge, options())?;
    assert_eq!(
        z.think(Duration::from_secs(1))?.best.unwrap().sparql,
        baseline.sparql
    );
    assert!(z.decision_stats().unwrap().abstained);
    let invalid = Judge {
        invalid: true,
        ..Default::default()
    };
    assert!(
        cursor()?
            .with_decisions(&invalid, options())?
            .think(Duration::from_secs(1))
            .is_err()
    );
    let mut config = options();
    config.rank = false;
    config.navigate = false;
    assert!(cursor()?.with_decisions(&judge, config).is_err());
    Ok(())
}

struct Abstain;
impl DecisionModel for Abstain {
    fn decide(&self, req: &Request, _: Duration) -> Result<Decision> {
        assert!(req.check.is_none());
        Ok(Decision::Choice {
            probabilities: vec![0.; req.paths.len()],
            abstain: 1.,
        })
    }
}
#[test]
fn abstention_and_navigation_do_not_override_verified_results() -> Result<()> {
    let (_dir, db) = setup()?;
    let snapshot = db.snapshot(None)?;
    let ontology = Ontology::new(&[]);
    let hits = [hit("related", "A"), hit("linked", "B")];
    let cursor = || {
        SemanticZipper::new(
            "Find Org",
            &[],
            &hits,
            vec![Source::local(&snapshot.reader, G)?],
            SearchBudget {
                max_probes: 0,
                ..Default::default()
            },
        )?
        .autonomous(&ontology)
    };
    let time = Duration::from_secs(2);
    let expected = cursor()?.think(time)?.best.unwrap();
    let mut abstain = cursor()?.with_decisions(&Abstain, options())?;
    let actual = abstain.think(time)?.best.unwrap();
    assert_eq!(expected.values, actual.values);
    assert_eq!(actual.sparql, expected.sparql);
    let stats = abstain.decision_stats().unwrap();
    assert!(stats.abstained);
    assert_eq!((stats.requests, stats.shifts, stats.moves), (1, 0, 0));
    let judge = Judge::default();
    let config = DecisionOptions {
        assess: false,
        rank: false,
        ..options()
    };
    let mut z = cursor()?.with_decisions(&judge, config)?;
    let nav = z.think(time)?.best.unwrap();
    assert_eq!(nav.values, expected.values);
    assert_eq!(nav.sparql, expected.sparql);
    let stats = z.decision_stats().unwrap();
    assert_eq!((stats.requests, stats.shifts), (1, 0));
    assert!(stats.moves > 0);
    Ok(())
}
#[test]
fn a_preferred_but_missing_edge_cannot_invent_an_answer() -> Result<()> {
    let (_dir, db) = setup()?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let hits = [hit("related", "A"), hit("linkedMissing", "Unknown")];
    struct Missing;
    impl DecisionModel for Missing {
        fn decide(&self, r: &Request, _: Duration) -> Result<Decision> {
            let mut probabilities = vec![0.; r.paths.len()];
            let i = r
                .paths
                .iter()
                .position(|p| p.contains("linked") && p.starts_with("Org "))
                .unwrap();
            probabilities[i] = 1.;
            Ok(Decision::Choice {
                probabilities,
                abstain: 0.,
            })
        }
    }
    let mut z = SemanticZipper::new(
        "Find Org",
        &[],
        &hits,
        vec![Source::local(&snap.reader, G)?],
        SearchBudget {
            max_probes: 0,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?
    .with_decisions(
        &Missing,
        DecisionOptions {
            assess: false,
            ..options()
        },
    )?;
    let best = z.think(Duration::from_secs(1))?.best.unwrap();
    assert_eq!(best.values, [oxrdf::Term::from(iri("A"))]);
    assert!(z.navigation().unwrap().rejected > 0);
    Ok(())
}
