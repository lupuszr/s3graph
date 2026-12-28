//! Keep sparopt's pattern order. For a connected inner join we can either
//! bind the right scan per row or hash an input batch and scan once.
//! Both paths use the same verified dataset and compare complete RDF terms.
use crate::spareval::{InternalQuad, QueryableDataset};
use crate::{
    format::ROWS,
    predicates::{Frequency, Match},
    query::{MAX_SEEN, QueryStream},
    reader::{JoinDecision, Reader},
    routing::Scope,
};
use anyhow::Result;
use genawaiter::rc::{Co, Gen};
use oxrdf::{Term, Variable};
use spargebra::{Query, algebra::GraphPattern as G};
use sparopt::{
    Optimizer,
    algebra::{GraphPattern as Op, GroundTermPattern as Ground, NamedNodePattern as Name},
};
use std::{collections::HashMap, io, mem::size_of};

#[cfg(test)]
#[path = "../benches/support/lubm_choices.rs"]
mod choices;

pub(crate) const JOIN_BYTES: usize = 32 << 20;
type Row = Vec<Term>;
type Rows<'a> = Box<dyn Iterator<Item = Result<Row>> + 'a>;
type Quad = InternalQuad<Term>;

enum Slot {
    Constant(Term),
    Key(usize),
    New,
}
impl Slot {
    fn compile(term: &Ground, vars: &mut Vec<Variable>) -> Self {
        match term {
            Ground::NamedNode(n) => Self::Constant(n.clone().into()),
            Ground::Literal(l) => Self::Constant(l.clone().into()),
            Ground::Variable(v) => match vars.iter().position(|x| x == v) {
                Some(i) => Self::Key(i),
                None => {
                    vars.push(v.clone());
                    Self::New
                }
            },
        }
    }
    fn bound<'a>(&'a self, row: &'a [Term]) -> Option<&'a Term> {
        match self {
            Self::Constant(t) => Some(t),
            Self::Key(i) => row.get(*i),
            Self::New => None,
        }
    }
    fn key(&self) -> bool {
        matches!(self, Self::Key(_))
    }
}

struct Step {
    subject: Slot,
    predicate: Term,
    object: Slot,
    graph: Option<Term>,
}

impl Step {
    // Accept only a left-deep sequence of connected, fixed-predicate scans.
    // No optional bindings or filters can cross the materialization boundary.
    fn compile(op: &Op, vars: &mut Vec<Variable>, steps: &mut Vec<Self>) -> Option<()> {
        let op = if let Op::Lateral { left, right } = op {
            Self::compile(left, vars, steps)?;
            right.as_ref()
        } else {
            op
        };
        let Op::QuadPattern {
            subject,
            predicate: Name::NamedNode(p),
            object,
            graph_name,
        } = op
        else {
            return None;
        };
        if subject == object && matches!(subject, Ground::Variable(_)) {
            return None;
        }
        let graph = match graph_name {
            None => None,
            Some(Name::NamedNode(g)) => Some(g.clone().into()),
            _ => return None,
        };
        let subject = Slot::compile(subject, vars);
        let object = Slot::compile(object, vars);
        if !steps.is_empty() && !subject.key() && !object.key() {
            return None;
        }
        steps.push(Self {
            subject,
            predicate: p.clone().into(),
            object,
            graph,
        });
        Some(())
    }

    fn scan<'a>(
        &self,
        rd: &'a Reader,
        row: &[Term],
    ) -> impl Iterator<Item = io::Result<Quad>> + use<'a> {
        rd.internal_quads_for_pattern(
            self.subject.bound(row),
            Some(&self.predicate),
            self.object.bound(row),
            Some(self.graph.as_ref()),
        )
    }

    fn extend(&self, row: &[Term], q: &Quad) -> Row {
        let mut next = Vec::with_capacity(row.len() + 2);
        next.extend_from_slice(row);
        if matches!(self.subject, Slot::New) {
            next.push(q.subject.clone());
        }
        if matches!(self.object, Slot::New) {
            next.push(q.object.clone());
        }
        next
    }

    fn choose(&self, rd: &Reader, step: usize, left_rows: usize, fits: bool) -> bool {
        let term = self.predicate.to_string();
        let stats = rd.catalog.stats(&term);
        let postings = rd.catalog.lookup(&term);
        let scope = match &self.graph {
            Some(Term::NamedNode(g)) => Scope::One(rd.graph_id(g.as_str())),
            _ if rd.policy.union => Scope::All,
            _ => Scope::One(None),
        };
        let left = left_rows as f64;
        let mut lateral = 0.;
        let mut hash = left * 0.25;
        let mut scan_rows = 0u64;
        let mut sections = 0;
        let mut upper_bound = 0u64;
        // Relative CPU work: a bound iterator includes ID lookup, directory
        // traversal and decoding. A scan amortizes that setup across rows.
        const OPEN: f64 = 16.;
        for (i, first) in rd.segments_for(scope, true) {
            for (j, section) in rd.catalog.sections(i).enumerate() {
                let ord = first + j;
                if matches!(
                    postings.as_ref().map(|p| p.section(ord)),
                    Some(Match::Absent)
                ) {
                    continue;
                }
                let frequency = stats.as_ref().and_then(|v| v.find(ord as u32));
                sections += 1;
                upper_bound =
                    upper_bound.saturating_add(frequency.map_or(section.triples, |f| f.1));
                let (scan, point, bytes) =
                    if let Some(Frequency(_, n, subjects, objects, bytes)) = frequency {
                        let bound = |s, o| match (s, o) {
                            (true, true) => 1,
                            (true, false) => n.div_ceil(subjects),
                            (false, true) => n.div_ceil(objects),
                            (false, false) => n,
                        };
                        let scan = bound(
                            matches!(self.subject, Slot::Constant(_)),
                            matches!(self.object, Slot::Constant(_)),
                        );
                        let point = bound(
                            !matches!(self.subject, Slot::New),
                            !matches!(self.object, Slot::New),
                        );
                        (scan, point, bytes as f64 * scan as f64 / n as f64)
                    } else {
                        // Partial statistics are never a proof of absence.
                        (section.triples, 1, section.triples as f64 * 12.)
                    };
                scan_rows = scan_rows.saturating_add(scan);
                lateral += left * (OPEN + point as f64);
                hash += OPEN + scan as f64;
                if rd.source.remote() && !rd.has_small(i, section) {
                    // Approximate independent range requests vs merged POS
                    // ranges. No data reads are issued for planning.
                    let pages = scan.div_ceil(ROWS as u64).max(1) as f64;
                    let probes = left.min(pages);
                    let ranges = if rd.policy.single {
                        pages
                    } else {
                        (bytes / rd.policy.max_range_bytes.max(1) as f64)
                            .ceil()
                            .max(1.)
                    };
                    lateral += probes * (1000. + bytes / pages / 100.);
                    hash += ranges * 1000. + bytes / 100.;
                }
            }
        }
        // An unbound right scan across multiple sections must also fit
        // the reader's duplicate suppression budget. Averages cannot prove it.
        let fits = fits
            && (rd.memory.options.workspace_bytes > 0
                || rd.memory.options.compact_seen
                || sections <= 1
                || upper_bound <= MAX_SEEN as u64);
        let use_hash = fits && (sections == 0 && left_rows > 1 || hash < lateral);
        #[cfg(test)]
        let use_hash = choices::select(step, use_hash);
        if !rd.diagnostics {
            return use_hash;
        }
        let mut metrics = rd.stats.borrow_mut();
        if metrics.joins.len() < 128 {
            metrics.joins.push(JoinDecision {
                step,
                strategy: if use_hash { "hash" } else { "lateral" },
                left_rows,
                scan_rows,
                lateral_cost: lateral,
                hash_cost: hash,
            });
        } else {
            metrics.joins_truncated = true;
        }
        use_hash
    }

    async fn batch(
        &self,
        rd: &Reader,
        rows: &[Row],
        hash: bool,
        out: &Co<Result<Row>>,
    ) -> Result<()> {
        if !hash {
            let partition = match (&self.subject, &self.object) {
                (Slot::Key(i), Slot::New) => Some((0, *i)),
                (Slot::New, Slot::Key(i)) => Some((1, *i)),
                _ => None,
            }
            .filter(|_| {
                self.graph.is_none()
                    && rd.external_probes()
                    && rd.batch_eligible(&self.predicate.to_string())
            });
            for chunk in rows.chunks(crate::reader::BATCH) {
                if let Some((role, key)) = partition {
                    rd.warm_partitions(role, &chunk.iter().map(|r| &r[key]).collect::<Vec<_>>())?;
                }
                for row in chunk {
                    for q in self.scan(rd, row) {
                        out.yield_(Ok(self.extend(row, &q?))).await;
                    }
                }
            }
            return Ok(());
        }
        // The keys borrow from this batch. Each duplicate has its own link,
        // even when projection will make the output rows indistinguishable.
        let mut heads = HashMap::with_capacity(rows.len());
        let mut previous = Vec::with_capacity(rows.len());
        for (i, row) in rows.iter().enumerate() {
            let key = [&self.subject, &self.object].map(|s| {
                if let Slot::Key(k) = s {
                    Some(&row[*k])
                } else {
                    None
                }
            });
            previous.push(heads.insert(key, i));
        }
        for q in self.scan(rd, &[]) {
            let q = q?;
            let key = [
                self.subject.key().then_some(&q.subject),
                self.object.key().then_some(&q.object),
            ];
            let mut found = heads.get(&key).copied();
            while let Some(i) = found {
                out.yield_(Ok(self.extend(&rows[i], &q))).await;
                found = previous[i];
            }
        }
        Ok(())
    }

    async fn join(
        &self,
        rd: &Reader,
        input: Rows<'_>,
        step: usize,
        limit: usize,
        out: &Co<Result<Row>>,
    ) -> Result<()> {
        let mut charge = rd.memory.working();
        let mut batch = Vec::new();
        let mut used = 0;
        for row in input {
            rd.check_cancelled()?;
            let row = row?;
            let bytes = row_bytes(&row);
            if !batch.is_empty() && (used + bytes > limit || !charge.resize(used + bytes)) {
                let hash = self.choose(rd, step, batch.len(), used <= limit);
                self.batch(rd, &batch, hash, out).await?;
                batch = Vec::new();
                used = 0;
                charge.resize(0);
            }
            if !charge.resize(used + bytes) {
                self.batch(rd, std::slice::from_ref(&row), false, out)
                    .await?;
                continue;
            }
            used += bytes;
            batch.push(row);
        }
        if !batch.is_empty() {
            let hash = self.choose(rd, step, batch.len(), used <= limit);
            self.batch(rd, &batch, hash, out).await?;
        }
        Ok(())
    }
}

// Logical charges cover the row, hash buckets, links and term payloads.
// A single oversized binding passes through via a bound scan.
fn row_bytes(row: &Row) -> usize {
    192 + row.capacity() * size_of::<Term>()
        + row
            .iter()
            .map(|t| match t {
                Term::NamedNode(n) => n.as_str().len(),
                Term::BlankNode(n) => n.as_str().len(),
                Term::Literal(l) => {
                    l.value().len() + l.language().map_or(0, str::len) + l.datatype().as_str().len()
                }
            })
            .sum::<usize>()
}

pub(crate) fn execute<'a, T: 'a>(
    rd: &'a Reader,
    query: &Query,
    reordered: Option<&Op>,
    project: fn(&Term) -> T,
) -> Option<QueryStream<'a, T>> {
    let Query::Select {
        pattern: G::Project { inner, variables },
        ..
    } = query
    else {
        return None;
    };
    let bgp = match inner.as_ref() {
        G::Graph {
            name: Name::NamedNode(_),
            inner,
        } => inner.as_ref(),
        g => g,
    };
    let G::Bgp { patterns } = bgp else {
        return None;
    };
    if !(2..=32).contains(&patterns.len()) || !rd.catalog.has_stats() {
        return None;
    }
    let stock;
    let plan = if let Some(Op::Project { inner, .. }) = reordered {
        inner.as_ref()
    } else {
        stock = Optimizer::optimize_graph_pattern(Op::from(inner.as_ref()));
        &stock
    };
    let mut slots = Vec::new();
    let mut steps = Vec::new();
    if Step::compile(plan, &mut slots, &mut steps).is_none() || steps.len() < 2 {
        return None;
    }
    let columns: Vec<_> = variables
        .iter()
        .map(|v| slots.iter().position(|x| x == v))
        .collect();
    let budget = JOIN_BYTES / (steps.len() - 1);
    let mut steps = steps.into_iter();
    let first = steps.next().unwrap();
    let mut rows: Rows<'_> = Box::new(first.scan(rd, &[]).map(move |q| Ok(first.extend(&[], &q?))));
    for (i, step) in steps.enumerate() {
        let input = rows;
        rows = Box::new(
            Gen::new(move |out| async move {
                if let Err(e) = step.join(rd, input, i + 1, budget, &out).await {
                    out.yield_(Err(e)).await;
                }
            })
            .into_iter(),
        );
    }
    let vars = variables.iter().map(|v| v.as_str().to_owned()).collect();
    Some(QueryStream::select(
        vars,
        rows.map(move |row| {
            let row = row?;
            Ok(columns
                .iter()
                .map(|col| col.map(|i| project(&row[i])))
                .collect())
        }),
        rd.policy.max_select_rows,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{prepare, store::Local, writer};
    use oxrdf::{Literal, NamedNode};
    use std::fs;

    #[test]
    fn oversized_binding_is_probed_between_two_hash_batches() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("one.nt");
        let data = dir.path().join("prepared");
        let snapshot = dir.path().join("snapshot");
        fs::write(&file, "<urn:s> <urn:p> <urn:o> .")?;
        prepare::prepare(&file, &data, "test")?;
        writer::from_prepared([(data.as_path(), "")], &snapshot, Default::default())?;
        let pin = serde_json::from_slice(&fs::read(snapshot.join("pin.json"))?)?;
        let reader = Reader::open(Box::new(Local(snapshot)), &pin, Default::default())?;
        let step = Step {
            subject: Slot::Key(0),
            predicate: NamedNode::new("urn:p")?.into(),
            object: Slot::New,
            graph: None,
        };
        let small: Row = vec![
            NamedNode::new("urn:s")?.into(),
            Literal::new_simple_literal("a").into(),
        ];
        let large = vec![
            small[0].clone(),
            Literal::new_simple_literal("b".repeat(4096)).into(),
        ];
        let limit = row_bytes(&small) * 2;
        let input = vec![small.clone(), small.clone(), large, small.clone(), small];
        let input: Rows<'_> = Box::new(input.into_iter().map(Ok));
        let result = Gen::new(|out| async move {
            step.join(&reader, input, 1, limit, &out).await.unwrap();
            let joins = reader.metrics().joins;
            assert_eq!(
                joins
                    .iter()
                    .map(|d| (d.strategy, d.left_rows))
                    .collect::<Vec<_>>(),
                [("hash", 2), ("lateral", 1), ("hash", 2)]
            );
        })
        .into_iter()
        .collect::<Result<Vec<_>>>()?;
        assert_eq!(result.len(), 5);
        assert!(result.iter().all(|r| r[2].to_string() == "<urn:o>"));
        Ok(())
    }
}
