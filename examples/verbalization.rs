//! Replay the previous model inputs and verify the current rankings against
//! actual persisted indexes. Run with the path to the local embedding provider.
use anyhow::{Context, Result, ensure};
use s3graph::tx::{
    Database,
    projection::{Embedder, LocalModel, ProjectionSpec, Vectors},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type Row = [String; 4];
const PEOPLE: &str = include_str!("projection/people.ru");
const TEMPLATES: &str = include_str!("projection/templates.ru");
const QUERIES: &str = include_str!("projection/benchmark/queries.tsv");
const PREVIOUS: &str = include_str!("projection/benchmark/baseline-old.json");

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| f64::from(x) * f64::from(y))
        .sum()
}
fn score(a: &[f32], b: &[f32]) -> f64 {
    dot(a, b) / (dot(a, a).sqrt() * dot(b, b).sqrt())
}

fn run(
    model: &LocalModel,
    fixture: &str,
    queries: &str,
    previous: &str,
    templates: bool,
) -> Result<Value> {
    let before: Vec<Row> = serde_json::from_str(previous)?;
    let temp = tempfile::tempdir()?;
    let db = Database::local(temp.path())?;
    let seed = db.update("seed", fixture)?;
    let version = if templates {
        db.update("extra", TEMPLATES)?.version
    } else {
        seed.version
    };
    let snapshot = db.snapshot(None)?;
    let contexts = snapshot.triple_contexts("urn:people", &snapshot, "urn:movement")?;
    let after: Vec<Row> = contexts
        .into_iter()
        .map(|ctx| {
            let t = ctx.statement;
            [
                t.subject.to_string(),
                t.predicate.to_string(),
                t.object.to_string(),
                ctx.text,
            ]
        })
        .collect();
    drop(snapshot);
    ensure!(
        before.len() == after.len() && before.iter().zip(&after).all(|(a, b)| a[..3] == b[..3]),
        "candidate set changed"
    );
    let inputs = before
        .iter()
        .chain(&after)
        .map(|r| r[3].as_str())
        .chain(queries.lines().map(|l| l.rsplit_once('\t').unwrap().1))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut v = BTreeMap::new();
    for batch in inputs.chunks(64) {
        let vectors = model.embed(batch)?;
        ensure!(vectors.len() == batch.len());
        v.extend(batch.iter().map(|s| s.to_string()).zip(vectors));
    }
    let db = db.with_embedder(Vectors {
        model: model.model().into(),
        dimensions: model.dimensions(),
        vectors: v.clone(),
    })?;
    db.put_projection(
        "build",
        ProjectionSpec {
            name: "urn:trips",
            graph: "urn:people",
            ontology: "urn:movement",
            ontology_version: version,
            model: model.model(),
        },
    )?;
    let s = db.snapshot(None)?;
    let mut results = vec![];
    for line in queries.lines() {
        let [lang, subject, predicate, q]: [&str; 4] =
            line.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let key = format!("<urn:{subject}>");
        let rel = if predicate == "label" {
            oxrdf::vocab::rdfs::LABEL.to_string()
        } else {
            format!("<urn:{predicate}>")
        };
        let matches: Vec<_> = before
            .iter()
            .enumerate()
            .filter(|(_, r)| r[0] == key && r[1] == rel)
            .map(|(i, _)| i)
            .collect();
        ensure!(matches.len() == 1, "target must be unique");
        let target = matches[0];
        let rank = |rows: &[Row]| {
            let mut order: Vec<_> = rows
                .iter()
                .enumerate()
                .map(|(i, r)| (i, score(&v[&r[3]], &v[q])))
                .collect();
            order.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            order
        };
        let old = rank(&before);
        let new = rank(&after);
        let actual = s.search_vector("urn:trips", model.model(), &v[q], after.len())?;
        ensure!(actual.len() == new.len());
        for (&(i, expected), hit) in new.iter().zip(&actual) {
            let statement = &hit.context.statement;
            ensure!(
                (expected - hit.score).abs() < 1e-12
                    && after[i][..3]
                        == [
                            statement.subject.to_string(),
                            statement.predicate.to_string(),
                            statement.object.to_string()
                        ],
                "engine rank mismatch"
            );
        }
        let summarize = |ranking: &[(usize, f64)]| {
            let pos = ranking.iter().position(|x| x.0 == target).unwrap();
            json!({"rank":pos+1,"score":ranking[pos].1,"first":ranking[0].0})
        };
        results.push(json!({"language":lang,"question":q,"target":target,"before":summarize(&old),"after":summarize(&new)}));
    }
    let summary = |variant: &str| {
        let ranks = results
            .iter()
            .map(|r| r[variant]["rank"].as_u64().unwrap())
            .collect::<Vec<_>>();
        let hits = |k| ranks.iter().filter(|&&r| r <= k).count();
        json!({"questions":ranks.len(),"hit1":hits(1),"hit3":hits(3),"hit10":hits(10),
            "mrr":ranks.iter().map(|&r|1./r as f64).sum::<f64>()/ranks.len() as f64})
    };
    let size = |rows: &[Row]| rows.iter().map(|r| r[3].len()).sum::<usize>();
    let p = s.projections()?.pop().unwrap();
    Ok(
        json!({"before":summary("before"),"after":summary("after"),"text_bytes":[size(&before),size(&after)],
        "vectors":p.vectors,"projection_bytes":p.bytes,"documents":after,"results":results}),
    )
}

fn main() -> Result<()> {
    let model = LocalModel::open(
        std::env::args_os()
            .nth(1)
            .context("provide an embedding executable")?,
    )?;
    let result = json!({
        "model":model.model(),"dimensions":model.dimensions(),
        "automatic":run(&model,PEOPLE,QUERIES,PREVIOUS,false)?,
        "templates":run(&model,PEOPLE,QUERIES,PREVIOUS,true)?,
        "iri":run(&model,include_str!("projection/benchmark/iri.ru"),
            include_str!("projection/benchmark/iri.tsv"),include_str!("projection/benchmark/baseline-iri.json"),false)?
    });
    println!("{}", serde_json::to_string_pretty(&result)?);
    Ok(())
}
