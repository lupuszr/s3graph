//! Select an over-approximation of the facts needed by the supplied queries.
//! This is a workload slicer, not a general SPARQL query optimizer.
use super::*;
use rayon::prelude::*;
use serde_json::Value;
use spargebra::{
    Query, SparqlParser,
    algebra::{Expression as E, GraphPattern as G},
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    io::Write,
};
type Pattern = [String; 3];
type Branch = Vec<Pattern>;
fn product(a: Vec<Branch>, b: Vec<Branch>) -> Vec<Branch> {
    a.iter()
        .flat_map(|l| b.iter().map(move |r| [l.as_slice(), r.as_slice()].concat()))
        .collect()
}
fn branches(g: &G) -> Result<Vec<Branch>> {
    Ok(match g {
        G::Bgp { patterns } => vec![
            patterns
                .iter()
                .map(|t| {
                    [
                        t.subject.to_string(),
                        t.predicate.to_string(),
                        t.object.to_string(),
                    ]
                })
                .collect(),
        ],
        G::Join { left, right } => product(branches(left)?, branches(right)?),
        G::Union { left, right } => [branches(left)?, branches(right)?].concat(),
        G::LeftJoin { left, right, .. } => {
            let l = branches(left)?;
            [l.clone(), product(l, branches(right)?)].concat()
        }
        G::Filter { inner, expr } => {
            let base = branches(inner)?;
            match expr {
                E::Not(e) if matches!(**e, E::Exists(_)) => {
                    let E::Exists(pattern) = &**e else {
                        unreachable!()
                    };
                    [base.clone(), product(base, branches(pattern)?)].concat()
                }
                E::In(var, values)
                    if matches!(**var, E::Variable(_))
                        && values.iter().all(|v| matches!(v, E::NamedNode(_))) =>
                {
                    let mut expanded = vec![];
                    for value in values {
                        let mut b = base.clone();
                        for field in b.iter_mut().flatten().flatten() {
                            if *field == var.to_string() {
                                *field = value.to_string()
                            }
                        }
                        expanded.extend(b);
                    }
                    expanded
                }
                _ => {
                    ensure!(!expr.to_string().contains("EXISTS"));
                    base
                }
            }
        }
        G::Extend { inner, .. }
        | G::Group { inner, .. }
        | G::OrderBy { inner, .. }
        | G::Slice { inner, .. }
        | G::Distinct { inner, .. }
        | G::Project { inner, .. } => branches(inner)?,
        _ => anyhow::bail!("unsupported algebra {g}"),
    })
}
fn workloads() -> Result<Vec<Branch>> {
    let mut q = vec![];
    for line in fs::read_to_string("questions.jsonl")?.lines() {
        let data: Value = serde_json::from_str(line)?;
        let parsed =
            SparqlParser::new().parse_query(data["sparql"].as_str().context("missing query")?)?;
        let (Query::Select { pattern, .. } | Query::Ask { pattern, .. }) = parsed else {
            anyhow::bail!("expected query")
        };
        q.extend(branches(&pattern)?);
    }
    Ok(q)
}
fn key(t: &Pattern) -> Pattern {
    t.each_ref().map(|x| {
        if x.starts_with('?') {
            String::new()
        } else {
            x.clone()
        }
    })
}
fn file(i: usize, source: usize) -> String {
    format!("scratch/{i}-{source}.zst")
}
#[derive(Default)]
struct Lookup {
    all: Option<usize>,
    subject: HashMap<String, usize>,
    object: HashMap<String, usize>,
    both: HashMap<String, HashMap<String, usize>>,
}
pub fn filter(paths: &[String]) -> Result<()> {
    fs::create_dir("scratch")?;
    let plans = workloads()?;
    let keys: BTreeSet<_> = plans.iter().flatten().map(key).collect();
    let mut by_p = HashMap::<String, Lookup>::new();
    let mut any = HashMap::new();
    for (i, [s, p, o]) in keys.iter().enumerate() {
        if p.is_empty() {
            ensure!(!s.is_empty() && o.is_empty());
            any.insert(s.as_str(), i);
            continue;
        }
        let idx = by_p.entry(p.clone()).or_default();
        match (s.is_empty(), o.is_empty()) {
            (true, true) => {
                idx.all = Some(i);
            }
            (false, true) => {
                idx.subject.insert(s.clone(), i);
            }
            (true, false) => {
                idx.object.insert(o.clone(), i);
            }
            _ => {
                idx.both.entry(s.clone()).or_default().insert(o.clone(), i);
            }
        }
    }
    let counts: Vec<_> = paths
        .par_iter()
        .enumerate()
        .map(|(source, path)| -> Result<Vec<usize>> {
            let mut out = HashMap::new();
            let mut counts = vec![0; keys.len()];
            scan(path, |s, p, o| {
                let mut add = |&i: &usize| -> Result<()> {
                    let w = match out.entry(i) {
                        std::collections::hash_map::Entry::Vacant(e) => {
                            e.insert(zstd::Encoder::new(fs::File::create(file(i, source))?, 1)?)
                        }
                        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                    };
                    counts[i] += 1;
                    writeln!(w, "{s} {p} {o} .")?;
                    Ok(())
                };
                if let Some(e) = by_p.get(p) {
                    if let Some(i) = &e.all {
                        add(i)?
                    }
                    if let Some(i) = e.subject.get(s) {
                        add(i)?
                    }
                    if let Some(i) = e.object.get(o) {
                        add(i)?
                    }
                    if let Some(i) = e.both.get(s).and_then(|m| m.get(o)) {
                        add(i)?
                    }
                }
                if let Some(i) = any.get(s) {
                    add(i)?
                }
                Ok(())
            })?;
            for (_, w) in out {
                w.finish()?;
            }
            Ok(counts)
        })
        .collect::<Result<_>>()?;
    fs::write("scratch/counts.json", serde_json::to_vec(&(keys, counts))?)?;
    Ok(())
}
pub fn reduce() -> Result<()> {
    let (keys, counts): (Vec<Pattern>, Vec<Vec<usize>>) =
        serde_json::from_slice(&fs::read("scratch/counts.json")?)?;
    let lookup: HashMap<_, _> = keys.into_iter().enumerate().map(|(i, p)| (p, i)).collect();
    let cardinality = |i: usize| counts.iter().map(|c| c[i]).sum::<usize>();
    let mut kept = BTreeSet::new();
    for mut todo in workloads()? {
        let mut bound = HashMap::<String, HashSet<String>>::new();
        while !todo.is_empty() {
            let (pos, _) = todo
                .iter()
                .enumerate()
                .min_by_key(|(_, t)| {
                    (
                        !t.iter().any(|var| bound.contains_key(var)),
                        cardinality(lookup[&key(t)]),
                    )
                })
                .unwrap();
            let pattern = todo.swap_remove(pos);
            let id = lookup[&key(&pattern)];
            let mut next = HashMap::<String, HashSet<String>>::new();
            let mut matched = false;
            for (source, c) in counts.iter().enumerate() {
                if c[id] == 0 {
                    continue;
                }
                let f = fs::File::open(file(id, source))?;
                let mut r = BufReader::new(zstd::Decoder::new(f)?);
                let mut row = String::new();
                loop {
                    row.clear();
                    if r.read_line(&mut row)? == 0 {
                        break;
                    }
                    let mut parts = row.strip_suffix(" .\n").unwrap().splitn(3, ' ');
                    let fields = [
                        parts.next().unwrap(),
                        parts.next().unwrap(),
                        parts.next().unwrap(),
                    ];
                    if pattern
                        .iter()
                        .zip(fields)
                        .any(|(v, x)| bound.get(v).is_some_and(|set| !set.contains(x)))
                    {
                        continue;
                    }
                    matched = true;
                    for (v, x) in pattern.iter().zip(fields) {
                        if v.starts_with('?') && todo.iter().any(|p| p.contains(v)) {
                            next.entry(v.clone()).or_default().insert(x.to_owned());
                        }
                    }
                    kept.insert(row.clone());
                }
            }
            if !matched {
                break;
            }
            bound.extend(next);
        }
    }
    eprintln!("{} unique lines", kept.len());
    let mut f = std::io::BufWriter::new(fs::File::create("slice.nt")?);
    for line in kept {
        f.write_all(line.as_bytes())?;
    }
    f.flush()?;
    Ok(())
}

#[test]
fn include_optional_and_negative_evidence() -> Result<()> {
    let Query::Select{pattern,..}=SparqlParser::new().parse_query(
 "SELECT ?s WHERE { ?s <urn:p> <urn:a> OPTIONAL { ?s <urn:opt> ?o } FILTER NOT EXISTS { ?s <urn:block> ?b } }"
 )? else {unreachable!()};
    let plans = branches(&pattern)?;
    let mut sizes = plans.iter().map(Vec::len).collect::<Vec<_>>();
    sizes.sort();
    assert_eq!(sizes, [1, 2, 2, 3]);
    Ok(())
}
