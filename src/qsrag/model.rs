//! CPU inference for the bidirectional QR-GAT in Xu et al. (ACL Findings 2026).
//! Matrices are row-major. Heads occupy contiguous ranges of output rows.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::io::{BufReader, Read};

/// One question and its candidate graph. Each triple contains the row
/// indices [subject in nodes, predicate in relations, object in nodes].
pub struct Features<'a> {
    pub encoder: &'a str,
    pub question: &'a [f32],
    pub nodes: &'a [&'a [f32]],
    pub topics: &'a [bool],
    pub relations: &'a [&'a [f32]],
    pub triples: &'a [[usize; 3]],
}

/// Validated parameters. A single instance can serve concurrent readers.
pub struct Model(Weights);

/// One edge in one attention head. The raw logit combines the projected
/// query/relation alignment with the learned neighborhood term.
#[derive(Debug, Serialize)]
pub struct Attention {
    pub alignment: f32,
    pub logit: f32,
    pub weight: f32,
}

/// Split of the final linear score with this triple's ReLU gates held fixed.
/// The four signed terms sum to the logit up to floating-point rounding.
#[derive(Debug, Default, Serialize)]
pub struct Contributions {
    pub question: f64,
    pub subject: f64,
    pub predicate: f64,
    pub object: f64,
    pub active_units: usize,
}

/// One record per candidate. Both directions are indexed by [layer][head].
#[derive(Debug, Default, Serialize)]
pub struct Trace {
    pub forward: Vec<Vec<Attention>>,
    pub reverse: Vec<Vec<Attention>>,
    pub mlp: Contributions,
    pub predicate_cosine: f64,
}

impl Trace {
    fn layers(&mut self, reverse: bool) -> &mut Vec<Vec<Attention>> {
        if reverse {
            &mut self.reverse
        } else {
            &mut self.forward
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Weights {
    format: String,
    encoder: String,
    dim: usize,
    heads: usize,
    width: usize,
    forward: Vec<Layer>,
    reverse: Vec<Layer>,
    first: Vec<f32>,
    second: Vec<f32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layer {
    source: Vec<f32>,
    target: Vec<f32>,
    edge: Vec<f32>,
    query: Vec<f32>,
    relation: Vec<f32>,
    attention: Vec<f32>,
    scale: Vec<f32>,
    bias: Vec<f32>,
}

fn check(row: &[f32], expected: usize) -> Result<()> {
    ensure!(
        row.len() == expected && row.iter().all(|x| x.is_finite()),
        "invalid QR-GAT tensor"
    );
    Ok(())
}

impl Model {
    pub fn load(reader: impl Read) -> Result<Self> {
        let w: Weights = serde_json::from_reader(BufReader::new(reader))?;
        ensure!(
            w.format == "s3graph-qr-gat-1" && !w.encoder.trim().is_empty(),
            "invalid QR-GAT checkpoint"
        );
        let size = w.heads.checked_mul(w.width).unwrap_or(0);
        ensure!(
            (1..=65535).contains(&w.dim)
                && (1..=65535).contains(&size)
                && !w.forward.is_empty()
                && w.forward.len() == w.reverse.len()
                && !w.second.is_empty(),
            "invalid QR-GAT dimensions"
        );
        for stack in [&w.forward, &w.reverse] {
            let mut input = 2 * w.dim + 2;
            for layer in stack {
                for matrix in [&layer.source, &layer.target] {
                    check(
                        matrix,
                        size.checked_mul(input)
                            .ok_or_else(|| anyhow::anyhow!("matrix overflow"))?,
                    )?;
                }
                for matrix in [&layer.edge, &layer.query, &layer.relation] {
                    check(matrix, size * w.dim)?;
                }
                for vector in [&layer.attention, &layer.scale, &layer.bias] {
                    check(vector, size)?;
                }
                input = size;
            }
        }
        check(&w.second, w.second.len())?;
        check(
            &w.first,
            w.second
                .len()
                .checked_mul(2 * w.dim + 4 * size)
                .ok_or_else(|| anyhow::anyhow!("MLP overflow"))?,
        )?;
        Ok(Self(w))
    }

    pub fn encoder(&self) -> &str {
        &self.0.encoder
    }
    pub fn dimensions(&self) -> usize {
        self.0.dim
    }

    /// One raw score per input triple, in the original order.
    pub fn logits(&self, f: &Features<'_>) -> Result<Vec<f32>> {
        Ok(self.infer::<false>(f)?.0)
    }

    /// Trace every candidate in input order, including edges outside the final selection.
    pub fn explain_logits(&self, f: &Features<'_>) -> Result<(Vec<f32>, Vec<Trace>)> {
        self.infer::<true>(f)
    }

    fn infer<const TRACE: bool>(&self, f: &Features<'_>) -> Result<(Vec<f32>, Vec<Trace>)> {
        let w = &self.0;
        ensure!(f.encoder == w.encoder, "QR-GAT encoder mismatch");
        ensure!(f.nodes.len() == f.topics.len(), "missing topic flags");
        for v in [f.question]
            .into_iter()
            .chain(f.nodes.iter().copied())
            .chain(f.relations.iter().copied())
        {
            check(v, w.dim)?;
            ensure!(v.iter().any(|&x| x != 0.), "zero embedding");
        }
        for &[h, r, t] in f.triples {
            ensure!(
                h < f.nodes.len() && t < f.nodes.len() && r < f.relations.len(),
                "invalid QR-GAT triple index"
            );
        }
        if f.triples.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        ensure!(f.topics.contains(&true), "no topic in candidate graph");
        let initial: Vec<_> = f
            .nodes
            .iter()
            .zip(f.topics)
            .map(|(&e, &topic)| {
                let marker = if topic { [0., 1.] } else { [1., 0.] };
                [e, f.question, &marker].concat()
            })
            .collect();
        let mut traces = Vec::new();
        if TRACE {
            let cosine: Vec<_> = f.relations.iter().map(|r| cosine(f.question, r)).collect();
            traces.extend(f.triples.iter().map(|&[_, r, _]| Trace {
                predicate_cosine: cosine[r],
                ..Trace::default()
            }));
        }
        let mut direction = |layers: &[Layer], reverse| {
            let mut state = Vec::new();
            for layer in layers {
                let input = if state.is_empty() { &initial } else { &state };
                state = layer.run::<TRACE>(input, f, w.width, reverse, &mut traces);
            }
            state
        };
        let forward = direction(&w.forward, false);
        let reverse = direction(&w.reverse, true);

        // Factor the first linear layer by role. A popular entity or predicate
        // should be projected once per role, not once per adjacent statement.
        let n = w.heads * w.width;
        let columns = 2 * w.dim + 4 * n;
        let project = |offset: usize, row: &[f32]| -> Vec<f32> {
            w.first
                .chunks_exact(columns)
                .map(|m| dot(&m[offset..offset + row.len()], row))
                .collect()
        };
        let q = project(0, f.question);
        let rel: Vec<_> = f
            .relations
            .iter()
            .map(|v| project(w.dim + 2 * n, v))
            .collect();
        let nodes = |offset| {
            forward
                .iter()
                .zip(&reverse)
                .map(|(a, b)| {
                    let mut v = project(offset, a);
                    for (dst, x) in v.iter_mut().zip(project(offset + n, b)) {
                        *dst += x;
                    }
                    v
                })
                .collect::<Vec<_>>()
        };
        let heads = nodes(w.dim);
        let tails = nodes(2 * w.dim + 2 * n);
        let mut logits = Vec::with_capacity(f.triples.len());
        for (edge, &[h, r, t]) in f.triples.iter().enumerate() {
            let mut score = 0.;
            for (i, weight) in w.second.iter().enumerate() {
                let x = q[i] + heads[h][i] + rel[r][i] + tails[t][i];
                ensure!(x.is_finite(), "non-finite QR-GAT activation");
                score += weight * x.max(0.);
                if TRACE && x > 0. {
                    let mlp = &mut traces[edge].mlp;
                    let scale = f64::from(*weight);
                    mlp.active_units += 1;
                    mlp.question += scale * f64::from(q[i]);
                    mlp.subject += scale * f64::from(heads[h][i]);
                    mlp.predicate += scale * f64::from(rel[r][i]);
                    mlp.object += scale * f64::from(tails[t][i]);
                }
            }
            ensure!(score.is_finite(), "non-finite QR-GAT score");
            logits.push(score);
        }
        Ok((logits, traces))
    }
}

pub(super) fn cosine(x: &[f32], y: &[f32]) -> f64 {
    let (mut xy, mut xx, mut yy) = (0., 0., 0.);
    for (&a, &b) in x.iter().zip(y) {
        let (a, b) = (f64::from(a), f64::from(b));
        xy += a * b;
        xx += a * a;
        yy += b * b;
    }
    xy / (xx * yy).sqrt()
}

fn dot(x: &[f32], y: &[f32]) -> f32 {
    debug_assert_eq!(x.len(), y.len());
    let mut acc = [0.; 8];
    let (a, tail) = x.as_chunks::<8>();
    let (b, rest) = y.as_chunks::<8>();
    for (left, right) in a.iter().zip(b) {
        for k in 0..8 {
            acc[k] += left[k] * right[k];
        }
    }
    acc.iter().sum::<f32>() + tail.iter().zip(rest).map(|(a, b)| a * b).sum::<f32>()
}
fn linear(matrix: &[f32], input: &[f32]) -> Vec<f32> {
    matrix
        .chunks_exact(input.len())
        .map(|row| dot(row, input))
        .collect()
}

impl Layer {
    fn run<const TRACE: bool>(
        &self,
        x: &[Vec<f32>],
        f: &Features<'_>,
        width: usize,
        reverse: bool,
        traces: &mut [Trace],
    ) -> Vec<Vec<f32>> {
        let n = self.attention.len();
        let source: Vec<_> = x.iter().map(|row| linear(&self.source, row)).collect();
        let target: Vec<_> = x.iter().map(|row| linear(&self.target, row)).collect();
        let edge: Vec<_> = f.relations.iter().map(|v| linear(&self.edge, v)).collect();
        let q = linear(&self.query, f.question);
        let alignment: Vec<Vec<f32>> = f
            .relations
            .iter()
            .map(|v| {
                let r = linear(&self.relation, v);
                r.chunks_exact(width)
                    .zip(q.chunks_exact(width))
                    .map(|(r, q)| dot(q, r))
                    .collect()
            })
            .collect();
        let mut result = vec![vec![0.; n]; x.len()];
        // Keep the normal path streaming. Only explanations retain per-edge logits.
        let mut stats = vec![vec![(f32::NEG_INFINITY, 0.); n / width]; x.len()];
        for (index, &[h, r, t]) in f.triples.iter().enumerate() {
            let (i, j) = if reverse { (t, h) } else { (h, t) };
            if TRACE {
                traces[index]
                    .layers(reverse)
                    .push(Vec::with_capacity(n / width));
            }
            for (head, (peak, sum)) in stats[i].iter_mut().enumerate() {
                let start = head * width;
                let mut logit = alignment[r][head];
                for k in start..start + width {
                    let a = source[i][k] + target[j][k] + edge[r][k];
                    logit += self.attention[k] * if a >= 0. { a } else { 0.2 * a };
                }
                if TRACE {
                    traces[index]
                        .layers(reverse)
                        .last_mut()
                        .unwrap()
                        .push(Attention {
                            alignment: alignment[r][head],
                            logit,
                            weight: 0.,
                        });
                }
                let next = peak.max(logit);
                let old = (*peak - next).exp();
                let add = (logit - next).exp();
                *peak = next;
                *sum = *sum * old + add;
                for k in start..start + width {
                    result[i][k] = result[i][k] * old + target[j][k] * add;
                }
            }
        }
        if TRACE {
            // The final denominator depends on all neighbors, including later rows.
            for (trace, &[h, _, t]) in traces.iter_mut().zip(f.triples) {
                let row = &stats[if reverse { t } else { h }];
                for (head, &(peak, sum)) in trace
                    .layers(reverse)
                    .last_mut()
                    .unwrap()
                    .iter_mut()
                    .zip(row)
                {
                    head.weight = (head.logit - peak).exp() / sum;
                }
            }
        }
        for (row, heads) in result.iter_mut().zip(stats) {
            for (chunk, (_, sum)) in row.chunks_exact_mut(width).zip(heads) {
                if sum != 0. {
                    for x in chunk {
                        *x /= sum;
                    }
                }
            }
            let mean = row.iter().sum::<f32>() / n as f32;
            let variance = row.iter().map(|x| (x - mean).powi(2)).sum::<f32>() / n as f32;
            let std = (variance + 1e-5).sqrt();
            for (i, x) in row.iter_mut().enumerate() {
                *x = (*x - mean) / std * self.scale[i] + self.bias[i];
            }
        }
        result
    }
}
