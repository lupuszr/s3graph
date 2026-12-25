//! Use the embedded Rust API and collect the same RDF strings as s3graph.
use anyhow::{Result, bail, ensure};
use oxigraph::{
    io::RdfFormat,
    sparql::{QueryResults, SparqlEvaluator},
    store::Store,
};
use std::{env, fs, io, path::Path, time::Instant};

fn main() -> Result<()> {
    if let Some(action @ ("load" | "load-nq")) = env::args().nth(1).as_deref() {
        ensure!(!Path::new("rocks").exists());
        let store = Store::open("rocks")?;
        let mut loader = store.bulk_loader();
        let (format, path) = if action == "load-nq" {
            (RdfFormat::NQuads, "graphs.nq")
        } else {
            (RdfFormat::NTriples, "common.nt")
        };
        loader.load_from_reader(format, fs::File::open(path)?)?;
        loader.commit()?;
        store.flush()?;
        store.optimize()?;
        store.flush()?;
        println!("{}", store.len()?);
        return Ok(());
    }
    if env::args().nth(1).as_deref() == Some("--insert") {
        ensure!(Path::new("rocks/CURRENT").is_file());
        let updates = env::args()
            .skip(2)
            .map(fs::read_to_string)
            .collect::<io::Result<Vec<_>>>()?;
        let start = Instant::now();
        let store = Store::open("rocks")?;
        println!("{}", start.elapsed().as_nanos());
        for text in updates {
            let start = Instant::now();
            SparqlEvaluator::new()
                .parse_update(&text)?
                .on_store(&store)
                .execute()?;
            println!("{}", start.elapsed().as_nanos());
        }
        return Ok(());
    }
    let queries = env::args()
        .skip(1)
        .map(fs::read_to_string)
        .collect::<io::Result<Vec<_>>>()?;
    let start = Instant::now();
    let store = Store::open_read_only("rocks")?;
    println!("{}", start.elapsed().as_nanos());
    for query in queries {
        let start = Instant::now();
        let QueryResults::Solutions(solutions) = SparqlEvaluator::new()
            .parse_query(&query)?
            .on_store(&store)
            .execute()?
        else {
            bail!("SELECT expected")
        };
        let vars: Vec<_> = solutions
            .variables()
            .iter()
            .map(|v| v.as_str().to_owned())
            .collect();
        let mut rows = Vec::new();
        for solution in solutions {
            rows.push(
                solution?
                    .values()
                    .iter()
                    .map(|v| v.as_ref().map(ToString::to_string))
                    .collect::<Vec<_>>(),
            );
        }
        let ns = start.elapsed().as_nanos();
        serde_json::to_writer(io::stdout().lock(), &(ns, vars, rows, ()))?;
        println!();
    }
    Ok(())
}
