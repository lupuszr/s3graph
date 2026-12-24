//! Plan the strict successor self-join: a < b and no c with a < c < b.
//! The next distinct value is MIN(b) above a. Compute it once per value
//! group, retaining every original binding on both sides of a tie.
use crate::spareval::{ExpressionTerm as Value, QueryEvaluator, QueryResults};
use crate::{adaptive::JOIN_BYTES, reader::Reader};
use anyhow::Result;
use oxrdf::{Literal, Term, Variable};
use spargebra::{
    Query,
    algebra::{Expression as E, GraphPattern as G},
    term::{GroundTerm, NamedNodePattern as Name, TermPattern as T, TriplePattern},
};
use std::{cmp::Ordering, collections::HashMap};

pub(super) fn plan(rd: &Reader, eval: &QueryEvaluator, query: &mut Query) -> Result<()> {
    let (Query::Construct { pattern, .. } | Query::Select { pattern, .. }) = query else {
        return Ok(());
    };
    let mut root = pattern;
    // Never pre-evaluate inside a correlated scope or across a dataset change.
    while let G::Project { inner, .. }
    | G::OrderBy { inner, .. }
    | G::Distinct { inner }
    | G::Reduced { inner }
    | G::Group { inner, .. } = root
    {
        root = inner;
    }
    let Some(plan) = SuccessorJoin::recognize(root) else {
        return Ok(());
    };
    if let Some(join) = plan.execute(rd, eval)? {
        *root = join;
        rd.stats.borrow_mut().successor_joins += 1;
    } else {
        rd.stats.borrow_mut().successor_fallbacks += 1;
    }
    Ok(())
}

fn less(e: &E) -> Option<(&Variable, &Variable)> {
    let (a, b) = match e {
        E::Less(a, b) => (a, b),
        E::Greater(b, a) => (a, b),
        _ => return None,
    };
    match (a.as_ref(), b.as_ref()) {
        (E::Variable(x), E::Variable(y)) => Some((x, y)),
        _ => None,
    }
}

fn bounds(e: &E) -> Option<(&Variable, &Variable, &Variable, &G)> {
    let E::And(a, b) = e else { return None };
    let (order, negative) = if matches!(a.as_ref(), E::Not(_)) {
        (b, a)
    } else {
        (a, b)
    };
    let (start, end) = less(order)?;
    let E::Not(neg) = negative.as_ref() else {
        return None;
    };
    let E::Exists(inner) = neg.as_ref() else {
        return None;
    };
    let G::Filter {
        expr: E::And(low, high),
        inner,
    } = inner.as_ref()
    else {
        return None;
    };
    let (lo, hi) = (less(low)?, less(high)?);
    let ((x, mid), (other, y)) = if lo.0 == start { (lo, hi) } else { (hi, lo) };
    (x == start && y == end && mid == other).then_some((start, end, mid, inner))
}

fn bgp(g: &G) -> Option<(Option<&Name>, &[TriplePattern])> {
    let (name, body) = match g {
        G::Graph { name, inner } => (Some(name), inner.as_ref()),
        _ => (None, g),
    };
    let G::Bgp { patterns } = body else {
        return None;
    };
    Some((name, patterns))
}

/// Logical operator extracted from the algebra without reading the dataset.
/// Partition the input by keys, bind the endpoints of every adjacent pair
/// under strict ordering, and preserve the multiplicity of both endpoints.
struct SuccessorJoin {
    input: Query,
    keys: Vec<Variable>,
    left: [Variable; 2],
    right: [Variable; 2],
    slot: Variable,
}

impl SuccessorJoin {
    fn recognize(root: &G) -> Option<Self> {
        let G::Filter { expr, inner } = root else {
            return None;
        };
        let (start, end, mid, witness) = bounds(expr)?;
        let (scope, outer) = bgp(inner)?;
        let (inner_scope, test) = bgp(witness)?;
        if scope != inner_scope {
            return None;
        }
        // Exactly one ordering property per copy of the event pattern.
        let subject = |patterns: &[TriplePattern], value: &Variable| {
            let mut times = patterns
                .iter()
                .filter(|t| matches!(&t.object, T::Variable(v) if v == value));
            let T::Variable(s) = &times.next()?.subject else {
                return None;
            };
            times.next().is_none().then(|| s.clone())
        };
        let a = subject(outer, start)?;
        let b = subject(outer, end)?;
        let c = subject(test, mid)?;
        let private = [&a, start, &b, end, &c, mid];
        if private
            .iter()
            .enumerate()
            .any(|(i, v)| private[..i].contains(v))
            || matches!(scope, Some(Name::Variable(g)) if private.contains(&g))
        {
            return None;
        }
        // Match by RDF terms and variable identity, independent of triple
        // order. The witness must have exactly the same restrictions as
        // each endpoint. Extra patterns may depend only on partition keys.
        let event = |row: &Variable, time: &Variable| -> Option<Vec<TriplePattern>> {
            test.iter()
                .map(|t| {
                    if !matches!(&t.subject, T::Variable(v) if v == &c)
                        || !matches!(t.predicate, Name::NamedNode(_))
                    {
                        return None;
                    }
                    let object = match &t.object {
                        T::Variable(v) if v == mid => T::Variable(time.clone()),
                        T::Variable(v) if private.contains(&v) => return None,
                        T::BlankNode(_) => return None,
                        v => v.clone(),
                    };
                    Some(TriplePattern {
                        subject: T::Variable(row.clone()),
                        predicate: t.predicate.clone(),
                        object,
                    })
                })
                .collect()
        };
        let mut input = event(&a, start)?;
        let mut extra = outer.to_vec();
        for expected in input.iter().chain(&event(&b, end)?) {
            extra.swap_remove(extra.iter().position(|t| t == expected)?);
        }
        for t in &extra {
            if !matches!(t.predicate, Name::NamedNode(_))
                || [&t.subject, &t.object].iter().any(|x| match x {
                    T::Variable(v) => private.contains(&v),
                    T::BlankNode(_) => true,
                    _ => false,
                })
            {
                return None;
            }
        }
        input.extend(extra);
        let mut body = G::Bgp { patterns: input };
        if let Some(name) = scope {
            body = G::Graph {
                name: name.clone(),
                inner: Box::new(body),
            };
        }
        let mut keys = Vec::new();
        body.on_in_scope_variable(|v| {
            if v != &a && v != start && !keys.contains(v) {
                keys.push(v.clone());
            }
        });
        let left = [a, start.clone()];
        let input = Query::Select {
            pattern: G::Project {
                inner: Box::new(body),
                variables: keys.iter().chain(&left).cloned().collect(),
            },
            dataset: None,
            base_iri: None,
        };
        Some(Self {
            input,
            keys,
            left,
            right: [b, end.clone()],
            slot: c,
        })
    }
}

// Use spareval's parsed values for ordering only. The actual bindings keep
// their RDF spellings. Within a partition we require a single totally
// ordered domain, in particular no mixing zoned and unzoned dateTimes.
fn compare(a: &Value, b: &Value) -> Option<Ordering> {
    match (a, b) {
        (Value::DateTimeLiteral(x), Value::DateTimeLiteral(y))
            if x.timezone_offset().is_some() == y.timezone_offset().is_some() =>
        {
            x.partial_cmp(y)
        }
        (Value::IntegerLiteral(x), Value::IntegerLiteral(y)) => x.partial_cmp(y),
        (Value::DecimalLiteral(x), Value::DecimalLiteral(y)) => x.partial_cmp(y),
        (Value::StringLiteral(x), Value::StringLiteral(y)) => x.partial_cmp(y),
        _ => None,
    }
}

struct Event {
    order: Value,
    entity: GroundTerm,
    value: GroundTerm,
}

impl SuccessorJoin {
    fn execute(self, rd: &Reader, eval: &QueryEvaluator) -> Result<Option<G>> {
        let QueryResults::Solutions(rows) = eval.prepare(&self.input).execute(rd)? else {
            return Ok(None);
        };
        let mut partitions: HashMap<Vec<GroundTerm>, Vec<Event>> = HashMap::new();
        let mut budget = JOIN_BYTES;
        for row in rows {
            rd.check_cancelled()?;
            let row = row?;
            // Charge the sort input, variable payloads and both VALUES
            // sides, including room for the evaluator's copies. A failed
            // guard discards the whole plan before emitting any solution.
            let mut cost = 1024usize;
            for term in row.values() {
                let len = match term {
                    Some(Term::NamedNode(n)) => n.as_str().len(),
                    Some(Term::Literal(l)) => {
                        l.value().len()
                            + l.datatype().as_str().len()
                            + l.language().map_or(0, str::len)
                    }
                    _ => return Ok(None),
                };
                cost = cost.saturating_add(512usize.saturating_add(len.saturating_mul(8)));
            }
            let Some(rest) = budget.checked_sub(cost) else {
                return Ok(None);
            };
            budget = rest;
            let get = |v: &Variable| GroundTerm::try_from(row.get(v)?.clone()).ok();
            let Some(key) = self.keys.iter().map(get).collect::<Option<Vec<_>>>() else {
                return Ok(None);
            };
            let (Some(entity), Some(value)) = (get(&self.left[0]), get(&self.left[1])) else {
                return Ok(None);
            };
            let order = Value::from(Term::from(value.clone()));
            let events = partitions.entry(key).or_default();
            let first = events.first().map_or(&order, |e: &Event| &e.order);
            if compare(first, &order).is_none() {
                return Ok(None);
            }
            events.push(Event {
                order,
                entity,
                value,
            });
        }

        let mut left = Vec::new();
        let mut right = Vec::new();
        let mut rank = 0i64;
        for (key, mut events) in partitions {
            rd.check_cancelled()?;
            // The domain guard makes every pair in this partition comparable.
            events.sort_unstable_by(|a, b| compare(&a.order, &b.order).unwrap());
            let mut groups = events
                .chunk_by(|a, b| compare(&a.order, &b.order) == Some(Ordering::Equal))
                .peekable();
            let mut first = true;
            while let Some(group) = groups.next() {
                rd.check_cancelled()?;
                // Share one fresh join key between adjacent distinct values.
                // Joining the two linear tables streams all combinations of
                // tied endpoints without materializing their product here.
                let prev = Some(GroundTerm::Literal(Literal::from(rank)));
                rank += 1;
                let next = Some(GroundTerm::Literal(Literal::from(rank)));
                for e in group {
                    if !first {
                        right.push(vec![
                            prev.clone(),
                            Some(e.entity.clone()),
                            Some(e.value.clone()),
                        ]);
                    }
                    if groups.peek().is_some() {
                        let mut values: Vec<_> = key.iter().cloned().map(Some).collect();
                        values.extend([
                            next.clone(),
                            Some(e.entity.clone()),
                            Some(e.value.clone()),
                        ]);
                        left.push(values);
                    }
                }
                first = false;
            }
        }
        let mut variables = self.keys.clone();
        variables.extend(self.left.iter().chain(&self.right).cloned());
        // The witness variable was local to NOT EXISTS. Project it out so
        // neither SELECT * nor a construction template can observe the rank.
        let mut left_vars = self.keys;
        left_vars.push(self.slot.clone());
        left_vars.extend(self.left);
        let mut right_vars = vec![self.slot];
        right_vars.extend(self.right);
        Ok(Some(G::Project {
            variables,
            inner: Box::new(G::Join {
                left: Box::new(G::Values {
                    variables: left_vars,
                    bindings: left,
                }),
                right: Box::new(G::Values {
                    variables: right_vars,
                    bindings: right,
                }),
            }),
        }))
    }
}
