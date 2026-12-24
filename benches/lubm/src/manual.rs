//! Physical controls for the pinned LUBM Q09 only. No production query matching.
use anyhow::{Result, ensure};
use s3graph::spareval::{QueryEvaluator, QueryResults};
use s3graph::{query::Answer, reader::Reader};
use spargebra::SparqlParser;
use sparopt::algebra::{GraphPattern as G, JoinAlgorithm};

fn leaves<'a>(g: &'a G, out: &mut Vec<&'a G>) {
    match g {
        G::Join { left, right, .. } => {
            leaves(left, out);
            leaves(right, out);
        }
        G::QuadPattern { .. } => out.push(g),
        _ => panic!("expected the pinned Q09 BGP"),
    }
}
fn plan(root: &G, shape: &str) -> Option<G> {
    let G::Project { inner, variables } = root else {
        panic!("expected SELECT")
    };
    let mut v = Vec::new();
    leaves(inner, &mut v);
    assert_eq!(v.len(), 6);
    assert!(variables.iter().map(|v| v.as_str()).eq(["x", "y", "z"]));
    let hash = |l, r, indices: &[usize]| {
        G::join(
            l,
            r,
            JoinAlgorithm::HashBuildLeftProbeRight {
                keys: indices.iter().map(|&i| variables[i].clone()).collect(),
            },
        )
    };
    let a = hash(v[0].clone(), v[3].clone(), &[0]);
    let c = if shape == "bushy" {
        hash(a, hash(v[1].clone(), v[4].clone(), &[1]), &[1])
    } else {
        hash(hash(a, v[1].clone(), &[1]), v[4].clone(), &[1])
    };
    let d = if shape == "reverse" {
        hash(v[5].clone(), c, &[0, 2])
    } else {
        hash(c, v[5].clone(), &[0, 2])
    };
    Some(G::Project {
        inner: Box::new(hash(d, v[2].clone(), &[2])),
        variables: variables.clone(),
    })
}

pub fn run(rd: &Reader, text: &str, shape: &str, explain: bool) -> Result<Answer> {
    ensure!(matches!(shape, "linear" | "reverse" | "bushy"));
    let q = SparqlParser::new().parse_query(text)?;
    let evaluator = if explain {
        QueryEvaluator::new().compute_statistics()
    } else {
        QueryEvaluator::new()
    };
    let prepared = evaluator.prepare(&q);
    let choose = |root: &G| plan(root, shape);
    let (result, trace) = if explain {
        let (r, t) = prepared.explain_with_planner(rd, choose);
        (r, Some(t))
    } else {
        (prepared.execute_with_planner(rd, choose), None)
    };
    let QueryResults::Solutions(rows) = result? else {
        anyhow::bail!("expected solutions")
    };
    let vars = rows
        .variables()
        .iter()
        .map(|v| v.as_str().to_owned())
        .collect();
    let rows = rows
        .map(|r| {
            Ok(r?
                .values()
                .iter()
                .map(|v| v.as_ref().map(ToString::to_string))
                .collect())
        })
        .collect::<Result<_>>()?;
    if let Some(trace) = trace {
        trace.write_in_json(std::io::stderr().lock())?;
        eprintln!();
    }
    Ok(Answer::Select { vars, rows })
}
