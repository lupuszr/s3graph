//! Observe the actual default-graph dataset calls separately from all timings.
use anyhow::{Result, bail, ensure};
use oxrdf::Term;
use s3graph::spareval::{InternalQuad, QueryEvaluator, QueryResults, QueryableDataset};
use s3graph::{
    reader::Reader,
    store::{Local, Store},
};
use serde_json::json;
use spargebra::SparqlParser;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    env, fs, io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

// Count every local range while using either local or S3 planner costs.
// No network. A fresh reader per query avoids priming pages during validation.
struct Counted(Local, Arc<AtomicU64>, bool);
impl Store for Counted {
    fn remote(&self) -> bool {
        self.2
    }
    fn get(&self, name: &str, offset: u64, len: usize, total: u64) -> Result<bytes::Bytes> {
        let data = self.0.get(name, offset, len, total)?;
        self.1.fetch_add(1, Ordering::Relaxed);
        Ok(data)
    }
}
#[derive(Default)]
struct Group {
    pattern: String,
    probes: usize,
    keys: HashSet<[Option<Term>; 3]>,
    hits: usize,
    outputs: usize,
    ns: u128,
    ranges: u64,
}
struct Trace {
    reader: Reader,
    ranges: Arc<AtomicU64>,
    groups: RefCell<Vec<Group>>,
}
fn short(term: Option<&Term>) -> &str {
    if let Some(Term::NamedNode(iri)) = term {
        iri.as_str().rsplit(['#', '/']).next().unwrap()
    } else {
        "?"
    }
}
impl<'a> QueryableDataset<'a> for &'a Trace {
    type InternalTerm = Term;
    type Error = io::Error;
    fn internalize_term(&self, t: Term) -> io::Result<Term> {
        Ok(t)
    }
    fn externalize_term(&self, t: Term) -> io::Result<Term> {
        Ok(t)
    }
    fn internal_quads_for_pattern(
        &self,
        s: Option<&Term>,
        p: Option<&Term>,
        o: Option<&Term>,
        g: Option<Option<&Term>>,
    ) -> impl Iterator<Item = io::Result<InternalQuad<Term>>> + use<'a> {
        assert_eq!(g, Some(None));
        let trace: &'a Trace = self;
        let pred = short(p);
        let pattern = format!(
            "{} {pred} {}",
            if s.is_some() { "bound" } else { "?" },
            if pred == "type" {
                short(o)
            } else if o.is_some() {
                "bound"
            } else {
                "?"
            }
        );
        let mut groups = trace.groups.borrow_mut();
        let index = groups
            .iter()
            .position(|a| a.pattern == pattern)
            .unwrap_or_else(|| {
                groups.push(Group {
                    pattern,
                    ..Default::default()
                });
                groups.len() - 1
            });
        groups[index].probes += 1;
        groups[index]
            .keys
            .insert([s.cloned(), p.cloned(), o.cloned()]);
        drop(groups);
        let start = Instant::now();
        let initial = trace.ranges.load(Ordering::Relaxed);
        let mut it = (&trace.reader).internal_quads_for_pattern(s, p, o, g);
        let mut opening = trace.ranges.load(Ordering::Relaxed) - initial;
        let mut ns = start.elapsed().as_nanos();
        let mut first = true;
        std::iter::from_fn(move || {
            let start = Instant::now();
            let before = trace.ranges.load(Ordering::Relaxed);
            let next = it.next();
            ns += start.elapsed().as_nanos();
            let group = &mut trace.groups.borrow_mut()[index];
            group.ranges += opening + trace.ranges.load(Ordering::Relaxed) - before;
            opening = 0;
            group.ns += ns;
            ns = 0;
            if matches!(next, Some(Ok(_))) {
                group.outputs += 1;
                if first {
                    group.hits += 1;
                    first = false
                }
            }
            next
        })
    }
}
fn main() -> Result<()> {
    let pin = serde_json::from_slice(&fs::read("snapshot/pin.json")?)?;
    let mut args = env::args().skip(1).peekable();
    let hypergraph = args.next_if(|x| x == "--hypergraph").is_some();
    let remote = args.next_if(|x| x == "--s3-cost").is_some();
    for path in args {
        let make_reader = |counter| -> Result<Reader> {
            let mut reader = Reader::open(
                Box::new(Counted(Local("snapshot".into()), counter, remote)),
                &pin,
                Default::default(),
            )?;
            reader.policy.adaptive_joins = false;
            reader.set_planner(if hypergraph {
                s3graph::planner::Planner::Hypergraph
            } else {
                s3graph::planner::Planner::Stock
            })?;
            reader.replay();
            Ok(reader)
        };
        let query = fs::read_to_string(&path)?;
        let (expected, executed) = {
            let control = make_reader(Arc::default())?;
            (control.query(&query)?, control.metrics().planning)
        };
        let ranges = Arc::default();
        let trace = Trace {
            reader: make_reader(Arc::clone(&ranges))?,
            groups: RefCell::default(),
            ranges,
        };
        let parsed = SparqlParser::new().parse_query(&query)?;
        let eval = QueryEvaluator::new().compute_statistics();
        #[cfg(feature = "default")]
        let physical = if hypergraph {
            let plan = trace.reader.explain_bgp(&parsed)?;
            ensure!(trace.reader.metrics().calls == 0 && trace.reader.metrics().reads == 0);
            ensure!(
                plan.is_some()
                    && executed.planner_used == "hypergraph"
                    && executed.plan_id == trace.reader.metrics().planning.plan_id,
                "not the same custom plan"
            );
            plan
        } else {
            None
        };
        #[cfg(not(feature = "default"))]
        let physical = None;
        let (result, explanation) = eval
            .prepare(&parsed)
            .explain_with_planner(&trace, |_| physical);
        let QueryResults::Solutions(rows) = result? else {
            bail!("SELECT required")
        };
        let mut actual = HashMap::new();
        for row in rows {
            let values = row?
                .values()
                .iter()
                .map(|v| v.as_ref().map(ToString::to_string))
                .collect::<Vec<_>>();
            *actual.entry(values).or_insert(0usize) += 1;
        }
        let s3graph::query::Answer::Select { rows, .. } = expected else {
            bail!("SELECT required")
        };
        let count = rows.len();
        for row in rows {
            let n = actual.get_mut(&row).expect("unexpected result");
            ensure!(*n > 0);
            *n -= 1;
        }
        ensure!(actual.values().all(|n| *n == 0));
        let all = trace.groups.borrow();
        let metrics = trace.reader.metrics();
        ensure!(all.iter().map(|g| g.probes).sum::<usize>() == metrics.calls as usize);
        ensure!(all.iter().map(|g| g.ranges).sum::<u64>() == metrics.reads);
        let groups = all
            .iter()
            .map(|g| {
                json!({
                    "pattern": g.pattern, "calls": g.probes, "distinct": g.keys.len(),
                    "repeat": g.probes - g.keys.len(), "empty": g.probes - g.hits,
                    "ranges":g.ranges,"yielded": g.outputs, "iterator_ms": g.ns as f64 / 1e6
                })
            })
            .collect::<Vec<_>>();
        let mut plan = Vec::new();
        explanation.write_in_json(&mut plan)?;
        let explain: serde_json::Value = serde_json::from_slice(&plan)?;
        println!(
            "{}",
            json!({"query":path,"simulated_remote":remote,"rows":count,"groups":groups,"executed":executed,"io":metrics,"explain":explain})
        );
    }
    Ok(())
}
