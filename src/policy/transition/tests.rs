use super::*;
use crate::policy::{Network, Policy, Vocabulary};
use std::collections::BTreeMap;

fn ranker() -> Ranker {
    let zero = Network {
        bias: [0.; 16],
        weights: [[0.; 16]; 16],
        out: [0.; 16],
    };
    let policy = Policy {
        format: "s3graph-predicate-policy-1".into(),
        model: "test".into(),
        questions: vec![0.; 2],
        passages: vec![0.; 2],
        rank: zero.clone(),
        navigate: zero,
    };
    let mut entries = BTreeMap::new();
    entries.insert(
        oxrdf::NamedNode::new("urn:a").unwrap(),
        Relation {
            words: vec!["alpha".into()],
            vector: vec![1., 0.],
            centered: vec![1., 0.],
        },
    );
    Ranker {
        policy,
        vocab: Vocabulary {
            model: "test".into(),
            dimensions: 2,
            entries,
        },
    }
}

fn menu(route: bool) -> Request {
    let mut paths = vec![
        "Inspect -[alpha]-> value".into(),
        "Inspect <-[unmapped]- value".into(),
    ];
    if route {
        paths.extend([
            "Inspect outgoing relations of the focus".into(),
            "Inspect incoming relations of the focus".into(),
        ]);
    }
    Request {
        question: "alpha?".into(),
        paths,
        context: None,
        check: None,
    }
}
fn facts() -> FactRequest {
    FactRequest {
        question: "alpha?".into(),
        focus: "subject".into(),
        facts: vec![
            "subject — alpha → target".into(),
            "other — unknown → subject".into(),
        ],
        context: None,
    }
}
fn trained(index: &Index<'_>, q: &Question<'_>, validation: bool) -> Result<Vec<u8>> {
    let mut t = Training::new(index);
    for is_route in [true, false] {
        let r = menu(is_route);
        t.menu(q, &r, &[(Some(0), 1.), (Some(1), 0.), (None, 0.)], false)?;
        if validation {
            t.menu(q, &r, &[(Some(1), 1.), (Some(0), 0.)], true)?;
        }
    }
    for i in 0..2 {
        t.vote(q, &facts(), i, i == 0, false)?;
    }
    let (m, _) = t.fit(27, 24)?;
    let mut bytes = vec![];
    m.save(&mut bytes)?;
    Ok(bytes)
}

#[test]
fn training_does_not_learn_from_validation_and_choices_permute() -> Result<()> {
    let r = ranker();
    let index = Index::new(&r);
    let q = r.from_vector("alpha?", "test", vec![1., 0.])?;
    let bytes = trained(&index, &q, true)?;
    assert_eq!(bytes, trained(&index, &q, false)?);
    let model = Model::load(&bytes[..])?;
    assert_eq!(model.parameters(), 2451);
    let c = model.bind(index.state(&q)?)?;
    let choose = |r: &Request| -> Result<(Vec<f64>, f64)> {
        let d = c.decide(r, Duration::from_secs(1))?;
        d.validate(r)?;
        let Decision::Choice {
            probabilities,
            abstain,
        } = d
        else {
            unreachable!()
        };
        Ok((probabilities, abstain))
    };
    for is_route in [true, false] {
        let mut request = menu(is_route);
        let (before, a) = choose(&request)?;
        assert!(before[0] > before[1]);
        request.paths.swap(0, 1);
        let (after, b) = choose(&request)?;
        assert!(
            (before[0] - after[1]).abs() < 1e-6
                && (before[1] - after[0]).abs() < 1e-6
                && (a - b).abs() < 1e-6
        );
    }
    let scores = c.score(&facts(), Duration::from_secs(1))?;
    assert!(scores[0] > scores[1]);
    Ok(())
}

#[test]
fn checks_context_model_and_menu_bounds() -> Result<()> {
    let r = ranker();
    let index = Index::new(&r);
    let q = r.from_vector("alpha?", "test", vec![1., 0.])?;
    assert!(Index::new(&ranker()).state(&q).is_err());
    let mut training = Training::new(&index);
    assert!(
        training
            .menu(&q, &menu(false), &[(Some(2), 1.)], false)
            .is_err()
    );
    assert!(
        training
            .menu(&q, &menu(false), &[(None, 0.), (None, 1.)], false)
            .is_err()
    );
    assert!(
        training
            .menu(&q, &menu(false), &[(Some(0), f64::NAN)], false)
            .is_err()
    );
    let bytes = trained(&index, &q, false)?;
    assert!(Model::load(&bytes[..bytes.len() - 1]).is_err());
    let mut m = Model::load(&bytes[..])?;
    let c = m.bind(index.state(&q)?)?;
    let mut menu = menu(false);
    assert!(c.decide(&menu, Duration::ZERO).is_err());
    menu.question = "different".into();
    assert!(c.decide(&menu, Duration::from_secs(1)).is_err());
    m.encoder = "different".into();
    assert!(m.bind(index.state(&q)?).is_err());
    m.route.offset = f32::MAX;
    assert!(Model::load(&serde_json::to_vec(&m)?[..]).is_err());
    Ok(())
}

#[test]
fn edge_direction_and_sample_boundaries() {
    assert_eq!(edge("Follow <-[alpha]- target"), Some(("alpha", true)));
    assert_eq!(
        edge("Inspect -[alpha]-> value (example <-[beta]- value, 1 seen)"),
        Some(("alpha", false))
    );
    assert_eq!(edge("Inspect outgoing relations of the focus"), None);
}

#[test]
fn recurrent_state_is_ordered_and_can_learn_a_preference() {
    use rand::{SeedableRng, rngs::StdRng};
    let mut g = gru::Gru::init(&mut StdRng::seed_from_u64(17));
    let a = [1., 0., 0., 0., 0., 0., 0., 0.];
    let b = [0., 1., 0., 0., 0., 0., 0., 0.];
    let scores = |g: &gru::Gru| {
        let ab = g.next(g.next([0.; 8], a), b);
        let ba = g.next(g.next([0.; 8], b), a);
        (g.score(&ab, &a), g.score(&ba, &a))
    };
    let before = scores(&g);
    assert_ne!(before.0, before.1);
    for _ in 0..70 {
        g.learn(&[a, b], a, 0.1);
        g.learn(&[b, a], a.map(|x| -x), 0.1);
    }
    let after = scores(&g);
    assert!(after.0 > before.0 && after.1 < before.1);
    assert!(g.valid());
}

#[test]
fn context_observes_orientation_without_inventing_types() -> Result<()> {
    use super::neighborhood::Space;
    use crate::tx::projection::{Statement, Vectors};
    let ranker = ranker();
    let index = Index::new(&ranker);
    let q = ranker.from_vector("alpha?", "test", vec![1., 0.])?;
    let facts = [Statement {
        subject: "<urn:alpha>".parse()?,
        predicate: oxrdf::vocab::rdfs::RANGE.into_owned(),
        object: "<urn:target>".parse()?,
    }];
    let vectors = Vectors {
        model: "test".into(),
        dimensions: 2,
        vectors: BTreeMap::from([
            ("target".into(), vec![1., 0.]),
            ("other".into(), vec![0., 1.]),
        ]),
    };
    let space = Space::new(vectors, &facts, &ranker)?;
    let rows = space.signals(
        &index.state(&q)?,
        "subject",
        &[
            "subject — alpha → target".into(),
            "other — alpha → subject".into(),
            "subject — unknown → unseen".into(),
        ],
        true,
    );
    assert_eq!(rows[0][2], 1.);
    assert_eq!(rows[0][3], 1.);
    assert_eq!(rows[1][3], 0.);
    assert_eq!(rows[2][10..], [0., 0.]);
    Ok(())
}

#[test]
fn learned_arms_isolate_state_and_do_not_update_at_inference() -> Result<()> {
    use super::{learning::*, neighborhood::Space};
    use crate::tx::projection::Vectors;
    let ranker = ranker();
    let index = Index::new(&ranker);
    let q = ranker.from_vector("alpha?", "test", vec![1., 0.])?;
    let base = Model::load(&trained(&index, &q, false)?[..])?;
    let bind = || base.bind(index.state(&q)?);
    let space = Space::new(
        Vectors {
            model: "test".into(),
            dimensions: 2,
            vectors: BTreeMap::from([("target".into(), vec![1., 0.])]),
        },
        &[],
        &ranker,
    )?;
    let mut set = Corpus::default();
    let a = menu(true);
    let b = menu(false);
    for req in [&a, &b] {
        set.push(
            &bind()?,
            &space,
            Outcome {
                input: req,
                history: vec![(&a, 0)],
                observed: vec![(Some(0), 1., 0.), (None, 0., 1.)],
                imitate: vec![0],
            },
        )?;
    }
    set.vote(&bind()?, &space, &facts(), 0, true)?;
    let model = set.fit(17, "base".into())?;
    let encode = |m: &Learned| {
        let mut bytes = vec![];
        m.save(&mut bytes).unwrap();
        bytes
    };
    let bytes = encode(&model);
    assert!(Learned::load(&bytes[..], "other").is_err());
    let model = Learned::load(&bytes[..], "base")?;
    assert!(model.bind(bind()?, None, None).is_err());
    let time = Duration::from_secs(1);
    for (m, expected) in [
        (Mode::Context, [2, 2, 0, 0, 0]),
        (Mode::Memory, [2, 0, 1, 0, 0]),
        (Mode::Value, [2, 0, 0, 2, 0]),
        (Mode::Online, [2, 0, 0, 0, 2]),
        (Mode::All, [2, 2, 1, 2, 2]),
    ] {
        let model = model.variant(m);
        let agent = model.bind(bind()?, Some(&space), None)?;
        let other = model.bind(bind()?, Some(&space), None)?;
        assert!(agent.decide(&b, Duration::ZERO).is_err());
        let initial = agent.decide(&a, time)?;
        agent.decide(&b, time)?.validate(&b)?;
        assert_eq!(&agent.counters()?[..5], &expected);
        assert_eq!(other.counters()?, [0; 6]);
        assert_eq!(
            serde_json::to_value(initial)?,
            serde_json::to_value(other.decide(&a, time)?)?
        );
        facts().validate(&agent.score(&facts(), time)?)?;
    }
    assert_eq!(bytes, encode(&model));
    let mut online = model.variant(Mode::Online);
    let mut grads = vec![];
    for seed in 0..15 {
        let agent = online.bind(bind()?, None, Some(seed))?;
        let Decision::Choice {
            probabilities,
            abstain,
        } = agent.decide(&a, time)?
        else {
            unreachable!()
        };
        assert_eq!(probabilities.iter().sum::<f64>() + abstain, 1.);
        grads.push((agent.gradient()?, probabilities[0] as f32));
    }
    let before = encode(&online);
    let mut tied = grads.clone();
    for (_, r) in &mut tied {
        *r = 0.5;
    }
    online.reinforce(&tied)?;
    assert_eq!(before, encode(&online));
    online.reinforce(&grads)?;
    assert_ne!(before, encode(&online));
    Ok(())
}
