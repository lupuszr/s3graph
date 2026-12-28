//! Public DBpedia evaluations. See examples/public_kb/README.md.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
};
#[path = "public_kb/entity.rs"]
mod entity;
#[path = "public_kb/filter_build.rs"]
mod filter_build;
#[path = "public_kb/full.rs"]
mod full;
#[path = "public_kb/full_qa.rs"]
mod full_qa;
#[path = "public_kb/live.rs"]
mod live;
#[path = "public_kb/neighbors.rs"]
mod neighbors;
#[path = "public_kb/qa_metrics.rs"]
mod qa_metrics;
#[path = "public_kb/qald.rs"]
mod qald;
#[path = "public_kb/score.rs"]
mod score;
#[path = "public_kb/semantic.rs"]
mod semantic;
#[path = "public_kb/shortlist.rs"]
mod shortlist;
#[path = "public_kb/slice.rs"]
mod slice;

fn scan(path: &str, mut visitor: impl FnMut(&str, &str, &str) -> Result<()>) -> Result<()> {
    let file = fs::File::open(path).with_context(|| path.to_string())?;
    let input: Box<dyn std::io::Read> = if path.ends_with(".bz2") {
        Box::new(bzip2::read::MultiBzDecoder::new(file))
    } else {
        Box::new(file)
    };
    let mut r = BufReader::with_capacity(256 * 1024, input);
    let mut line = String::new();
    let mut n = 0;
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            break;
        }
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let mut it = line.splitn(3, ' ');
        let (s, p, o) = (
            it.next().unwrap(),
            it.next().context("predicate")?,
            it.next().context("object")?,
        );
        visitor(
            s,
            p,
            o.trim_end().strip_suffix('.').context("dot")?.trim_end(),
        )?;
        n += 1;
    }
    eprintln!("{path} {n} rows");
    Ok(())
}

#[derive(clap::Parser)]
#[command(about = "Evaluate QALD-9 and DBpedia-Entity v2 in a private working directory")]
struct Args {
    directory: std::path::PathBuf,
    #[command(subcommand)]
    stage: Stage,
}

#[derive(clap::Subcommand)]
enum Stage {
    /// Index directed predicates of an existing prepared route table.
    PreparePredicates {
        routes: std::path::PathBuf,
        output: std::path::PathBuf,
        #[arg(long)]
        routes_sha256: String,
    },
    /// Prepare reusable entity routes and directed predicate lists for the zipper.
    PrepareRoutes {
        output: std::path::PathBuf,
        /// Build or verify only the transposed filters, leaving entity routes alone.
        #[arg(long)]
        filters_only: bool,
        /// Skip predicate preparation when reproducing earlier experiments.
        #[arg(long, conflicts_with = "filters_only")]
        no_predicate_index: bool,
    },
    /// Prepare compact vectors for the entity and ontology vocabulary.
    AnchorBuild(full_qa::anchors::Build),
    /// Compare independent candidate generation stages with identical frozen E5 inputs.
    AnchorReplay(full_qa::anchors::Replay),
    /// Freeze local question embeddings and predicate labels separately from training.
    PolicyPrepare(full_qa::policy::Prepare),
    /// Measure learned path ranking and zipper navigation independently or together.
    PolicyReplay(Box<full_qa::policy::Replay>),
    /// Train a question-to-answer profile on the independent training walks.
    FitAnswers {
        training: std::path::PathBuf,
        output: std::path::PathBuf,
    },
    /// Train and calibrate the incumbent-versus-alternative ranker on training RDF.
    FitSelector(full_qa::policy::walks::selector::Train),
    /// Compare legal cursor actions by executing alternative training walks.
    FitSteering(full_qa::policy::walks::steer::Train),
    /// Report overlap of training roots with reference query resources.
    AuditRoots {
        test: std::path::PathBuf,
        output: std::path::PathBuf,
    },
    /// Select among complete replay streams in lockstep, without reference answers.
    SelectAnswers(full_qa::policy::walks::selector::Select),
    /// Build a separate RDF neighborhood index for supervised training walks.
    TracePrepare(full_qa::policy::walks::PrepareWalks),
    /// Explore alternative actions and score the complete verified answer after each walk.
    TraceRollouts(full_qa::policy::walks::Rollouts),
    /// Encode local endpoint and ontology labels for a neighborhood policy.
    TransitionContext(full_qa::policy::neighborhood::Prepare),
    /// Fit the four optional walk components, with independent training rollouts.
    WalkLearn(full_qa::policy::walks::Learn),
    TransitionFit(full_qa::policy::transition::Fit),
    /// Learn separate path and movement scores from English training SPARQL.
    PolicyFit(full_qa::policy::Fit),
    /// Audit the frozen candidate lists against QALD answers and reference SPARQL.
    FullCoverage {
        trace_dir: std::path::PathBuf,
        output: std::path::PathBuf,
    },
    /// Inspect the frozen input to navigation, offline and without answering questions.
    QuestionCoverage {
        gold: std::path::PathBuf,
        output: std::path::PathBuf,
    },
    /// Prepare verified role filters for full-index ablations.
    FullFilters,
    /// Measure phase costs on the same ranked questions and immutable index.
    AnswerCost(full_qa::cost::Trial),
    /// Replay the pinned answers with a fresh reader per strategy.
    Zipper {
        output: std::path::PathBuf,
        #[arg(long)]
        mode: full_qa::zipper::Mode,
        /// Additional inference and validation for autonomous search.
        #[arg(long, default_value = "none")]
        rules: full_qa::zipper::Rules,
        #[arg(long)]
        query: Option<std::path::PathBuf>,
        #[arg(long)]
        passage: Option<std::path::PathBuf>,
        #[arg(long)]
        rustfs: bool,
    },
    /// Replay frozen E5 anchors with isolated caches and rotated arm order.
    FullReplay {
        output: std::path::PathBuf,
        #[arg(long)]
        rustfs: bool,
    },
    /// Scan every indexed section, wait for ranked anchors, then plan on that same snapshot.
    FullQa {
        #[arg(long)]
        wait_seconds: u64,
    },
    /// Encode only the per-question candidates of the full-index search.
    FullRank {
        /// Keep up to 64 scored positions in a separate pool for anchor experiments.
        #[arg(long)]
        pool: bool,
        passage: String,
        question: String,
    },
    /// Build a complete RDF snapshot from the pinned English archives.
    FullBuild {
        inputs: std::path::PathBuf,
    },
    /// Build one shared candidate cache from the public English DBpedia endpoint.
    LiveCandidates {
        /// Inspect a frozen cache offline. Record every missing directional probe.
        #[arg(long)]
        cached_only: bool,
    },
    /// Collect generated patterns for streaming filter/reduce, without gold SPARQL.
    ArchivePatterns {
        #[arg(required = true)]
        traces: Vec<String>,
    },
    /// Run the generated plans on the reduced union of matching archive triples.
    ArchivePlans {
        trace: String,
        output: std::path::PathBuf,
    },
    /// Generate one plan per public question from a single shared snapshot.
    SharedPlans {
        query_adapter: String,
    },
    /// Execute auto plans from a public QALD trace on the English DBpedia default graph.
    LiveExecute {
        trace: String,
        output: std::path::PathBuf,
    },
    GradeLive {
        reference: String,
        trace: String,
        output: std::path::PathBuf,
    },
    Plans {
        query_adapter: String,
        output: std::path::PathBuf,
    },
    GradePlans {
        reference: String,
        trace: String,
        output: std::path::PathBuf,
    },
    Follow {
        query_adapter: String,
        output: std::path::PathBuf,
    },
    GradeFollow {
        reference: String,
        trace: String,
        output: std::path::PathBuf,
    },
    Neighbors {
        trace: String,
        #[arg(required = true)]
        sources: Vec<String>,
    },
    Shortlist {
        #[arg(required = true)]
        sources: Vec<String>,
    },
    SemanticSeed {
        passage_adapter: String,
    },
    Search {
        query_adapter: String,
    },
    Isolated {
        passage_adapter: String,
        query_adapter: String,
        /// Keep each indexed database to replay the same anchors with RDF traversal.
        #[arg(long)]
        retain: bool,
    },
    English,
    Grade {
        reference: String,
    },
    Expand {
        #[arg(required = true)]
        sources: Vec<String>,
    },
    Prepare,
    Filter {
        #[arg(required = true)]
        sources: Vec<String>,
    },
    Reduce,
    Validate,
    Evaluate,
    Retrieve,
    Project {
        passage_adapter: String,
    },
    Rerank {
        query_adapter: String,
    },
    Score,
}

fn main() -> Result<()> {
    use clap::Parser;
    let args = Args::parse();
    std::env::set_current_dir(args.directory)?;
    match args.stage {
        Stage::PolicyPrepare(p) => full_qa::policy::prepare(p),
        Stage::PreparePredicates {
            routes,
            output,
            routes_sha256,
        } => full_qa::prepare_routes::predicates(routes, output, routes_sha256),
        Stage::PrepareRoutes {
            output,
            filters_only,
            no_predicate_index,
        } => full_qa::prepare_routes::run(output, filters_only, no_predicate_index),
        Stage::FitAnswers { training, output } => {
            full_qa::policy::walks::fit_answers(training, output)
        }
        Stage::AuditRoots { test, output } => full_qa::policy::walks::steer::audit(test, output),
        Stage::FitSteering(r) => full_qa::policy::walks::steer::train(r),
        Stage::FitSelector(r) => full_qa::policy::walks::selector::train(r),
        Stage::SelectAnswers(r) => full_qa::policy::walks::selector::select(r),
        Stage::PolicyReplay(r) => full_qa::policy::run(*r),
        Stage::TracePrepare(r) => full_qa::policy::walks::prepare_walks(r),
        Stage::TraceRollouts(r) => full_qa::policy::walks::rollouts(r),
        Stage::TransitionContext(r) => full_qa::policy::neighborhood::prepare(r),
        Stage::WalkLearn(r) => full_qa::policy::walks::learn(r),
        Stage::TransitionFit(r) => full_qa::policy::transition::train(r),
        Stage::PolicyFit(f) => full_qa::policy::train(f),
        Stage::FullCoverage { trace_dir, output } => full_qa::coverage::audit(&trace_dir, &output),
        Stage::QuestionCoverage { gold, output } => {
            full_qa::coverage::question_coverage(&gold, &output)
        }
        Stage::Zipper {
            output,
            rules,
            mode,
            query,
            passage,
            rustfs,
        } => full_qa::zipper::run(&output, mode, rules, query, passage, rustfs),
        Stage::FullFilters => filter_build::build(),
        Stage::AnswerCost(t) => full_qa::cost::run(t),
        Stage::FullReplay { output, rustfs } => full_qa::replay(&output, rustfs),
        Stage::FullQa { wait_seconds } => full_qa::run(wait_seconds),
        Stage::AnchorReplay(r) => full_qa::anchors::run(r),
        Stage::AnchorBuild(b) => full_qa::anchors::build(b),
        Stage::FullRank {
            passage,
            question,
            pool,
        } => full_qa::rank(&passage, &question, pool),
        Stage::FullBuild { inputs } => full::build(Path::new("."), &inputs),
        Stage::LiveCandidates { cached_only } => live::candidates(cached_only),
        Stage::ArchivePatterns { traces } => live::archive_patterns(&traces),
        Stage::ArchivePlans { trace, output } => live::archive_plans(&trace, &output),
        Stage::SharedPlans { query_adapter } => semantic::shared(&query_adapter),
        Stage::LiveExecute { trace, output } => live::execute(&trace, &output),
        Stage::GradeLive {
            reference,
            trace,
            output,
        } => qa_metrics::live(&reference, &trace, &output),
        Stage::Plans {
            query_adapter,
            output,
        } => semantic::plans(&query_adapter, &output),
        Stage::GradePlans {
            reference,
            trace,
            output,
        } => qa_metrics::plans(&reference, &trace, &output),
        Stage::Follow {
            query_adapter,
            output,
        } => semantic::follow(&query_adapter, &output),
        Stage::GradeFollow {
            reference,
            trace,
            output,
        } => qa_metrics::follow(&reference, &trace, &output),
        Stage::Neighbors { trace, sources } => neighbors::prepare(&trace, &sources),
        Stage::Isolated {
            passage_adapter,
            query_adapter,
            retain,
        } => semantic::isolated(&passage_adapter, &query_adapter, retain),
        Stage::Expand { sources } => shortlist::expand(&sources),
        Stage::English => qa_metrics::export(),
        Stage::Grade { reference } => qa_metrics::evaluate(&reference),
        Stage::SemanticSeed { passage_adapter } => semantic::seed(&passage_adapter),
        Stage::Search { query_adapter } => semantic::search(&query_adapter),
        Stage::Shortlist { sources } => shortlist::shortlist(&sources),
        Stage::Retrieve => entity::retrieve(),
        Stage::Score => score::report(),
        Stage::Prepare => qald::prepare(),
        Stage::Validate => qald::validate(),
        Stage::Evaluate => qald::evaluate(),
        Stage::Project { passage_adapter } => entity::project(&passage_adapter),
        Stage::Rerank { query_adapter } => entity::rerank(&query_adapter),
        Stage::Filter { sources } => slice::filter(&sources),
        Stage::Reduce => slice::reduce(),
    }
}
