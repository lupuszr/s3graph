//! Repartition an already prepared sorted SPO file without changing its RDF set.
//! Benchmark fixture builder only. Retain one dictionary text and one chunk.
use anyhow::{Context, Result, ensure};
use clap::Parser;
use s3graph::{
    format::{Catalog, Segment, object},
    predicates::PredicateBuilder,
    prepare,
    writer::{self, Options, Sizes, Writer},
};
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Seek, SeekFrom},
    path::PathBuf,
};
#[derive(Parser)]
struct Input {
    prepared: PathBuf,
    out: PathBuf,
    #[arg(long, default_value_t = 151)]
    sections: usize,
    /// Also write 16 pairs of endpoint lookups at evenly spaced SPO ranks.
    #[arg(long)]
    endpoint_queries: Option<PathBuf>,
}
fn main() -> Result<()> {
    let args = Input::parse();
    let source = &args.prepared;
    let spo = source.join("spo");
    let bytes = fs::metadata(&spo)?.len();
    ensure!(bytes > 0 && bytes.is_multiple_of(12) && args.sections > 0);
    let n = usize::try_from(bytes / 12)?.div_ceil(args.sections);
    let dict = fs::read_to_string(source.join("terms"))?;
    let terms: Vec<_> = dict.lines().collect();
    let mut input = BufReader::new(File::open(&spo)?);
    if let Some(dir) = &args.endpoint_queries {
        fs::create_dir(dir)?;
        for i in 0..16 {
            let rank = (bytes / 12) * (2 * i + 1) / 32;
            input.seek(SeekFrom::Start(rank * 12))?;
            let [s, _, o] = prepare::read_row(&mut input)?.context("missing sample")?;
            let s = terms.get(s as usize).context("missing subject")?;
            let o = terms.get(o as usize).context("missing object")?;
            ensure!(
                s.starts_with('<') && !o.starts_with("_:"),
                "sample contains blank node"
            );
            fs::write(
                dir.join(format!("{i:02}s.rq")),
                format!("SELECT ?p ?o WHERE {{ {s} ?p ?o }}\n"),
            )?;
            fs::write(
                dir.join(format!("{i:02}o.rq")),
                format!("SELECT ?s ?p WHERE {{ ?s ?p {o} }}\n"),
            )?;
        }
        input.rewind()?;
    }
    fs::create_dir(&args.out)?;
    let mut pred = PredicateBuilder::new(Default::default());
    let opts = Options::default();
    let mut catalog = Catalog::new(opts.codec, false);
    let mut sizes = Sizes::default();
    let mut previous = None;
    loop {
        let mut rows = vec![];
        while rows.len() < n {
            let Some(row) = prepare::read_row(&mut input)? else {
                break;
            };
            ensure!(previous.is_none_or(|v| v < row), "SPO order");
            previous = Some(row);
            rows.push(row);
        }
        if rows.is_empty() {
            break;
        }
        let mut ids = rows.as_flattened().to_vec();
        ids.sort_unstable();
        ids.dedup();
        let words = ids
            .iter()
            .map(|&i| Ok(terms.get(i as usize).context("unknown ID")?.to_string()))
            .collect::<Result<Vec<_>>>()?;
        for id in rows.as_flattened_mut() {
            *id = ids.binary_search(id).unwrap().try_into()?;
        }
        let file = File::create_new(args.out.join(object(catalog.segments.len())))?;
        let mut w = Writer::new(BufWriter::new(file), opts).with_predicates(&mut pred);
        let section = w.memory("", &words, &mut rows)?;
        let info = w.finish()?;
        sizes.add(&info);
        catalog.segments.push(Segment {
            placement: None,
            graph_id: None,
            bytes: info.objects_bytes,
            sections: vec![section],
        });
    }
    ensure!(sizes.triples == bytes / 12);
    pred.finish(&mut catalog)?;
    println!(
        "{}",
        serde_json::to_string(&writer::save(&args.out, &catalog, sizes)?)?
    );
    Ok(())
}
