use anyhow::Result;
use oxrdf::NamedNode;
use s3graph::{
    planner::VectorMetrics,
    policy::{Demonstration, Policy, Step, Vocabulary, predicate_path},
    tx::{
        Database,
        projection::{Embedder, Hit, Statement, TripleContext},
    },
    zipper::{Ontology, SearchBudget, SemanticZipper, Source, Stop},
};
use spargebra::SparqlParser;
use std::time::Duration;

struct Encoder;
impl Embedder for Encoder {
    fn model(&self) -> &str {
        "fixture-v1"
    }
    fn dimensions(&self) -> usize {
        2
    }
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        Ok(texts
            .iter()
            .map(|s| {
                if s.contains("home") {
                    vec![1., 0.]
                } else {
                    vec![0., 1.]
                }
            })
            .collect())
    }
}
fn node(s: &str) -> NamedNode {
    NamedNode::new(format!("urn:{s}")).unwrap()
}
fn step(name: &str, inverse: bool) -> Step {
    Step {
        predicate: node(name),
        inverse,
    }
}
fn fit() -> Result<Vec<u8>> {
    let demos = [
        Demonstration {
            text: "home of Ana".into(),
            path: vec![step("home", false)],
        },
        Demonstration {
            text: "name of Tim".into(),
            path: vec![step("name", false)],
        },
        Demonstration {
            text: "home of author".into(),
            path: vec![step("author", true), step("home", false)],
        },
    ];
    let (net, report) = Policy::fit(&demos, &Encoder, &Encoder, 27, 14)?;
    assert_eq!(report.multi_hop, 1);
    assert!(report.navigation_pairs > 0 && report.rank_pairs > 0);
    let mut bytes = vec![];
    net.save(&mut bytes)?;
    Ok(bytes)
}
fn vocab() -> Result<Vocabulary> {
    Vocabulary::build(
        &Encoder,
        [(node("home"), None), (node("name"), None)].into(),
    )
}
#[test]
fn extract_ordered_forward_and_reverse_paths_without_flattening_alternatives() -> Result<()> {
    let parse = |s: &str| {
        SparqlParser::new()
            .parse_query(s)
            .map(|q| predicate_path(&q))
    };
    assert_eq!(
        parse(
            "SELECT DISTINCT ?x WHERE { GRAPH <urn:g> { ?a <urn:home> ?x . ?a a <urn:Person> . ?a <urn:author> <urn:b> } }"
        )?,
        Some(vec![step("author", true), step("home", false)])
    );
    for q in [
        "ASK { <urn:s> ?p ?o }",
        "SELECT * WHERE { {<urn:s> <urn:home> ?o} UNION {<urn:s> <urn:name> ?o} }",
        "SELECT * WHERE { <urn:s> <urn:home> ?o . ?x <urn:name> ?y }",
        "ASK { <urn:s> <urn:home> ?o . ?o <urn:name> ?x, ?y }",
        "ASK { ?x a <urn:Person> }",
    ] {
        assert!(parse(q)?.is_none());
    }
    Ok(())
}
#[test]
fn deterministic_training_checked_loading_and_unknown_predicate_fallback() -> Result<()> {
    let bytes = fit()?;
    assert_eq!(bytes, fit()?);
    let ranker = vocab()?.attach(Policy::load(bytes.as_slice())?)?;
    let q = ranker.question(&Encoder, "home of Eva")?;
    let forward = q.adjustment(&[step("home", false)], false);
    assert!(forward > q.adjustment(&[step("name", false)], false));
    assert!(forward.abs() <= 0.08);
    assert_eq!(
        q.plan("SELECT ?x WHERE { <urn:Eva> <urn:home> ?x }")?,
        forward
    );
    assert_eq!(q.plan("ASK { <urn:x> <urn:unseen> ?v }")?, 0.);
    assert!(q.plan("invalid").is_err());
    for values in [vec![1.], vec![0., 0.], vec![f32::NAN, 0.]] {
        assert!(ranker.from_vector("q", Encoder.model(), values).is_err());
    }
    assert!(ranker.from_vector("q", "other", vec![1., 0.]).is_err());
    let mut v: serde_json::Value = serde_json::from_slice(&bytes)?;
    v["model"] = "other".into();
    assert!(
        vocab()?
            .attach(Policy::load(serde_json::to_vec(&v)?.as_slice())?)
            .is_err()
    );
    v["rank"]["bias"][0] = 1e9.into();
    assert!(Policy::load(serde_json::to_vec(&v)?.as_slice()).is_err());
    assert!(Policy::load(&bytes[..bytes.len() - 1]).is_err());
    Ok(())
}
#[test]
fn targeted_probes_use_the_same_snapshot_and_consume_the_same_budget() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    db.update(
        "first",
        "INSERT DATA {GRAPH <urn:g> { <urn:Ana> <urn:name> <urn:Ann> ; <urn:home> <urn:Rome> }}",
    )?;
    let snap = db.snapshot(None)?;
    db.update("second", "CLEAR GRAPH <urn:g>")?;
    let hits = [Hit {
        iri: "urn:rank".into(),
        graph: "urn:g".into(),
        score: 0.9,
        cosine: 0.9,
        context: TripleContext {
            statement: Statement {
                subject: node("Ana").into(),
                predicate: node("name"),
                object: node("Ann").into(),
            },
            text: String::new(),
            dependencies: vec![],
        },
    }];
    let schema = Ontology::new(&[]);
    let mut v: serde_json::Value = serde_json::from_slice(&fit()?)?;
    // A fixed positive move score forces the missing predicate probe.
    v["navigate"]["weights"] = serde_json::json!(vec![vec![0.; 16]; 16]);
    v["navigate"]["bias"] = serde_json::json!(vec![1.; 16]);
    v["navigate"]["out"] = serde_json::json!(vec![1.; 16]);
    let m = vocab()?.attach(Policy::load(serde_json::to_vec(&v)?.as_slice())?)?;
    let text = "What is the home of Ana?";
    let q = m.question(&Encoder, text)?;
    let cursor = |max_probes| {
        SemanticZipper::new(
            text,
            &[],
            &hits,
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                max_probes,
                fanout: 1,
                ..SearchBudget::default()
            },
        )?
        .autonomous(&schema)
    };
    let wrong = m.question(&Encoder, "wrong question")?;
    assert!(cursor(1)?.with_policy(&wrong, true, true).is_err());
    assert!(
        snap.reader
            .rank_answer_plans(
                text,
                &hits,
                &[],
                1,
                Some(&wrong),
                &mut VectorMetrics::default()
            )
            .is_err()
    );
    let mut z = cursor(0)?.with_policy(&q, true, true)?;
    let partial = z.think(Duration::from_secs(2))?;
    assert_eq!(partial.cost.probes, 0);
    assert_eq!(partial.stop, Stop::Probes);
    z.grant_probes(16)?;
    let progress = z.think(Duration::from_secs(2))?;
    assert!(progress.cost.probes <= 16);
    assert!(progress.cost.predicate_probes > 0);
    assert!(z.navigation().unwrap().policy_moves > 0);
    assert_eq!(progress.best.unwrap().values, vec![node("Rome").into()]);
    let mut control = cursor(16)?.with_policy(&q, true, false)?;
    let old = control.think(Duration::from_secs(2))?;
    assert_eq!(old.cost.predicate_probes, 0);
    assert_eq!(control.navigation().unwrap().policy_moves, 0);
    Ok(())
}
#[test]
fn planner_reranking_keeps_candidates_executable_and_respects_snapshot() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    db.update(
        "v1",
        "INSERT DATA { GRAPH <urn:g> { <urn:Ana> <urn:home> <urn:Rome> ; <urn:name> <urn:Ann> } }",
    )?;
    let snap = db.snapshot(None)?;
    let text = "What is the home of Ana?";
    let hits = [("home", "Rome"), ("name", "Ann")].map(|(p, o)| Hit {
        iri: "urn:rank".to_owned(),
        graph: "urn:g".to_owned(),
        score: 0.9,
        cosine: 0.9,
        context: TripleContext {
            statement: Statement {
                subject: node("Ana").into(),
                predicate: node(p),
                object: node(o).into(),
            },
            text: String::new(),
            dependencies: vec![],
        },
    });
    let m = vocab()?.attach(Policy::load(fit()?.as_slice())?)?;
    let q = m.question(&Encoder, text)?;
    let rd = &snap.reader;
    let mut metrics = VectorMetrics::default();
    let original = rd.answer_from_hits(text, &hits, &[], &mut metrics)?;
    assert_eq!(metrics.policy_scored, 0);
    assert!(!original.is_empty());
    let predicted = rd.rank_answer_plans(text, &hits, &[], 5, Some(&q), &mut metrics)?;
    assert!(metrics.policy_scored > 0);
    assert!(!predicted.is_empty());
    for plan in predicted {
        let s3graph::query::Answer::Select { rows, .. } = snap.query(&plan.sparql)? else {
            panic!("expected select")
        };
        assert_eq!(
            rows.iter()
                .map(|r| r[0].clone().unwrap())
                .collect::<Vec<_>>(),
            plan.answers
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
        );
    }
    Ok(())
}

#[test]
fn cosine_scores_only_predicates_with_a_vector_before_value_reads() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    db.update("first","INSERT DATA { GRAPH <urn:g> { <urn:Ana> <urn:home> <urn:Rome> ; <urn:name> <urn:Ann> ; <urn:novel> <urn:Unseen> }}")?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let m = vocab()?.attach(Policy::load(fit()?.as_slice())?)?;
    let text = "home of Ana";
    let q = m.question(&Encoder, text)?;
    for rank in [false, true] {
        let mut z = SemanticZipper::new(
            text,
            &[],
            &[],
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                max_probes: 2,
                ..Default::default()
            },
        )?
        .autonomous(&schema)?
        .with_policy(&q, true, false)?
        .with_predicates()?
        .with_predicate_options(rank, None)?;
        z.focus(node("Ana"));
        z.think(Duration::from_secs(3))?;
        let stats = z.direction_stats().unwrap();
        assert_eq!(stats.predicates, 3);
        assert_eq!(stats.semantic_scores, if rank { 2 } else { 0 });
        assert_eq!(stats.pages, 0);
    }
    Ok(())
}

#[test]
fn learned_selector_requires_evidence_and_preserves_the_incumbent_on_ties() -> Result<()> {
    use s3graph::policy::answer::{
        AnswerModel, Example, Kind,
        select::{Candidate, Label, Selector},
    };
    let m = vocab()?.attach(Policy::load(fit()?.as_slice())?)?;
    let q = m.question(&Encoder, "home of Eva")?;
    let profile = AnswerModel::fit(
        &Encoder,
        &[Example {
            question: "home of Ana".into(),
            kind: Kind::Resource,
            multiple: false,
            path: Some(vec![step("home", false)]),
        }],
    )?;
    let original = Candidate {
        path: &[step("name", false)],
        values: &[node("Ann").into()],
    };
    let alternative = Candidate {
        path: &[step("home", false)],
        values: &[node("Rome").into()],
    };
    let choices = [original, alternative];
    let f = profile.describe(&q, &choices)?;
    let train = vec![vec![
        Label {
            features: f[0],
            f1: 0.,
        },
        Label {
            features: f[1],
            f1: 1.,
        },
    ]];
    let (s, receipt) = Selector::fit(Encoder.model(), &train, &train)?;
    assert_eq!((receipt.pairs, receipt.switches), (1, 1));
    let mut bytes = vec![];
    s.save(&mut bytes)?;
    let picked = Selector::load(bytes.as_slice())?;
    assert_eq!(picked.choose(&profile, &q, &choices)?.index, 1);
    assert_eq!(picked.choose(&profile, &q, &choices[..1])?.index, 0);
    assert!(picked.choose(&profile, &q, &[]).is_err());
    let same = [
        Candidate {
            path: choices[0].path,
            values: choices[0].values,
        },
        Candidate {
            path: choices[1].path,
            values: choices[0].values,
        },
        Candidate {
            path: choices[1].path,
            values: &[],
        },
    ];
    assert_eq!(picked.choose(&profile, &q, &same)?.index, 0);
    let mut reversed = train.clone();
    reversed[0][0].f1 = 1.;
    reversed[0][1].f1 = 0.;
    let (safe, report) = Selector::fit(Encoder.model(), &train, &reversed)?;
    assert_eq!(report.switches, 0);
    assert_eq!(safe.choose(&profile, &q, &choices)?.index, 0);
    let (other, _) = Selector::fit("different-encoder", &train, &train)?;
    assert!(other.choose(&profile, &q, &choices).is_err());
    assert!(Selector::fit(Encoder.model(), &[], &train).is_err());
    let mut invalid: serde_json::Value = serde_json::from_slice(&bytes)?;
    invalid["margin"] = serde_json::json!(-1);
    assert!(Selector::load(invalid.to_string().as_bytes()).is_err());
    Ok(())
}
#[test]
fn passive_selection_preserves_snapshot_and_read_budget() -> Result<()> {
    use s3graph::policy::answer::{AnswerModel, Example, Kind, select::Selector};
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "s1",
        "INSERT DATA { GRAPH <urn:g> { <urn:Ana> <urn:name> <urn:Ann> ; <urn:home> <urn:Rome> } }",
    )?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let ranker = vocab()?.attach(Policy::load(fit()?.as_slice())?)?;
    let text = "What is the home of Ana?";
    let q = ranker.question(&Encoder, text)?;
    let profile = AnswerModel::fit(
        &Encoder,
        &[Example {
            question: text.into(),
            kind: Kind::Resource,
            multiple: false,
            path: None,
        }],
    )?;
    // Verify name first and let the walk discover the stronger home answer.
    // A negative cosine coefficient then selects the earlier, verified set.
    let hits = [Hit {
        iri: "urn:ana".into(),
        score: 0.9,
        cosine: 0.9,
        graph: "urn:g".into(),
        context: TripleContext {
            statement: Statement {
                subject: node("Ana").into(),
                predicate: node("name"),
                object: node("Ann").into(),
            },
            dependencies: vec![],
            text: String::new(),
        },
    }];
    let fixed = serde_json::json!({
        "version":1, "encoder":Encoder.model(), "margin":0.,
        "weights":[0.,0.,0.,0.,-1.,0.,0.,0.,0.,0.,0.,0.,0.,0.]
    });
    let selector = Selector::load(fixed.to_string().as_bytes())?;
    let create = || {
        SemanticZipper::new(
            text,
            &[],
            &hits,
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                max_probes: 32,
                ..Default::default()
            },
        )?
        .autonomous(&schema)?
        .with_policy(&q, true, false)?
        .with_predicates()
    };
    let mut control = create()?;
    control.focus(node("Ana"));
    let normal = control.think(Duration::from_secs(3))?;
    let mut z = create()?.with_verified_alternatives()?;
    z.focus(node("Ana"));
    db.update("clear", "CLEAR GRAPH <urn:g>")?;
    let result = z.think(Duration::from_secs(3))?;
    assert_eq!(normal.best.unwrap().values, result.best.unwrap().values);
    assert_eq!(normal.cost.probes, result.cost.probes);
    let before = snap.reader.metrics();
    let rival = z.select_verified(&selector, &profile)?;
    let after = snap.reader.metrics();
    assert_eq!((before.gets, before.reads), (after.gets, after.reads));
    assert_eq!(z.recall_trace().unwrap().extra_checks, 0);
    assert!(result.cost.retained <= SearchBudget::default().max_memory);
    assert_eq!(rival.unwrap().values, [oxrdf::Term::from(node("Ann"))]);
    Ok(())
}

#[test]
fn cursor_policy_learns_action_gains_and_abstains() -> Result<()> {
    use s3graph::policy::steering::{Action, Driver, Model, OptionValue};
    let mut features = [0.; 24];
    features[0] = 1.;
    let good = OptionValue {
        action: Action::Back,
        features,
    };
    let bad = OptionValue {
        action: Action::Stop,
        features,
    };
    let rows = [(good, 0.8), (bad, -0.3)];
    let model = Model::fit(Encoder.model(), &rows)?;
    assert_eq!(model.choose(&[bad, good]), Some(1));
    assert_eq!(model.choose(&[bad]), None);
    assert_eq!(model.choose(&[]), None);
    assert_eq!(model.choose(&[good, good]), Some(0));
    let mut bytes = vec![];
    model.save(&mut bytes)?;
    let mut restored = Model::load(bytes.as_slice())?;
    assert_eq!(restored.choose(&[good]), Some(0));
    restored.set_margin(model.gain(&good))?;
    assert_eq!(restored.choose(&[good]), None);
    assert!(restored.set_margin(f64::NAN).is_err());
    assert!(Model::fit("x", &[(good, f64::NAN)]).is_err());
    assert!(Model::load(&bytes[..bytes.len() - 1]).is_err());
    Ok(())
}

#[test]
fn steering_executes_legal_moves_without_bypassing_verification() -> Result<()> {
    use s3graph::policy::steering::{Action, Driver, Model, OptionValue};
    struct Pick(Option<Action>);
    impl Driver for Pick {
        fn choose(&self, m: &[OptionValue]) -> Option<usize> {
            m.iter().position(|x| Some(x.action) == self.0)
        }
    }
    struct Invalid;
    impl Driver for Invalid {
        fn choose(&self, m: &[OptionValue]) -> Option<usize> {
            Some(m.len())
        }
    }
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("v1","INSERT DATA {GRAPH <urn:g> { <urn:Ana> <urn:home> <urn:Rome> ; <urn:name> <urn:Ann> . <urn:Rome> <urn:name> <urn:City> }}")?;
    let snap = db.snapshot(None)?;
    db.update("v2", "CLEAR GRAPH <urn:g>")?;
    let ranker = vocab()?.attach(Policy::load(fit()?.as_slice())?)?;
    let text = "What is the home of Ana?";
    let q = ranker.question(&Encoder, text)?;
    let ontology = Ontology::new(&[]);
    let hits = [Hit {
        iri: "urn:Ana".into(),
        score: 0.9,
        cosine: 0.9,
        graph: "urn:g".into(),
        context: TripleContext {
            statement: Statement {
                subject: node("Ana").into(),
                predicate: node("name"),
                object: node("Ann").into(),
            },
            dependencies: vec![],
            text: String::new(),
        },
    }];
    let create = || {
        let mut z = SemanticZipper::new(
            text,
            &[],
            &hits,
            vec![Source::local(&snap.reader, "urn:g")?],
            SearchBudget {
                max_probes: 12,
                ..Default::default()
            },
        )?
        .autonomous(&ontology)?
        .with_policy(&q, true, false)?
        .with_predicates()?;
        z.focus(node("Ana"));
        Ok::<_, anyhow::Error>(z)
    };
    let time = Duration::from_secs(1);
    let default = create()?.think(time)?;
    let delegated = create()?.with_steering(&Pick(None))?.think(time)?;
    assert_eq!(default.best.unwrap().values, delegated.best.unwrap().values);
    let mut stopped = create()?.with_steering(&Pick(Some(Action::Stop)))?;
    let result = stopped.think(time)?;
    assert_eq!(result.stop, Stop::Verified);
    assert_eq!(
        result.best.unwrap().values,
        vec![oxrdf::Term::from(node("Ann"))]
    );
    assert_eq!(stopped.navigation().unwrap().verified, 1);
    assert_eq!(stopped.think(time)?.cost.probes, result.cost.probes);
    let mut pages = create()?.with_steering(&Pick(Some(Action::Page)))?;
    assert!(pages.think(time)?.cost.probes <= 12);
    assert!(
        pages
            .steering_trace()
            .unwrap()
            .steps
            .contains(&Some(Action::Page))
    );
    assert!(create()?.with_steering(&Invalid)?.think(time).is_err());
    let wrong = Model::fit(
        "other",
        &[(
            OptionValue {
                action: Action::Back,
                features: [0.; 24],
            },
            0.,
        )],
    )?;
    assert!(create()?.with_steering(&wrong).is_err());
    Ok(())
}
#[test]
fn steering_can_follow_an_observed_edge_then_restore_the_parent() -> Result<()> {
    use s3graph::{
        policy::steering::{Action, Driver, OptionValue},
        zipper::{
            Exploration,
            decision::{Decision, DecisionModel, Request},
        },
    };
    struct Return;
    impl Driver for Return {
        fn choose(&self, options: &[OptionValue]) -> Option<usize> {
            [Action::Back, Action::Follow]
                .iter()
                .find_map(|a| options.iter().position(|x| &x.action == a))
        }
    }
    impl DecisionModel for Return {
        fn decide(&self, r: &Request, _: Duration) -> Result<Decision> {
            Ok(Decision::Choice {
                probabilities: vec![0.; r.paths.len()],
                abstain: 1.,
            })
        }
    }
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update("v1","INSERT DATA {GRAPH <urn:g> { <urn:Ana> <urn:home> <urn:Rome> ; <urn:name> <urn:Ann> . <urn:Rome> <urn:name> <urn:City> }}")?;
    let snap = db.snapshot(None)?;
    let ranker = vocab()?.attach(Policy::load(fit()?.as_slice())?)?;
    let text = "What is the home of Ana?";
    let q = ranker.question(&Encoder, text)?;
    let ontology = Ontology::new(&[]);
    let mut z = SemanticZipper::new(
        text,
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            max_probes: 16,
            ..Default::default()
        },
    )?
    .autonomous(&ontology)?
    .with_policy(&q, true, false)?
    .with_predicates()?
    .with_exploration(&Return, Exploration::default())?
    .with_steering(&Return)?;
    z.focus(node("Ana"));
    let result = z.think(Duration::from_secs(2))?;
    let moves = &z.steering_trace().unwrap().steps;
    assert!(
        moves
            .windows(2)
            .any(|w| w == [Some(Action::Follow), Some(Action::Back)]),
        "{moves:?}"
    );
    assert!(z.exploration_trace().unwrap().returns > 0);
    assert!(result.cost.probes <= 16);
    assert!(result.best.is_some());
    Ok(())
}
