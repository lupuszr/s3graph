use anyhow::Result;
use oxrdf::NamedNode;
use s3graph::{
    qsrag::{Features, Model, Ranking, Request, Selection},
    tx::{Database, projection::Embedder},
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn fixture() -> Value {
    serde_json::from_str(include_str!("qsrag/reference.json")).unwrap()
}
fn load(w: &Value) -> Result<Model> {
    Model::load(serde_json::to_vec(w)?.as_slice())
}

#[test]
fn matches_torch_on_both_directions_with_parallel_heads_and_self_loop() -> Result<()> {
    let f = fixture();
    let model = load(&f["weights"])?;
    let mut graph = Features {
        encoder: "tiny",
        question: &[1., 0.],
        nodes: &[&[0., 1.], &[1., 1.], &[-1., 1.]],
        topics: &[true, false, false],
        relations: &[&[1., 0.], &[1., 1.]],
        triples: &[[0, 0, 1], [0, 1, 2], [1, 0, 2], [2, 1, 0], [1, 1, 1]],
    };
    let logits = model.logits(&graph)?;
    let (explained, traces) = model.explain_logits(&graph)?;
    assert_eq!(logits, explained);
    assert_eq!(traces.len(), logits.len());
    let attention: Vec<Vec<Vec<Vec<f32>>>> = serde_json::from_value(f["attention"].clone())?;
    for (e, trace) in traces.iter().enumerate() {
        for (dir, layers) in [&trace.forward, &trace.reverse].into_iter().enumerate() {
            assert_eq!(layers.len(), 2);
            for (layer, heads) in layers.iter().enumerate() {
                assert_eq!(heads.len(), 2);
                for (k, head) in heads.iter().enumerate() {
                    assert!((head.weight - attention[dir][layer][e][k]).abs() < 1e-5);
                    assert!(head.logit.is_finite() && head.alignment.is_finite());
                }
            }
        }
        let m = &trace.mlp;
        assert!(
            (m.question + m.subject + m.predicate + m.object - f64::from(logits[e])).abs() < 1e-5
        );
    }
    assert_eq!(traces[0].predicate_cosine, 1.);
    assert!((traces[1].predicate_cosine - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-12);
    let expected: Vec<f32> = serde_json::from_value(f["reference"].clone())?;
    assert_eq!(expected.len(), logits.len());
    for (&a, b) in logits.iter().zip(expected) {
        assert!((a - b).abs() < 1e-5, "{a} != {b}");
    }
    graph.question = &[0., 1.];
    assert_ne!(model.logits(&graph)?, logits);
    graph.question = &[0., f32::NAN];
    assert!(model.logits(&graph).is_err());
    graph.question = &[1., 0.];
    graph.encoder = "other";
    assert!(model.logits(&graph).is_err());
    graph.encoder = "tiny";
    graph.triples = &[[0, 2, 0]];
    assert!(model.logits(&graph).is_err());
    Ok(())
}

#[test]
fn rejects_invalid_shapes_and_unknown_formats() {
    for (key, bad) in [
        ("heads", json!(0)),
        ("width", json!(usize::MAX)),
        ("encoder", json!("")),
        ("reverse", json!([])),
        ("format", json!("v2")),
        ("first", json!([1])),
    ] {
        let mut w = fixture()["weights"].take();
        w[key] = bad;
        assert!(load(&w).is_err());
    }
    let mut w = fixture()["weights"].take();
    w["forward"][0]["attention"] = json!([]);
    assert!(load(&w).is_err());
}

#[test]
fn top_p_applies_strict_gate_then_softmax_and_clamps() -> Result<()> {
    let select = |gate, mass, min, max| Selection::Adaptive {
        gate,
        mass,
        min,
        max,
    };
    assert!(select(0.5, 0.9, 50, 200).select(&[0., -100.])?.is_empty());
    assert_eq!(select(0.5, 0.5, 1, 9).select(&[0., 2., 2.])?, [1, 2]);
    assert_eq!(select(0., 0.9, 1, 2).select(&[999., 1004., 998.])?, [1]);
    assert_eq!(select(0., 0.9, 2, 4).select(&[999., 1004., 998.])?, [1, 0]);
    assert_eq!(select(0., 1., 1, 2).select(&[1., 1., 1.])?, [0, 1]);
    assert_eq!(Selection::TopK(2).select(&[-1., -4., -2.])?, [0, 2]);
    assert!(select(0., 0.9, 3, 1).select(&[]).is_err());
    assert!(Selection::TopK(1).select(&[f32::INFINITY]).is_err());
    Ok(())
}

#[test]
fn paths_pack_shared_bridges_once_and_respect_budget_and_gate() -> Result<()> {
    // First hop is stored in reverse. Its two children score highest independently.
    let graph = Features {
        encoder: "tiny",
        question: &[1., 0.],
        nodes: &[[1., 0.].as_slice(); 5],
        topics: &[true, false, false, false, false],
        relations: &[&[1., 0.]],
        triples: &[[1, 0, 0], [1, 0, 2], [1, 0, 3], [0, 0, 4]],
    };
    let logits = [1., 6., 5., 2.];
    let top = |ranking: Ranking, k| ranking.select(&graph, &logits, Selection::TopK(k));
    assert_eq!(top(Ranking::Triples, 2)?, [1, 2]);
    assert_eq!(top(Ranking::Hybrid, 2)?, [1, 2]);
    for mode in [Ranking::Paths, Ranking::LogitPaths] {
        assert_eq!(top(mode, 1)?, [3]);
        assert_eq!(top(mode, 2)?, [0, 1]);
        assert_eq!(top(mode, 3)?, [0, 1, 2]);
        assert_eq!(top(mode, 10)?, [0, 1, 2, 3]);
    }
    let gated = Selection::Adaptive {
        gate: 0.8,
        mass: 1.,
        min: 1,
        max: 4,
    };
    // The rejected bridge must not sneak back in. The reachable edge comes first.
    assert_eq!(Ranking::Paths.select(&graph, &logits, gated)?, [3, 1, 2]);
    assert!(Ranking::Paths.select(&graph, &[1.], gated).is_err());
    Ok(())
}

#[test]
fn a_strong_prefix_cannot_keep_promoting_weak_siblings() -> Result<()> {
    let graph = Features {
        encoder: "tiny",
        question: &[1., 0.],
        nodes: &[[1., 0.].as_slice(); 6],
        topics: &[true, false, false, false, false, false],
        relations: &[&[1., 0.]],
        triples: &[[0, 0, 1], [1, 0, 2], [1, 0, 3], [0, 0, 4], [0, 0, 5]],
    };
    let logits = [10., 8., 1., 4., -15.];
    assert_eq!(
        Ranking::Paths.select(&graph, &logits, Selection::TopK(3))?,
        [0, 1, 3]
    );
    Ok(())
}

#[test]
fn chains_keep_the_prefix_signal_but_charge_for_branching() -> Result<()> {
    let mut g = Features {
        encoder: "tiny",
        question: &[1., 0.],
        nodes: &[[1., 0.].as_slice(); 6],
        topics: &[true, false, false, false, false, false],
        relations: &[&[1., 0.]],
        triples: &[[0, 0, 1], [1, 0, 2], [1, 0, 3], [0, 0, 4], [0, 0, 5]],
    };
    let logits = [10., 9., 4., 5., -3.];
    for diversify in [false, true] {
        let suffix = Ranking::paths(false, diversify);
        let whole = Ranking::paths(true, diversify);
        assert_eq!(suffix.select(&g, &logits, Selection::TopK(3))?, [0, 1, 3]);
        assert_eq!(whole.select(&g, &logits, Selection::TopK(3))?, [0, 1, 2]);
    }
    // With identical edge scores a continuation through the hub costs more.
    g.triples = &[[0, 0, 1], [1, 0, 2], [1, 0, 3], [0, 0, 4], [4, 0, 5]];
    assert_eq!(
        Ranking::Chains.select(&g, &[0.; 5], Selection::TopK(3))?,
        [0, 3, 4]
    );
    Ok(())
}

#[test]
fn diversity_discounts_only_repeated_claims_and_keeps_the_budget() -> Result<()> {
    let g = Features {
        encoder: "tiny",
        question: &[1., 0.],
        nodes: &[[1., 0.].as_slice(); 4],
        topics: &[true, false, false, false],
        relations: &[&[1., 0.], &[1., 0.]],
        // Same predicate and object on a different subject, then a new
        // predicate and a distinct object with the same node embedding.
        triples: &[[0, 0, 1], [2, 0, 1], [0, 1, 1], [0, 0, 3]],
    };
    let top = |mode: Ranking| mode.select(&g, &[0.; 4], Selection::TopK(4));
    assert_eq!(top(Ranking::Paths)?, [0, 1, 2, 3]);
    assert_eq!(top(Ranking::DiversePaths)?, [0, 2, 3, 1]);
    assert_eq!(top(Ranking::DiverseChains)?, [0, 2, 3, 1]);
    let gate = Selection::Adaptive {
        gate: 0.5,
        mass: 1.,
        min: 3,
        max: 4,
    };
    for mode in [
        Ranking::Chains,
        Ranking::DiversePaths,
        Ranking::DiverseChains,
    ] {
        let selected = mode.select(&g, &[-10., 3., 2., 1.], gate)?;
        assert_eq!(selected.len(), 3);
        assert!(!selected.contains(&0));
        assert!(selected.iter().position(|&e| e == 2) < selected.iter().position(|&e| e == 1));
    }
    Ok(())
}

#[test]
fn adaptive_paths_use_only_eligible_non_topic_repeats_and_match_the_chosen_mode() -> Result<()> {
    // Unique node IDs deliberately have identical embeddings. Only RDF identity counts.
    let mut topics = vec![false; 66];
    topics[0] = true;
    let triples: Vec<_> = std::iter::once([0, 0, 1])
        .chain((2..66).map(|n| [n, 0, 1]))
        .collect();
    let nodes = vec![[1., 0.].as_slice(); topics.len()];
    let mut graph = Features {
        encoder: "tiny",
        question: &[1., 0.],
        nodes: &nodes,
        topics: &topics,
        relations: &[&[1., 0.], &[0., 1.]],
        triples: &triples,
    };
    let logits = vec![1.; triples.len()];
    let check =
        |g: &Features<'_>, scores: &[f32], selection: Selection, expected: Ranking| -> Result<_> {
            let (ids, decision) =
                Ranking::AdaptivePaths.select_with_decision(g, scores, selection)?;
            let decision = decision.unwrap();
            assert_eq!(decision.chosen, expected);
            assert_eq!(decision.budget, ids.len());
            assert_eq!(ids, expected.select(g, scores, selection)?);
            Ok(decision)
        };
    check(&graph, &logits, Selection::TopK(49), Ranking::Paths)?;
    check(&graph, &logits, Selection::TopK(65), Ranking::Paths)?;
    let majority = check(&graph, &logits, Selection::TopK(50), Ranking::Chains)?;
    assert_eq!(
        (majority.inspected, majority.largest_group, majority.repeats),
        (65, 64, 63)
    );
    let all = check(&graph, &logits, Selection::TopK(usize::MAX), Ranking::Paths)?;
    assert_eq!((all.inspected, all.budget), (65, 65));
    let different: Vec<_> = triples
        .iter()
        .enumerate()
        .map(|(i, &t)| if i <= 25 { t } else { [1, 1, i + 1] })
        .collect();
    graph.triples = &different;
    let split = check(&graph, &logits, Selection::TopK(50), Ranking::DiversePaths)?;
    assert_eq!((split.largest_group, split.repeats), (25, 24));
    let mut filtered = logits.clone();
    filtered[1..26].fill(-100.);
    let gate = Selection::Adaptive {
        gate: 0.5,
        mass: 1.,
        min: 50,
        max: 50,
    };
    let decision = check(&graph, &filtered, gate, Ranking::Paths)?;
    assert_eq!((decision.eligible, decision.repeats), (40, 0));
    check(&graph, &vec![-100.; triples.len()], gate, Ranking::Paths)?;
    let mut both_topics = topics.clone();
    both_topics[1] = true;
    graph.topics = &both_topics;
    graph.triples = &triples;
    let direct = check(&graph, &logits, Selection::TopK(50), Ranking::Paths)?;
    assert_eq!((direct.largest_group, direct.repeats), (0, 0));
    Ok(())
}

#[test]
fn fixed_budget_looks_past_the_cutoff_without_returning_more_facts() -> Result<()> {
    assert_eq!(Ranking::default(), Ranking::AdaptivePaths);
    let mut topics = vec![false; 303];
    topics[0] = true;
    let nodes = vec![[1., 0.].as_slice(); topics.len()];
    let mut triples: Vec<_> = (1..=100).map(|i| [0, 0, i]).collect();
    triples.extend((101..=200).map(|i| [i, 1, 1]));
    triples.extend((201..=302).map(|i| [i, 1, 1]));
    let graph = Features {
        encoder: "tiny",
        question: &[1., 0.],
        nodes: &nodes,
        topics: &topics,
        relations: &[&[1., 0.], &[0., 1.]],
        triples: &triples,
    };
    let logits = vec![0.; triples.len()];
    let fixed = Selection::TopK(100);
    let (ids, decision) = Ranking::default().select_with_decision(&graph, &logits, fixed)?;
    let decision = decision.unwrap();
    assert_eq!(
        (decision.inspected, decision.budget, ids.len()),
        (200, 100, 100)
    );
    assert_eq!((decision.largest_group, decision.repeats), (100, 99));
    assert_eq!(decision.chosen, Ranking::DiversePaths);
    assert_eq!(ids, Ranking::DiversePaths.select(&graph, &logits, fixed)?);
    let mass = Selection::Adaptive {
        gate: 0.,
        mass: 1.,
        min: 100,
        max: 100,
    };
    let (_, route) = Ranking::default().select_with_decision(&graph, &logits, mass)?;
    let route = route.unwrap();
    assert_eq!((route.inspected, route.chosen), (100, Ranking::Paths));
    // Repeats outside both initial windows can still enter a selected path.
    let mut tail = triples.clone();
    for (i, t) in tail[100..200].iter_mut().enumerate() {
        *t = [1, 1, i + 101];
    }
    let distant = Features {
        triples: &tail,
        ..graph
    };
    let (ids, route) = Ranking::default().select_with_decision(&distant, &logits, fixed)?;
    let route = route.unwrap();
    assert_eq!((route.inspected, route.repeats, ids.len()), (203, 2, 100));
    assert_eq!(route.chosen, Ranking::DiversePaths);
    assert_eq!(ids, Ranking::DiversePaths.select(&distant, &logits, fixed)?);
    assert!(
        Ranking::default()
            .select(&distant, &logits, Selection::TopK(0))
            .is_err()
    );
    Ok(())
}

#[test]
fn paths_choose_best_shortest_prefix_across_topics_and_keep_cycles_bounded() -> Result<()> {
    let mut graph = Features {
        encoder: "tiny",
        question: &[1., 0.],
        nodes: &[[1., 0.].as_slice(); 6],
        topics: &[true, true, false, false, false, false],
        relations: &[&[1., 0.], &[-1., 0.]],
        triples: &[
            [0, 1, 2],
            [1, 0, 2],
            [2, 0, 3],
            [4, 0, 3],
            [4, 0, 4],
            [5, 1, 5],
        ],
    };
    // Constant logits. Cosine alone distinguishes the competing prefixes.
    let logits = [0.; 6];
    assert_eq!(
        Ranking::Paths.select(&graph, &logits, Selection::TopK(4))?,
        [1, 2, 3, 4]
    );
    assert_eq!(
        Ranking::Paths.select(&graph, &logits, Selection::TopK(3))?,
        [1, 2, 3]
    );
    assert_eq!(
        Ranking::Paths.select(&graph, &logits, Selection::TopK(6))?,
        [1, 2, 3, 4, 0, 5]
    );
    graph.triples = &[
        [0, 1, 2],
        [0, 0, 2],
        [2, 0, 3],
        [2, 0, 4],
        [4, 0, 3],
        [4, 0, 5],
    ];
    for k in 1..=6 {
        let selected = Ranking::Paths.select(&graph, &logits, Selection::TopK(k))?;
        let mut reached = graph.topics.to_vec();
        assert_eq!(selected.len(), k);
        for (at, &edge) in selected.iter().enumerate() {
            let [s, _, t] = graph.triples[edge];
            assert!(reached[s] || reached[t]);
            assert!(!selected[..at].contains(&edge));
            reached[s] = true;
            reached[t] = true;
        }
    }
    graph.relations = &[&[0., 0.], &[1., 0.]];
    assert!(
        Ranking::Paths
            .select(&graph, &logits, Selection::TopK(1))
            .is_err()
    );
    Ok(())
}

#[derive(Default, Clone)]
struct Recorder(Arc<Mutex<Vec<Vec<String>>>>);
impl Embedder for Recorder {
    fn model(&self) -> &str {
        "tiny"
    }
    fn dimensions(&self) -> usize {
        2
    }
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        self.0
            .lock()
            .unwrap()
            .push(texts.iter().map(|s| s.to_string()).collect());
        Ok(texts
            .iter()
            .map(|s| vec![1., s.len() as f32 / 10.])
            .collect())
    }
}

#[test]
fn a_hub_retains_its_edges_and_a_quieter_route_can_still_expand_the_same_neighbor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.into_graph_store()?;
    db.update(
        "hub",
        r#"INSERT DATA {
            <urn:start> <urn:p> <urn:hub>, <urn:other> .
            <urn:hub> <urn:r> <urn:dead>, <urn:both> .
            <urn:other> <urn:q> <urn:both> .
            <urn:dead> <urn:name> "excluded" .
            <urn:both> <urn:name> "reachable" .
        }"#,
    )?;
    let req = Request {
        question: "Which name?",
        graph: None,
        topics: vec![NamedNode::new("urn:start")?],
        hops: 3,
        max_candidates: 20,
        selection: Selection::TopK(20),
        ranking: Ranking::Paths,
    };
    let model = load(&fixture()["weights"])?;
    let encoder = Recorder::default();
    let snapshot = db.read(None)?;
    let reader = &snapshot.reader;
    let capped = model.retrieve_with_fanout_limit(reader, &encoder, &req, 2)?;
    assert_eq!((capped.candidates, capped.stopped_at_hubs), (6, 1));
    assert!(!capped.truncated);
    let text = capped.prompt()?;
    assert!(text.contains("urn:dead") && text.contains("reachable") && !text.contains("excluded"));
    let trace = model.explain_with_fanout_limit(reader, &encoder, &req, 2)?;
    assert_eq!(trace.evidence.prompt()?, text);
    assert_eq!(trace.ranking.len(), capped.candidates);
    assert!(
        trace
            .ranking
            .iter()
            .all(|t| !t.trace.forward.is_empty() && !t.trace.reverse.is_empty())
    );
    assert!(
        model
            .explain_with_fanout_limit(reader, &encoder, &req, 0)
            .is_err()
    );
    let all = model.retrieve(reader, &encoder, &req)?;
    assert_eq!((all.candidates, all.stopped_at_hubs), (7, 0));
    assert_eq!(
        all.prompt()?,
        model
            .retrieve_with_fanout_limit(reader, &encoder, &req, 3)?
            .prompt()?
    );
    assert!(
        model
            .retrieve_with_fanout_limit(reader, &encoder, &req, 0)
            .is_err()
    );
    Ok(())
}

#[test]
fn neighborhood_preserves_scope_direction_identity_history_and_budget() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let encoder = Recorder::default();
    let db = Database::local(dir.path())?
        .with_embedder(encoder.clone())?
        .into_graph_store()?;
    db.update(
        "a",
        r#"INSERT DATA {
        <urn:alice> <urn:p> "default" .
        GRAPH <urn:g> { <urn:alice> <urn:p> <urn:bob> . <urn:c> <urn:p> <urn:alice> . }
        GRAPH <urn:other> { <urn:alice> <urn:p> "secret" . }
    }"#,
    )?;
    let version = db.read(None)?.version;
    db.update(
        "b",
        r#"INSERT DATA { GRAPH <urn:g> {
        <urn:alice> <urn:p> <urn:bob> .
        <urn:bob> <urn:city> "Paris"@fr .
        <urn:bob> <urn:city> "Paris"@en .
        <urn:c> <urn:self> <urn:c> .
    }}"#,
    )?;
    let mut req = Request {
        question: "Where?",
        graph: Some(NamedNode::new("urn:g")?),
        topics: vec![NamedNode::new("urn:alice")?],
        hops: 2,
        max_candidates: 5,
        selection: Selection::TopK(10),
        ranking: Ranking::Triples,
    };
    let model = load(&fixture()["weights"])?;
    let e = db.qsrag(None, &model, &req)?;
    assert_eq!(e.candidates, 5);
    assert!(!e.truncated);
    let prompt = e.prompt()?;
    assert!(prompt.contains("@fr") && prompt.contains("@en") && !prompt.contains("secret"));
    assert_eq!(e.triples.len(), 5);
    let calls = encoder.0.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].iter().filter(|s| *s == "Paris").count(), 1);
    assert!(calls[0].windows(2).all(|pair| pair[0] < pair[1]));
    req.selection = Selection::TopK(2);
    let explained = db.explain_qsrag(None, &model, &req)?;
    assert_eq!(encoder.0.lock().unwrap().len(), 2);
    assert_eq!(explained.ranking.len(), 5);
    assert_eq!(explained.evidence.triples.len(), 2);
    for (i, row) in explained.ranking.iter().enumerate() {
        assert_eq!(row.rank, i + 1);
        assert_eq!(row.selected, i < 2);
        assert_eq!(row.hit.statement, e.triples[i].statement);
        assert_eq!(row.hit.confidence, e.triples[i].confidence);
    }
    req.selection = Selection::Adaptive {
        gate: 1.,
        mass: 0.9,
        min: 1,
        max: 2,
    };
    let rejected = db.explain_qsrag(None, &model, &req)?;
    assert!(rejected.evidence.triples.is_empty());
    assert_eq!(rejected.ranking.len(), 5);
    assert!(rejected.ranking.iter().all(|row| !row.selected));
    req.selection = Selection::TopK(10);
    req.ranking = Ranking::Paths;
    let calls = encoder.0.lock().unwrap().len();
    let paths = db.explain_qsrag(None, &model, &req)?;
    assert_eq!(encoder.0.lock().unwrap().len(), calls + 1);
    assert_eq!(paths.evidence.triples.len(), 5);
    for row in &paths.ranking {
        let r = row.rerank.as_ref().unwrap();
        let position = r.position.unwrap();
        assert_eq!(
            paths.evidence.triples[position - 1].statement,
            row.hit.statement
        );
        if let Some(rank) = r.parent_rank {
            let parent = paths.ranking[rank - 1].rerank.as_ref().unwrap();
            assert_eq!(r.hops, 2);
            assert!(parent.position.unwrap() < position);
            assert_eq!(parent.score + r.edge_score, r.score);
        } else {
            assert_eq!(r.hops, 1);
        }
    }
    assert_eq!(
        paths
            .ranking
            .iter()
            .filter(|r| r.rerank.as_ref().unwrap().hops == 2)
            .count(),
        3
    );
    assert_eq!(db.qsrag(Some(version), &model, &req)?.candidates, 2);
    req.hops = 1;
    assert_eq!(db.qsrag(None, &model, &req)?.candidates, 2);
    req.max_candidates = 1;
    let capped = db.qsrag(None, &model, &req)?;
    assert!(capped.truncated);
    assert_eq!(capped.candidates, 1);
    assert_eq!(encoder.0.lock().unwrap().last().unwrap().len(), 4);
    req.graph = None;
    assert!(db.qsrag(None, &model, &req)?.prompt()?.contains("default"));
    req.graph = Some(NamedNode::new("urn:none")?);
    let count = encoder.0.lock().unwrap().len();
    assert_eq!(db.qsrag(None, &model, &req)?.candidates, 0);
    assert!(db.explain_qsrag(None, &model, &req)?.ranking.is_empty());
    assert_eq!(encoder.0.lock().unwrap().len(), count);
    Ok(())
}

#[test]
fn cli_uses_registered_vectors_and_emits_prompt_or_json() -> Result<()> {
    use std::{fs, process::Command};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    fs::write(
        root.join("tiny.json"),
        serde_json::to_vec(&fixture()["weights"])?,
    )?;
    fs::write(
        root.join("vectors.json"),
        serde_json::to_vec(&json!({
            "model":"tiny","dimensions":2,
            "vectors":{"Who?":[1,0],"a":[1,1],"friend":[0,1],"b":[-1,1]}
        }))?,
    )?;
    let db = Database::local(root.join("db"))?.into_graph_store()?;
    db.update(
        "a",
        "INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:friend> <urn:b> } }",
    )?;
    drop(db);
    let mut command = Command::new(env!("CARGO_BIN_EXE_s3graph"));
    command.current_dir(root).args([
        "tx",
        "db",
        "--vectors",
        "vectors.json",
        "qsrag",
        "--graph",
        "urn:g",
        "--topic",
        "urn:b",
        "--weights",
        "tiny.json",
        "--top-k",
        "1",
        "Who?",
    ]);
    let output = command.output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(value["triples"][0]["predicate"], "<urn:friend>");
    assert!(value.get("ranking").is_none());
    let explained = Command::new(command.get_program())
        .args(command.get_args())
        .current_dir(root)
        .arg("--explain")
        .output()?;
    assert!(explained.status.success());
    let trace: Value = serde_json::from_slice(&explained.stdout)?;
    assert_eq!(trace["triples"], value["triples"]);
    assert_eq!(trace["ranking"][0]["reverse"][1][0]["weight"], 1.);
    assert_eq!(value["decision"]["chosen"], "paths");
    assert_eq!(trace["decision"], value["decision"]);
    assert_eq!(trace["ranking"][0]["rerank"]["position"], 1);
    let raw = Command::new(command.get_program())
        .args(command.get_args())
        .current_dir(root)
        .args(["--triples", "--explain"])
        .output()?;
    assert!(raw.status.success());
    let raw: Value = serde_json::from_slice(&raw.stdout)?;
    assert!(raw["ranking"][0].get("rerank").is_none());
    assert!(raw.get("decision").is_none());
    assert_eq!(raw["triples"], value["triples"]);
    let reranked = Command::new(command.get_program())
        .args(command.get_args())
        .current_dir(root)
        .args(["--paths", "--explain"])
        .output()?;
    assert!(reranked.status.success());
    let paths: Value = serde_json::from_slice(&reranked.stdout)?;
    assert_eq!(paths["ranking"][0]["rerank"]["position"], 1);
    assert_eq!(paths["ranking"][0]["rerank"]["hops"], 1);
    assert_eq!(paths["triples"], value["triples"]);
    assert!(paths.get("decision").is_none());
    let adaptive = Command::new(command.get_program())
        .args(command.get_args())
        .current_dir(root)
        .args(["--adaptive-ranking", "--explain"])
        .output()?;
    assert!(adaptive.status.success());
    let auto: Value = serde_json::from_slice(&adaptive.stdout)?;
    assert_eq!(auto, trace);
    assert_eq!(auto["decision"]["chosen"], "paths");
    assert_eq!(auto["triples"], paths["triples"]);
    for manual in ["--whole-chains", "--diversify", "--triples"] {
        assert!(
            !Command::new(command.get_program())
                .args(command.get_args())
                .current_dir(root)
                .args(["--adaptive-ranking", "--paths", manual])
                .output()?
                .status
                .success()
        );
    }
    for flags in [
        vec!["--whole-chains"],
        vec!["--diversify"],
        vec!["--whole-chains", "--diversify"],
    ] {
        let result = Command::new(command.get_program())
            .args(command.get_args())
            .current_dir(root)
            .args(["--paths", "--explain"])
            .args(&flags)
            .output()?;
        assert!(result.status.success());
        let data: Value = serde_json::from_slice(&result.stdout)?;
        assert_eq!(data["triples"], value["triples"]);
        assert_eq!(
            data["ranking"][0]["rerank"]["repeat_rank"].is_number(),
            flags.contains(&"--diversify")
        );
    }
    let prompt = command.arg("--prompt").output()?;
    assert!(prompt.status.success());
    assert!(String::from_utf8(prompt.stdout)?.contains("Who?"));
    assert!(!command.arg("--explain").output()?.status.success());
    Ok(())
}
