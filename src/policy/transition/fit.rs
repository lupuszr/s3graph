//! Pairwise logistic training for the two menu scorers and binary training
//! for individual facts. Only compact features survive sample collection.
use super::*;
use rand::{Rng, SeedableRng, rngs::StdRng, seq::SliceRandom};

enum Target {
    Prefer(Features, Features),
    Vote(Features, bool),
}
#[derive(Default)]
struct Split {
    train: Vec<Target>,
    validation: Vec<Target>,
}
impl Split {
    fn add(&mut self, validation: bool, row: Target) {
        if validation {
            self.validation.push(row)
        } else {
            self.train.push(row)
        }
    }
    fn accuracy(&self, net: &Head) -> usize {
        self.validation
            .iter()
            .filter(|t| match t {
                Target::Prefer(a, b) => net.score(a) > net.score(b),
                Target::Vote(a, yes) => (net.score(a) > 0.) == *yes,
            })
            .count()
    }
    fn fit(mut self, rng: &mut StdRng, epochs: usize) -> Result<(Head, Report)> {
        ensure!(!self.train.is_empty(), "empty transition training head");
        let mut h = Head {
            weights: std::array::from_fn(|_| {
                std::array::from_fn(|_| rng.random_range(-0.28..0.28))
            }),
            bias: [0.; HIDDEN],
            out: std::array::from_fn(|_| rng.random_range(-0.28..0.28)),
            offset: 0.,
        };
        let before = self.accuracy(&h);
        for epoch in 0..epochs {
            self.train.shuffle(rng);
            let rate = 0.025 / (1. + 0.24 * epoch as f32);
            for example in &self.train {
                let (x, y, label) = match example {
                    Target::Prefer(a, b) => (a, Some(b), 1.),
                    Target::Vote(a, v) => (a, None, u8::from(*v) as f32),
                };
                let a = h.hidden(x);
                let b = y.map_or([0.; HIDDEN], |z| h.hidden(z));
                let diff =
                    dot(&a, &h.out) - dot(&b, &h.out) + if y.is_none() { h.offset } else { 0. };
                let scale = rate * (label - 1. / (1. + (-diff).exp()));
                if y.is_none() {
                    h.offset += scale;
                }
                for k in 0..HIDDEN {
                    let da = scale * h.out[k] * (1. - a[k] * a[k]);
                    let db = if y.is_some() {
                        scale * h.out[k] * (1. - b[k] * b[k])
                    } else {
                        0.
                    };
                    for (j, w) in h.weights[k].iter_mut().enumerate() {
                        *w += da * x[j] - db * y.map_or(0., |v| v[j]) - rate * 0.001 * *w;
                    }
                    h.bias[k] += da - db;
                    h.out[k] += scale * (a[k] - b[k]) - rate * 0.001 * h.out[k];
                }
            }
        }
        ensure!(h.valid(), "unstable fit");
        let report = Report {
            train: self.train.len(),
            validation: self.validation.len(),
            correct_before: before,
            correct_after: self.accuracy(&h),
        };
        Ok((h, report))
    }
}

#[derive(Serialize, Debug)]
pub struct Report {
    pub train: usize,
    pub validation: usize,
    pub correct_before: usize,
    pub correct_after: usize,
}

/// Supervision is supplied by an offline caller. Positions are local to a
/// specific menu. None denotes handing control back to the search planner.
pub struct Training<'a> {
    index: &'a Index<'a>,
    route: Split,
    action: Split,
    fact: Split,
}
impl<'a> Training<'a> {
    pub fn new(index: &'a Index<'a>) -> Self {
        Self {
            index,
            route: Split::default(),
            action: Split::default(),
            fact: Split::default(),
        }
    }
    pub fn menu(
        &mut self,
        q: &Question<'_>,
        req: &Request,
        values: &[(Option<usize>, f64)],
        validation: bool,
    ) -> Result<()> {
        let rows = self.index.state(q)?.choices(req)?;
        let split = if route(req) {
            &mut self.route
        } else {
            &mut self.action
        };
        let n = req.paths.len();
        for (i, (position, score)) in values.iter().enumerate() {
            ensure!(
                position.is_none_or(|k| k < n)
                    && score.is_finite()
                    && !values[..i].iter().any(|p| p.0 == *position),
                "invalid action reward"
            );
        }
        for &(i, a) in values {
            for &(j, b) in values {
                if a > b {
                    split.add(
                        validation,
                        Target::Prefer(rows[i.unwrap_or(n)], rows[j.unwrap_or(n)]),
                    );
                }
            }
        }
        Ok(())
    }
    pub fn vote(
        &mut self,
        q: &Question<'_>,
        r: &FactRequest,
        i: usize,
        yes: bool,
        validation: bool,
    ) -> Result<()> {
        self.fact.add(
            validation,
            Target::Vote(self.index.state(q)?.fact(r, i)?, yes),
        );
        Ok(())
    }
    pub fn fit(self, seed: u64, epochs: usize) -> Result<(Model, [Report; 3])> {
        ensure!(epochs > 0, "expected a positive epoch count");
        let mut rng = StdRng::seed_from_u64(seed);
        let (route, r) = self.route.fit(&mut rng, epochs)?;
        let (action, a) = self.action.fit(&mut rng, epochs)?;
        // Additional action examples must not perturb fact initialization or shuffling.
        let (fact, f) = self
            .fact
            .fit(&mut StdRng::seed_from_u64(seed.wrapping_add(1)), epochs)?;
        let vocab = &self.index.ranker.vocab;
        Ok((
            Model {
                format: VERSION.into(),
                encoder: vocab.model.clone(),
                dimensions: vocab.dimensions,
                route,
                action,
                fact,
            },
            [r, a, f],
        ))
    }
}
