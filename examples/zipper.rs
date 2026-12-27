//! Interactive traversal from an explicit IRI on one or two pinned graphs.
use anyhow::{Context, Result, ensure};
use clap::Parser;
use oxrdf::NamedNode;
use oxrdfio::{RdfFormat, RdfParser};
use s3graph::{
    tx::{
        Database,
        projection::{LocalModel, Statement},
    },
    zipper::{SearchBudget, SemanticZipper, ShapePolicy, Shapes, Source},
};
use serde_json::json;
use std::{fs::File, path::PathBuf, time::Duration};

#[derive(Parser)]
#[command(about = "Explore RDF with a resumable, time-budgeted zipper")]
struct Args {
    /// Generate and verify competing SPARQL paths directly.
    #[arg(long)]
    autonomous: bool,
    /// Enable named OWL consequences in the vocabulary.
    #[arg(long,requires_all=["autonomous","ontology"])]
    owl: bool,
    /// Derive advisory SHACL object shapes from the vocabulary ranges.
    #[arg(long,requires_all=["autonomous","ontology"],conflicts_with="shapes")]
    range_shapes: bool,
    /// Explicit SHACL shapes in Turtle.
    #[arg(long, requires = "autonomous")]
    shapes: Option<PathBuf>,
    /// Score shapes only if the predicate has support in the question.
    #[arg(long, requires = "autonomous", conflicts_with = "strict_shapes")]
    grounded_shapes: bool,
    /// Require each SELECT value to be targeted and all constraints to pass.
    #[arg(long, requires = "shapes")]
    strict_shapes: bool,
    /// Local database with a transaction HEAD.
    #[arg(long, required_unless_present = "endpoint")]
    database: Option<PathBuf>,
    #[arg(long, requires = "database")]
    version: Option<u64>,
    /// Explicit s3graph endpoint ending in /sparql.
    #[arg(long, requires = "remote_version")]
    endpoint: Option<String>,
    #[arg(long, requires = "endpoint")]
    remote_version: Option<u64>,
    #[arg(long)]
    graph: String,
    /// Override the named graph for the HTTP source.
    #[arg(long, requires = "endpoint")]
    remote_graph: Option<String>,
    /// IRI to start from. Repeat for multiple candidates.
    #[arg(long, required = true)]
    focus: Vec<String>,
    #[arg(long)]
    question: String,
    /// N-Triples containing RDF vocabulary labels.
    #[arg(long)]
    ontology: Option<PathBuf>,
    #[arg(long, requires = "passage_model")]
    query_model: Option<PathBuf>,
    #[arg(long, requires = "query_model")]
    passage_model: Option<PathBuf>,
    /// Additional thinking time per call. All steps share a cursor.
    #[arg(long, value_delimiter = ',', default_value = "100,900")]
    thinking_ms: Vec<u64>,
    #[arg(long, default_value_t = SearchBudget::default().max_gets)]
    max_requests: u64,
    #[arg(long, default_value_t = SearchBudget::default().max_bytes)]
    max_bytes: u64,
    #[arg(long, default_value_t = SearchBudget::default().max_memory)]
    max_retained: usize,
    #[arg(long, default_value_t = SearchBudget::default().max_embeddings)]
    max_embeddings: usize,
    #[arg(long, default_value_t = SearchBudget::default().max_probes)]
    max_probes: usize,
    #[arg(long, default_value_t = SearchBudget::default().max_depth)]
    max_depth: usize,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let mut ontology = Vec::new();
    if let Some(file) = &args.ontology {
        for row in RdfParser::from_format(RdfFormat::NTriples).for_reader(File::open(file)?) {
            let row = row?;
            ontology.push(Statement {
                subject: row.subject.into(),
                predicate: row.predicate,
                object: row.object,
            });
        }
    }
    let snapshot = args
        .database
        .as_ref()
        .map(|dir| -> Result<_> {
            ensure!(dir.is_dir(), "local database directory does not exist");
            Database::local(dir)?.snapshot(args.version)
        })
        .transpose()?;
    let mut sources = vec![];
    if let Some(snap) = &snapshot {
        sources.push(Source::local(&snap.reader, &args.graph)?);
    }
    if let Some(endpoint) = &args.endpoint {
        sources.push(Source::http(
            endpoint,
            args.remote_version.context("missing version")?,
            args.remote_graph.as_deref().unwrap_or(&args.graph),
        )?);
    }
    let budget = SearchBudget {
        max_gets: args.max_requests,
        max_bytes: args.max_bytes,
        max_memory: args.max_retained,
        max_embeddings: args.max_embeddings,
        max_probes: args.max_probes,
        max_depth: args.max_depth,
        ..Default::default()
    };
    let query = args.query_model.map(LocalModel::open).transpose()?;
    let passage = args.passage_model.map(LocalModel::open).transpose()?;
    let mut vocabulary = s3graph::zipper::Ontology::new(&ontology);
    if args.owl {
        vocabulary = vocabulary.with_owl()
    }
    let shapes = if let Some(path) = args.shapes {
        Some(Shapes::from_turtle(File::open(path)?)?)
    } else {
        args.range_shapes.then(|| Shapes::from_ranges(&ontology))
    };
    let mut cursor = SemanticZipper::new(&args.question, &ontology, &[], sources, budget)?;
    if let (Some(q), Some(p)) = (&query, &passage) {
        cursor = cursor.with_embeddings(q, p)?;
    }
    if args.autonomous {
        cursor = cursor.autonomous(&vocabulary)?;
    }
    ensure!(
        !args.grounded_shapes || shapes.is_some(),
        "grounded shapes require --shapes or --range-shapes"
    );
    if let Some(s) = &shapes {
        cursor = cursor.with_shapes(
            s,
            if args.strict_shapes {
                ShapePolicy::Strict
            } else if args.grounded_shapes {
                ShapePolicy::Grounded
            } else {
                ShapePolicy::Advisory
            },
        )?;
    }
    for focus in args.focus {
        cursor.focus(NamedNode::new(focus)?);
    }
    for ms in args.thinking_ms {
        let progress = cursor.stream(Duration::from_millis(ms), |a, cost| {
            println!("{}", json!({
                "answers": a.values.iter().map(ToString::to_string).collect::<Vec<_>>(),
                "evidence": a.trails.iter().map(|t| t.iter().map(AsRef::as_ref).collect::<Vec<_>>()).collect::<Vec<_>>(),
                "query":a.sparql,"score":a.score,"elapsed_us":cost.elapsed_us
            }));
            true
        })?;
        println!(
            "{}",
            json!({"stop":progress.stop, "cost":progress.cost,"pending":progress.pending, "navigation":cursor.navigation()})
        );
        if progress.pending == 0 {
            break;
        }
    }
    Ok(())
}
