//! Observe the actual default-graph dataset calls separately from all timings.
use anyhow::{Result, bail, ensure};
use oxrdf::Term;
use s3graph::{reader::Reader, store::Local};
use serde_json::json;
use spareval::{InternalQuad, QueryEvaluator, QueryResults, QueryableDataset};
use spargebra::SparqlParser;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    env, fs, io,
    time::Instant,
};

#[derive(Default)]
struct Group {
    pattern: String,
    probes: usize,
    keys: HashSet<[Option<Term>; 3]>,
    hits: usize,
    outputs: usize,
    ns: u128,
}
struct Trace {
    reader: Reader,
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
        let mut it = (&trace.reader).internal_quads_for_pattern(s, p, o, g);
        let mut ns = start.elapsed().as_nanos();
        let mut first = true;
        std::iter::from_fn(move || {
            let start = Instant::now();
            let next = it.next();
            ns += start.elapsed().as_nanos();
            let group = &mut trace.groups.borrow_mut()[index];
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
    let mut trace = Trace {
        reader: Reader::open(Box::new(Local("snapshot".into())), &pin, Default::default())?,
        groups: RefCell::default(),
    };
    trace.reader.policy.adaptive_joins = false;
    for path in env::args().skip(1) {
        let query = fs::read_to_string(&path)?;
        let expected = trace.reader.query(&query)?;
        trace.reader.replay();
        trace.groups.get_mut().clear();
        let parsed = SparqlParser::new().parse_query(&query)?;
        let (result, explanation) = QueryEvaluator::new().prepare(&parsed).explain(&trace);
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
        let groups = all
            .iter()
            .map(|g| {
                json!({
                    "pattern": g.pattern, "calls": g.probes, "distinct": g.keys.len(),
                    "repeat": g.probes - g.keys.len(), "empty": g.probes - g.hits,
                    "yielded": g.outputs, "iterator_ms": g.ns as f64 / 1e6
                })
            })
            .collect::<Vec<_>>();
        let mut plan = Vec::new();
        explanation.write_in_json(&mut plan)?;
        let explain: serde_json::Value = serde_json::from_slice(&plan)?;
        println!(
            "{}",
            json!({"query":path,"rows":count,"groups":groups,"io":metrics,"explain":explain})
        );
    }
    Ok(())
}
