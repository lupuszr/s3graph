//! Deterministic pairwise logistic ranking with hard negatives. The optimizers
//! operate on projected features, never update encoder weights or access RDF.
use super::*;
use rand::{Rng, SeedableRng, rngs::StdRng, seq::SliceRandom};
use std::collections::BTreeSet;

pub struct Demonstration {
    pub text: String,
    pub path: Vec<Step>,
}
#[derive(Serialize)]
pub struct FitReport {
    pub examples: usize,
    pub multi_hop: usize,
    pub rank_pairs: usize,
    pub navigation_pairs: usize,
    pub epochs: usize,
    pub seed: u64,
}
fn mean<'a>(rows: impl Iterator<Item = &'a [f32]>, dim: usize) -> Vec<f32> {
    let mut v = vec![0.; dim];
    let mut n = 0;
    for row in rows {
        n += 1;
        for (x, y) in v.iter_mut().zip(row) {
            *x += *y
        }
    }
    for x in &mut v {
        *x /= n as f32
    }
    v
}
type Pair = (Features, Features);
impl Network {
    fn new(rng: &mut StdRng) -> Self {
        Self {
            weights: std::array::from_fn(|_| {
                std::array::from_fn(|_| rng.random_range(-0.25..0.25))
            }),
            bias: [0.; HIDDEN],
            out: std::array::from_fn(|_| rng.random_range(-0.25..0.25)),
        }
    }
    fn optimize(&mut self, pairs: &mut [Pair], epochs: usize, rng: &mut StdRng) {
        for epoch in 0..epochs {
            pairs.shuffle(rng);
            let rate = 0.015 / (1. + epoch as f32 * 0.2);
            for (x, y) in pairs.iter() {
                let a = self.hidden(x);
                let b = self.hidden(y);
                let scale = rate / (1. + (dot(&self.out, &a) - dot(&self.out, &b)).exp());
                for i in 0..HIDDEN {
                    let da = scale * self.out[i] * (1. - a[i] * a[i]);
                    let db = scale * self.out[i] * (1. - b[i] * b[i]);
                    for j in 0..WIDTH {
                        self.weights[i][j] +=
                            da * x[j] - db * y[j] - rate * 0.0005 * self.weights[i][j];
                    }
                    self.bias[i] += da - db;
                    self.out[i] += scale * (a[i] - b[i]) - rate * 0.0005 * self.out[i];
                }
            }
        }
    }
}

fn examples(
    q: &Question<'_>,
    path: &[Step],
    prefix: bool,
    pairs: &mut Vec<Pair>,
    rng: &mut StdRng,
) -> Result<()> {
    let positive = q
        .features(path)
        .context("missing demonstration predicate")?;
    let mut pool: Vec<_> = q
        .ranker
        .vocab
        .entries
        .keys()
        .filter(|p| !path.iter().any(|step| &step.predicate == *p))
        .map(|n| {
            let s = q.signal(n).unwrap();
            (n, s.centered + s.matching)
        })
        .collect();
    pool.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut negatives = BTreeSet::new();
    let mut candidates: Vec<_> = pool.iter().take(5).map(|t| t.0).collect();
    pool.shuffle(rng);
    candidates.extend(pool.iter().take(5).map(|t| t.0));
    for (i, n) in candidates.into_iter().enumerate() {
        let mut other = path.to_vec();
        let j = i % path.len();
        other[j].predicate = n.clone();
        negatives.insert(other);
    }
    let mut flip = path.to_vec();
    flip.last_mut().unwrap().inverse ^= true;
    negatives.insert(flip);
    if !prefix && path.len() > 1 {
        negatives.insert(path[1..].to_vec());
        negatives.insert(path[..path.len() - 1].to_vec());
        negatives.insert(path.iter().rev().cloned().collect());
    }
    for n in negatives {
        if n != path {
            let negative = q.features(&n).context("missing negative predicate")?;
            if positive != negative {
                pairs.push((positive, negative))
            }
        }
    }
    Ok(())
}
impl Policy {
    pub fn fit(
        training: &[Demonstration],
        query: &dyn Embedder,
        passage: &dyn Embedder,
        seed: u64,
        epochs: usize,
    ) -> Result<(Self, FitReport)> {
        ensure!(
            (1..=1000).contains(&epochs) && !training.is_empty(),
            "invalid training settings"
        );
        ensure!(
            query.dimensions() == passage.dimensions() && query.model() == passage.model(),
            "encoder mismatch"
        );
        let mut predicates = BTreeMap::new();
        for q in training {
            ensure!(
                !q.text.trim().is_empty() && (1..=4).contains(&q.path.len()),
                "invalid demonstration"
            );
            for s in &q.path {
                predicates.insert(s.predicate.clone(), None);
            }
        }
        ensure!(predicates.len() > 1, "need competing relations");
        let vocab = Vocabulary::build(passage, predicates)?;
        let mut vectors = vec![];
        for chunk in training.chunks(64) {
            let input: Vec<_> = chunk.iter().map(|t| t.text.as_str()).collect();
            let rows = query.embed(&input)?;
            ensure!(rows.len() == chunk.len(), "missing training rows");
            for v in rows {
                vectors.push(unit(v, query.dimensions())?)
            }
        }
        let mut rng = StdRng::seed_from_u64(seed);
        let policy = Policy {
            format: "s3graph-predicate-policy-1".into(),
            model: query.model().into(),
            questions: mean(vectors.iter().map(Vec::as_slice), query.dimensions()),
            passages: mean(
                vocab.entries.values().map(|r| r.vector.as_slice()),
                passage.dimensions(),
            ),
            rank: Network::new(&mut rng),
            navigate: Network::new(&mut rng),
        };
        let mut r = vocab.attach(policy)?;
        let (mut complete, mut moves) = (vec![], vec![]);
        for (row, v) in training.iter().zip(vectors) {
            let q = r.from_vector(&row.text, query.model(), v)?;
            examples(&q, &row.path, false, &mut complete, &mut rng)?;
            for i in 1..=row.path.len() {
                examples(&q, &row.path[..i], true, &mut moves, &mut rng)?
            }
        }
        ensure!(
            !complete.is_empty() && !moves.is_empty(),
            "no ranking pairs"
        );
        r.policy.rank.optimize(&mut complete, epochs, &mut rng);
        r.policy.navigate.optimize(&mut moves, epochs, &mut rng);
        Ok((
            r.policy,
            FitReport {
                examples: training.len(),
                multi_hop: training.iter().filter(|t| t.path.len() > 1).count(),
                rank_pairs: complete.len(),
                navigation_pairs: moves.len(),
                epochs,
                seed,
            },
        ))
    }
}
