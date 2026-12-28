//! Training and inference run in separate commands. Only grade-live sees gold answers.
#[path = "policy/decisions.rs"]
mod decisions;
#[path = "policy/recall.rs"]
mod recall;
#[path = "policy/transition.rs"]
pub mod transition;
use super::*;
use s3graph::policy::{Demonstration, Policy, Vocabulary, predicate_path};
use serde_json::Value;
use spargebra::SparqlParser;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

#[derive(clap::Args)]
pub struct Fit {
    training: PathBuf,
    output: PathBuf,
    #[arg(long)]
    query: PathBuf,
    #[arg(long)]
    passage: PathBuf,
    #[arg(long, default_value_t = 27)]
    seed: u64,
}

fn key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
pub fn train(options: Fit) -> Result<()> {
    let Fit {
        training,
        output,
        query,
        passage,
        seed,
    } = options;
    let start = Instant::now();
    let source: Value = serde_json::from_reader(BufReader::new(File::open(&training)?))?;
    let heldout: BTreeSet<_> = live::tasks()?.iter().map(|q| key(&q.text)).collect();
    let mut seen = BTreeSet::new();
    let (mut overlap, mut duplicates, mut invalid, mut unsupported) = (0, 0, 0, 0);
    let mut examples = vec![];
    let mut training_ids = vec![];
    let rows = source["questions"]
        .as_array()
        .context("missing questions")?;
    for row in rows {
        let text = row["question"]
            .as_array()
            .context("question")?
            .iter()
            .find(|x| x["language"] == "en")
            .and_then(|x| x["string"].as_str())
            .context("missing English text")?;
        if heldout.contains(&key(text)) {
            overlap += 1;
            continue;
        }
        if !seen.insert(key(text)) {
            duplicates += 1;
            continue;
        }
        let raw = row["query"]["sparql"]
            .as_str()
            .context("missing training query")?;
        let parsed = SparqlParser::new().parse_query(raw).ok().or_else(|| {
            SparqlParser::new()
                .parse_query(&qald::repair(raw).ok()?)
                .ok()
        });
        let Some(q) = parsed else {
            invalid += 1;
            continue;
        };
        let Some(path) = predicate_path(&q) else {
            unsupported += 1;
            continue;
        };
        training_ids.push(row["id"].clone());
        examples.push(Demonstration {
            text: text.to_owned(),
            path,
        });
    }
    let q = LocalModel::open(query)?;
    let p = LocalModel::open(passage)?;
    let (policy, report) = Policy::fit(&examples, &q, &p, seed, 14)?;
    let mut f = File::create_new(&output)?;
    policy.save(&mut f)?;
    f.sync_all()?;
    println!(
        "{}",
        json!({"input":digest(&training)?,"total":rows.len(),"overlap":overlap,"duplicates":duplicates,
        "invalid":invalid,"unsupported":unsupported,"fit":report,"training_ids":training_ids,
        "model":q.model(),"weights":digest(&output)?,"bytes":f.metadata()?.len(),"us":start.elapsed().as_micros()})
    );
    Ok(())
}

use oxrdf::NamedNode;
use s3graph::{
    policy::Ranker,
    tx::projection::Vectors,
    zipper::{Ontology, QuestionFeatures, SearchBudget, SemanticZipper, Source},
};
use std::time::Duration;
#[derive(clap::Args)]
pub struct Prepare {
    output: PathBuf,
    #[arg(long)]
    query: PathBuf,
    #[arg(long)]
    passage: PathBuf,
    #[arg(long)]
    predicates: PathBuf,
}

fn predicates(path: &Path) -> Result<BTreeMap<NamedNode, Option<String>>> {
    let mut result = BTreeMap::new();
    for l in BufReader::new(File::open(path)?).lines() {
        let n: NamedNode = l?.parse()?;
        result.insert(n, None);
    }
    Ok(result)
}
fn encode(encoder: &dyn Embedder, texts: &[String], dest: &Path) -> Result<u128> {
    let mut vectors = BTreeMap::new();
    let t = Instant::now();
    for rows in texts.chunks(64) {
        let inputs: Vec<_> = rows.iter().map(String::as_str).collect();
        let batch = encoder.embed(&inputs)?;
        ensure!(batch.len() == rows.len(), "incomplete batch");
        vectors.extend(rows.iter().cloned().zip(batch));
    }
    let us = t.elapsed().as_micros();
    let v = Vectors {
        model: encoder.model().into(),
        dimensions: encoder.dimensions(),
        vectors,
    };
    let mut file = BufWriter::new(File::create_new(dest)?);
    serde_json::to_writer(&mut file, &v)?;
    file.flush()?;
    Ok(us)
}
pub fn prepare(p: Prepare) -> Result<()> {
    let q = LocalModel::open(p.query)?;
    let r = LocalModel::open(p.passage)?;
    ensure!(
        q.model() == r.model() && q.dimensions() == r.dimensions(),
        "different encoders"
    );
    let texts: Vec<_> = live::tasks()?.into_iter().map(|q| q.text).collect();
    let words: Vec<_> = predicates(&p.predicates)?
        .keys()
        .map(Vocabulary::predicate_text)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    fs::create_dir(&p.output)?;
    let q_us = encode(&q, &texts, &p.output.join("questions.json"))?;
    let p_us = encode(&r, &words, &p.output.join("passages.json"))?;
    fs::copy(p.predicates, p.output.join("predicates.txt"))?;
    println!(
        "{}",
        json!({"model":q.model(),"dimensions":q.dimensions(),"question_us":q_us,"predicate_us":p_us,
        "questions":texts.len(),"unique_labels":words.len()})
    );
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Clone, Copy, clap::ValueEnum)]
pub enum Arm {
    Auto,
    Ranked,
    Zipper,
    Rank,
    Move,
    Both,
    Five,
}
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum Explore {
    Blind,
    Samples,
    History,
    Backtrack,
}
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum Scout {
    Inspect,
    Follow,
}
#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum)]
enum Facts {
    /// Score individual neighbors directly, without a generated answer query.
    Focus,
    /// Score the same facts but aggregate only the highest scoring direction.
    Strongest,
    /// Filter a verified one-hop answer, keeping the planner on unsupported scopes.
    Winner,
    /// Only narrow a complete one-hop result when at least one fact survives.
    Narrow,
    /// Retain the same winner and fallback as narrow, but send the zipper trace.
    Contextual,
}
#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum)]
enum Tools {
    /// Closed action loop with the original question-only fact votes.
    Plain,
    /// Also send the current route, budget, inspected nodes and evidence to each vote.
    Context,
}
#[derive(Clone, Copy, clap::ValueEnum)]
enum Scorer {
    Cosine,
    Model,
    Fusion,
}
#[derive(clap::Args, Clone)]
pub struct Replay {
    /// Learn when to depart from the ordinary planner at cursor boundaries.
    #[arg(long, requires = "predicates", conflicts_with_all=["selector","retain_answers","path_beam","anchor_pool"])]
    steering: Option<PathBuf>,
    /// Choose cursor operations with the frozen neural actor.
    #[arg(long, requires_all=["predicates","learned_agent","neighborhood_vectors"], conflicts_with_all=["steering","selector","retain_answers","path_beam","anchor_pool"])]
    actor_critic: Option<PathBuf>,
    /// S3ATTN01 cursor model. Repeat to use independent Follow and Verify networks.
    #[arg(long, requires_all=["predicates","learned_agent","neighborhood_vectors"], conflicts_with_all=["actor_critic","steering","selector","retain_answers","path_beam","anchor_pool"])]
    transformer: Vec<PathBuf>,
    /// Select from already verified answers at the end of a single walk.
    #[arg(long, requires="predicates", conflicts_with_all=["retain_answers","answer_model"])]
    selector: Option<PathBuf>,
    /// Keep verified rivals and combine them with the retrieval evidence.
    #[arg(long, requires = "predicates")]
    retain_answers: bool,
    /// Width of the continuation beam over distinct RDF foci.
    #[arg(long, requires = "predicates")]
    path_beam: Option<usize>,
    /// Same-snapshot full-rank --pool output. Select up to 32 diverse triples.
    #[arg(long, requires = "predicates")]
    anchor_pool: Option<PathBuf>,
    /// Fitted answer profile. Requires an enabled path policy.
    #[arg(long, requires = "predicates")]
    answer_model: Option<PathBuf>,
    /// Compare all four additions and their combination against an unchanged controller.
    #[arg(long,requires_all=["transition_model","neighborhood_vectors","explore","entity_routes"])]
    walk_suite: Option<PathBuf>,
    #[arg(long, requires = "walk_suite")]
    reverse: bool,
    /// Caller-pinned scratch from prepare-routes (digest supplied independently).
    #[arg(long,requires_all=["routes_sha256","entity_routes"])]
    prepared_routes: Option<PathBuf>,
    #[arg(long, requires = "prepared_routes")]
    routes_sha256: Option<String>,
    /// Override the automatically detected predicate file with an explicitly pinned file.
    #[arg(long,requires_all=["prepared_routes","predicate_sha256"])]
    predicate_index: Option<PathBuf>,
    #[arg(long, requires = "predicate_index")]
    predicate_sha256: Option<String>,
    /// Ignore the prepared predicate directory for a comparison run.
    #[arg(long, requires = "prepared_routes", conflicts_with = "predicate_index")]
    no_predicate_index: bool,
    /// Add centered question / predicate cosine before reading RDF values.
    #[arg(long, requires = "predicates")]
    rank_predicates: bool,
    /// Cumulative physical read cap per directed predicate and focus.
    #[arg(long,requires="predicates",value_parser=clap::value_parser!(u64).range(1..))]
    relation_reads: Option<u64>,
    /// Ablate English rules after frozen retrieval. Keep the question for the models.
    #[arg(long, requires = "predicates")]
    no_question_heuristics: bool,
    /// Restore only complete entity-name matches in the ablation.
    #[arg(long, requires = "no_question_heuristics")]
    exact_mentions: bool,
    /// Route ranked entity IRIs to exact sections using the pinned local mirror.
    #[arg(long, requires = "predicates")]
    entity_routes: bool,
    /// Verify the highest grounded, unambiguous direct proposal first.
    #[arg(long, requires = "predicates")]
    direct_first: bool,
    /// Share section reads between incoming and outgoing inventories.
    #[arg(long, requires = "predicates")]
    batch_expansion: bool,
    /// Stop on a single unambiguous, verified direct answer.
    #[arg(long, requires = "predicates")]
    verified_exit: bool,
    /// Choose a direction or an anchor relation before opening the neighborhood.
    #[arg(long, requires = "explore")]
    choose_first: bool,
    /// Limit exploratory physical reads independently of verification.
    #[arg(long, requires = "predicates")]
    exploration_reads: Option<u64>,
    /// Compare alternative terminal scorers on the same observed RDF paths.
    #[arg(long, requires = "tools", conflicts_with = "final_choice")]
    relation_ranker: Option<Scorer>,
    /// Select a verified answer after the ordinary walk.
    #[arg(long, requires = "tools")]
    final_choice: bool,
    /// Let the model request this many more page probes once.
    #[arg(long, requires = "tools", default_value_t = 0)]
    extra_probes: usize,
    /// Demote fully reviewed one-hop relations with unanimous negative votes.
    #[arg(long, requires = "tools")]
    negative_feedback: bool,
    /// Assert the number of sections on the pinned live graph.
    #[arg(long)]
    require_sections: Option<usize>,
    #[arg(long)]
    max_gets: Option<u64>,
    #[arg(long)]
    max_bytes: Option<u64>,
    #[arg(long, default_value_t = 30)]
    seconds: u64,
    #[arg(long, requires = "explore", conflicts_with = "facts")]
    tools: Option<Tools>,
    #[arg(long, requires = "predicates")]
    facts: Option<Facts>,
    /// Limit concrete triples per question separately from the probe budget.
    #[arg(long, requires = "facts")]
    fact_limit: Option<usize>,
    /// Explicit additional page probes for winner/narrow after the ordinary search.
    #[arg(long, requires = "facts", default_value_t = 0)]
    fact_probes: usize,

    /// Use a binary usefulness decision when the zipper reaches a child.
    #[arg(long, requires = "explore")]
    branch_check: bool,
    #[arg(long, requires = "explore")]
    on_defer: Option<Scout>,
    /// Enable interactive traversal with progressively more observations and actions.
    #[arg(long, requires = "predicates", conflicts_with = "direction_rounds")]
    explore: Option<Explore>,
    #[arg(long, requires = "explore")]
    turns: Option<usize>,
    #[command(flatten)]
    decisions: Box<decisions::Args>,
    /// Resume broad neighborhoods, without building predicate inventories.
    #[arg(long, conflicts_with = "predicates")]
    paging: bool,
    /// Rows per neighborhood page. Legacy mode truncates instead of resuming.
    #[arg(long)]
    fanout: Option<usize>,
    /// Discover both directions before following a predicate.
    #[arg(long)]
    predicates: bool,
    /// Ask the direction model at this many nontrivial foci.
    #[arg(long, requires = "predicates")]
    direction_rounds: Option<usize>,
    weights: PathBuf,
    embeddings: PathBuf,
    output: PathBuf,
    #[arg(long, value_enum)]
    arm: Arm,
    #[arg(long)]
    rustfs: bool,
    /// Override the cumulative uncached neighborhood probe budget for zipper arms only.
    #[arg(long)]
    max_probes: Option<usize>,
    /// Run the question encoder in the measured interval instead of using frozen vectors.
    #[arg(long)]
    live_query: Option<PathBuf>,
    /// Optional earlier beam trace, for a no-I/O diagnostic on the exact same plans.
    #[arg(long)]
    archived: Option<PathBuf>,
}

pub(super) fn load(weights: &Path, embeddings: &Path) -> Result<Ranker> {
    let p = Policy::load(File::open(weights)?)?;
    let vocab = Vocabulary::build(
        &Vectors::load(embeddings.join("passages.json"))?,
        predicates(&embeddings.join("predicates.txt"))?,
    )?;
    vocab.attach(p)
}

fn frozen(path: &Path, learned: Option<(&Ranker, &dyn Embedder)>, file: &mut File) -> Result<()> {
    let mut tasks: BTreeMap<_, _> = live::tasks()?.into_iter().map(|x| (x.id, x.text)).collect();
    for line in BufReader::new(File::open(path)?).lines() {
        let rec: Value = serde_json::from_str(&line?)?;
        if rec["mode"] != "beam" {
            continue;
        }
        let id = rec["id"].as_str().context("ID")?;
        let text = tasks.remove(id).context("unknown or duplicate id")?;
        let plans = rec["plans"].as_array().context("missing plans")?;
        let t = Instant::now();
        let policy = learned
            .map(|(ranker, q)| ranker.question(q, &text))
            .transpose()?;
        let mut best = None;
        for (i, plan) in plans.iter().enumerate() {
            let bonus = if let Some(p) = &policy {
                p.plan(plan["query"].as_str().context("missing query")?)?
            } else {
                0.
            };
            let score = bonus - 0.04 * i as f64;
            if best.is_none_or(|(_, s)| s < score) {
                best = Some((i, score));
            }
        }
        let us = t.elapsed().as_micros();
        let position = best.map(|v| v.0);
        let mut output = json!({"id":id,"mode":"auto","us":us,"position":position,"answers":[]});
        if let Some(i) = position {
            output["query"] = plans[i]["query"].clone();
            output["answers"] = plans[i]["answers"].clone();
        }
        writeln!(file, "{output}")?;
    }
    ensure!(tasks.is_empty(), "incomplete trace");
    Ok(())
}
#[derive(Default)]
struct Shared {
    filters: Option<Arc<Interleaved>>,
    entities: Option<(Arc<s3graph::reader::EntityIndex>, Value)>,
    predicate_sha256: Option<String>,
}
pub fn run(mut r: Replay) -> Result<()> {
    let mut shared = Shared::default();
    let Some(dir) = r.walk_suite.take() else {
        return run_arm(r, &mut shared);
    };
    let mut names = ["base", "context", "memory", "value", "online", "all"];
    if r.reverse {
        names.reverse();
    }
    let fit: Value = serde_json::from_slice(&fs::read(dir.join("fit.json"))?)?;
    ensure!(
        digest(&r.weights)? == fit["path_policy"],
        "different path policy"
    );
    for name in &names {
        if *name != "base" {
            ensure!(
                digest(&dir.join(format!("{name}.json")))? == fit[name]["sha256"],
                "unexpected checkpoint"
            );
        }
    }
    fs::create_dir(&r.output)?;
    let mut log = File::create_new(r.output.join("arms.jsonl"))?;
    let labels = digest(
        r.decisions
            .neighborhood_vectors
            .as_ref()
            .context("vectors")?,
    )?;
    for name in names {
        let mut arm = r.clone();
        arm.output = r.output.join(name);
        arm.decisions.learned_agent = (name != "base").then(|| dir.join(format!("{name}.json")));
        eprintln!("starting {name}");
        let now = Instant::now();
        run_arm(arm, &mut shared)?;
        writeln!(
            log,
            "{}",
            json!({"arm":name,"seconds":now.elapsed().as_secs_f64(),"labels":labels,"rss":resident()})
        )?;
        eprintln!("finished {name} in {:.2}s", now.elapsed().as_secs_f64());
    }
    Ok(())
}
fn run_arm(r: Replay, shared: &mut Shared) -> Result<()> {
    let start = Instant::now();
    let learned = matches!(r.arm, Arm::Ranked | Arm::Rank | Arm::Move | Arm::Both);
    let cursor = matches!(r.arm, Arm::Zipper | Arm::Rank | Arm::Move | Arm::Both);
    ensure!(
        cursor || (r.max_probes.is_none() && r.fanout.is_none()),
        "probe limit requires a zipper"
    );
    ensure!(
        learned || r.live_query.is_none(),
        "live query requires a policy"
    );
    let mut budget = SearchBudget::default();
    ensure!(r.seconds > 0 && r.seconds <= 600, "invalid time budget");
    let limit = Duration::from_secs(r.seconds);
    if let Some(n) = r.max_gets {
        budget.max_gets = n;
    }
    if let Some(n) = r.max_bytes {
        budget.max_bytes = n;
    }
    let routing = s3graph::zipper::Routing {
        direct_first: r.direct_first,
        batch_expansion: r.batch_expansion,
        verified_exit: r.verified_exit,
        choose_first: r.choose_first,
        exploration_reads: r.exploration_reads,
    };
    let use_routing = routing != Default::default()
        || r.entity_routes
        || r.rank_predicates
        || r.relation_reads.is_some();
    ensure!(
        !r.rank_predicates || learned,
        "semantic ranking requires a learned question policy"
    );
    ensure!(
        !r.no_question_heuristics || (cursor && r.facts.is_none() && r.archived.is_none()),
        "question ablation requires a live predicate walk"
    );
    ensure!(
        !use_routing || (cursor && r.predicates && r.facts.is_none() && r.archived.is_none()),
        "routing requires a live predicate walk"
    );
    let opts = s3graph::zipper::Deliberation {
        final_choice: r.final_choice,
        relation_ranker: r.relation_ranker.map(|s| {
            use s3graph::zipper::RelationRanker;
            match s {
                Scorer::Cosine => RelationRanker::Cosine,
                Scorer::Model => RelationRanker::Model,
                Scorer::Fusion => RelationRanker::Fusion,
            }
        }),
        extra_probes: r.extra_probes,
        negative_feedback: r.negative_feedback,
    };
    if let Some(n) = r.max_probes {
        budget.max_probes = n;
    }
    if let Some(n) = r.fanout {
        budget.fanout = n;
    }
    let ranker = learned
        .then(|| load(&r.weights, &r.embeddings))
        .transpose()?;
    let q: Option<Box<dyn Embedder>> = if !learned {
        None
    } else if let Some(path) = r.live_query {
        Some(Box::new(LocalModel::open(path)?))
    } else {
        Some(Box::new(Vectors::load(
            r.embeddings.join("questions.json"),
        )?))
    };
    fs::create_dir(&r.output)?;
    let mut out = File::create_new(r.output.join("rows.jsonl"))?;
    let decisions = r.decisions.open(&r.output, cursor, ranker.as_ref())?;
    ensure!(
        cursor || !(r.paging || r.predicates),
        "walking requires a zipper"
    );
    ensure!(
        !r.paging || decisions.is_none(),
        "paging control does not use a model"
    );
    ensure!(
        r.direction_rounds.is_none() || decisions.is_some(),
        "direction rounds require a model"
    );
    if r.facts.is_some() {
        ensure!(
            decisions.is_some()
                && !r.paging
                && r.fact_limit != Some(0)
                && (r.facts != Some(Facts::Contextual) || r.explore.is_some())
                && r.direction_rounds.is_none()
                && (r.fact_probes == 0
                    || matches!(
                        r.facts,
                        Some(Facts::Winner | Facts::Narrow | Facts::Contextual)
                    ))
                && !decisions.as_ref().is_some_and(|d| d.compact_prompt)
                && (matches!(
                    r.facts,
                    Some(Facts::Winner | Facts::Narrow | Facts::Contextual)
                ) || r.explore.is_none()),
            "invalid fact scoring configuration"
        );
    }
    if r.tools.is_some() {
        ensure!(
            matches!(r.explore, Some(Explore::Backtrack)),
            "tools require backtrack exploration"
        );
    }
    if r.explore.is_some() {
        ensure!(
            decisions.as_ref().is_some_and(|p| p.options.rank
                && p.options.navigate
                && !p.options.assess
                && !p.compact_prompt),
            "exploration requires a choice-only decision provider with the default prompt and both uses"
        );
    }
    if let Some(path) = r.archived {
        ensure!(
            matches!(r.arm, Arm::Ranked | Arm::Auto) && !r.rustfs,
            "archived plans require auto or ranked mode without storage"
        );
        return frozen(&path, ranker.as_ref().zip(q.as_deref()), &mut out);
    }
    let anchor: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let hash = digest(Path::new(INPUT))?;
    let schema = schema()?;
    let ontology = Ontology::new(&schema);
    let hints = r
        .tools
        .map(|_| s3graph::zipper::Shapes::from_ranges(&schema));
    let mut rd = reader(&anchor, r.rustfs)?;
    let sections = (0..rd.catalog.segment_count())
        .map(|i| rd.catalog.sections(i).len())
        .sum::<usize>();
    ensure!(
        r.require_sections.is_none_or(|n| n == sections),
        "unexpected section count {sections}"
    );
    let prepared = shared.filters.is_some();
    if shared.filters.is_none() {
        shared.filters = Some(if let Some(routes) = &r.prepared_routes {
            let parent = routes.parent().context("missing prepared directory")?;
            let (bank, report) = ready_ibf::cached(&rd, &anchor, parent)?;
            eprintln!("IBF {report}");
            bank
        } else {
            zipper::bank(&rd, &anchor)?
        });
    }
    let bank = shared.filters.as_ref().context("missing IBF")?;
    rd.set_interleaved(Some(bank.clone()))?;
    let mut entity = None;
    if r.entity_routes {
        if shared.entities.is_none() {
            shared.entities = Some(if let Some(path) = &r.prepared_routes {
                let sha = hex::decode(r.routes_sha256.as_ref().context("need digest")?)?
                    .try_into()
                    .ok()
                    .context("route digest length")?;
                ensure!(fs::metadata(path)?.len() <= 512 << 20, "oversized routes");
                let bytes = fs::read(path)?;
                let mut idx =
                    s3graph::reader::EntityIndex::from_prepared(&rd, &bytes, sha, 512 << 20)?;
                let inventory = if let Some(file) = &r.predicate_index {
                    Some((
                        file.clone(),
                        r.predicate_sha256
                            .clone()
                            .context("missing predicate digest")?,
                    ))
                } else if r.predicates && !r.no_predicate_index {
                    prepare_routes::cached_predicates(path, &hex::encode(sha), &anchor)?
                } else {
                    None
                };
                if let Some((file, hash)) = inventory {
                    let pin = hex::decode(&hash)?
                        .try_into()
                        .ok()
                        .context("predicate digest length")?;
                    ensure!(
                        fs::metadata(&file)?.len() <= 512 << 20,
                        "oversized predicate directory"
                    );
                    idx.attach_predicates(
                        fs::read(file)?.into(),
                        pin,
                        (512usize << 20).saturating_sub(idx.bytes()),
                    )?;
                    shared.predicate_sha256 = Some(hash);
                }
                let info = json!({"prepared":hex::encode(sha),"terms":idx.terms(),"postings":idx.postings(),"retained_bytes":idx.bytes()});
                (Arc::new(idx), info)
            } else {
                cost::build_routes(&anchor, &hash, bank, None)?
            });
        }
        let (index, info) = shared.entities.as_ref().context("missing directory")?;
        rd.set_entity_index(Some(index.clone()))?;
        entity = Some(info.clone());
    }
    rd.set_answer_expansion(true, true);
    let steering = r
        .steering
        .as_ref()
        .map(|path| s3graph::policy::steering::Model::load(File::open(path)?))
        .transpose()?;
    let neural = r
        .actor_critic
        .as_ref()
        .map(|path| s3graph::policy::steering::neural::ActorCritic::load(File::open(path)?))
        .transpose()?;
    use s3graph::policy::steering::attention::{Controller, Transformer};
    ensure!(
        r.transformer.len() <= 2,
        "expected at most two action networks"
    );
    let attention = if r.transformer.is_empty() {
        None
    } else {
        Some(Controller::new(
            r.transformer
                .iter()
                .map(|p| Transformer::load(File::open(p)?))
                .collect::<Result<_>>()?,
        )?)
    };
    let selection = neural.is_some()
        || attention.is_some()
        || r.steering.is_some()
        || r.selector.is_some()
        || r.retain_answers
        || r.path_beam.is_some()
        || r.anchor_pool.is_some()
        || r.answer_model.is_some();
    ensure!(
        !selection || (cursor && r.facts.is_none() && opts == Default::default()),
        "recall arms require an autonomous predicate walk without other terminal policies"
    );
    let model = r
        .answer_model
        .as_ref()
        .map(|path| s3graph::policy::answer::AnswerModel::load(File::open(path)?))
        .transpose()?;
    let mut pool = r.anchor_pool.as_ref().map(recall::Pool::open).transpose()?;
    let selector = r
        .selector
        .as_ref()
        .map(|p| walks::selector::open(p, &r.weights, &r.embeddings))
        .transpose()?;
    let mut setup = json!({"rank_predicates":r.rank_predicates,"predicate_sha256":shared.predicate_sha256,"relation_reads":r.relation_reads,"shared_setup":prepared,"extension":decisions.as_ref().and_then(|p|p.extension()),"exact_mentions":r.exact_mentions,"question_heuristics":!r.no_question_heuristics,"routing":routing,"entity":entity,"deliberation":opts,"sections":sections,"max_gets":budget.max_gets,"max_bytes":budget.max_bytes,"seconds":r.seconds,"tools":r.tools.map(|t|format!("{t:?}")),"facts":r.facts.map(|s|format!("{s:?}")),"fact_limit":r.fact_limit,"fact_probes":r.fact_probes,"branch_check":r.branch_check,"on_defer":r.on_defer.map(|m|format!("{m:?}")),"explore":r.explore.map(|m|format!("{m:?}")),"turns":r.turns,"fanout":budget.fanout,"paging":r.paging,"predicates":r.predicates,"rounds":r.direction_rounds,"decisions":decisions.as_ref().map(|p|json!({"live":p.live(),"model":p.model(),"options":p.options,"compact_prompt":p.compact_prompt})),"arm":format!("{:?}",r.arm),"us":start.elapsed().as_micros(),"weights":digest(&r.weights)?,
        "seeds":digest(Path::new(OUTPUT))?,"catalog":anchor.sha256,"frontier":hash,"rustfs":r.rustfs,
        "io":rd.metrics(),"max_probes":cursor.then_some(budget.max_probes),"policy_vector_bytes":ranker.as_ref().map(Ranker::vector_bytes)});
    if selection {
        setup["recall"] = json!({"retain":r.retain_answers,"beam":r.path_beam,"pool":r.anchor_pool.as_deref().map(digest).transpose()?,"answer_model":r.answer_model.as_deref().map(digest).transpose()?});
        if attention.is_some() {
            setup["recall"]["transformers"] = json!(
                r.transformer
                    .iter()
                    .map(|p| digest(p))
                    .collect::<Result<Vec<_>>>()?
            );
        }
        if let Some(path) = r.steering.as_ref().or(r.actor_critic.as_ref()) {
            setup["recall"]["steering"] = json!(digest(path)?);
        }
        if let Some((_, _, receipt)) = &selector {
            setup["recall"]["selector"] = receipt["selector"].clone();
        }
    }
    fs::write(
        r.output.join("setup.json"),
        serde_json::to_vec_pretty(&setup)?,
    )?;
    for_rank(&anchor, &hash, |_, task, rank, frontier, hits| {
        rd.replay();
        let now = Instant::now();
        let wide = pool.as_mut().map(|p| p.next(rank, frontier)).transpose()?;
        let hits = wide.as_deref().unwrap_or(hits);
        let bound = ranker
            .as_ref()
            .zip(q.as_deref())
            .map(|(m, q)| {
                ensure!(rank.model == q.model(), "inconsistent anchor model");
                m.question(q, &task.text)
            })
            .transpose()?;
        let decisions = decisions
            .as_ref()
            .map(|p| p.bind(bound.as_ref()))
            .transpose()?;
        let encoder_us = now.elapsed().as_micros();
        let mut item = json!({"mode":"auto","id":task.id,"answers":[],"prepare_us":encoder_us});
        match r.arm {
            Arm::Auto | Arm::Ranked | Arm::Five => {
                let mut metrics = VectorMetrics::default();
                let take = if r.arm == Arm::Five { 5 } else { 1 };
                let plans = rd.rank_answer_plans(
                    &task.text,
                    hits,
                    &schema,
                    take,
                    bound.as_ref(),
                    &mut metrics,
                )?;
                item["us"] = json!(now.elapsed().as_micros());
                item["metrics"] = json!(metrics);
                if let Some(p) = plans.first() {
                    item["query"] = json!(p.sparql);
                    item["answers"] = json!(
                        p.answers
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                    );
                }
                if r.arm == Arm::Five {
                    item["plans"] = json!(
                        plans
                            .iter()
                            .map(|p| json!({"query":p.sparql,"score":p.score,
                        "answers":p.answers.iter().map(ToString::to_string).collect::<Vec<_>>()}))
                            .collect::<Vec<_>>()
                    );
                }
            }
            _ => {
                let features = if r.exact_mentions {
                    QuestionFeatures::ExactNames
                } else if r.no_question_heuristics {
                    QuestionFeatures::None
                } else {
                    QuestionFeatures::English
                };
                let mut z = SemanticZipper::new_with_features(
                    &task.text,
                    &schema,
                    hits,
                    vec![Source::local(&rd, GRAPH)?],
                    budget,
                    features,
                )?
                .autonomous(&ontology)?;
                if let Some(b) = bound.as_ref() {
                    z = z.with_policy(
                        b,
                        matches!(r.arm, Arm::Rank | Arm::Both),
                        matches!(r.arm, Arm::Move | Arm::Both),
                    )?;
                }
                if r.paging {
                    z = z.with_paging()?;
                }
                if r.predicates {
                    z = z.with_predicates()?;
                }
                let direct = matches!(r.facts, Some(Facts::Focus | Facts::Strongest));
                if !direct {
                    if let Some(provider) = &decisions {
                        if let Some(mode) = r.explore {
                            z = z.with_exploration(
                                provider,
                                s3graph::zipper::Exploration {
                                    turns: r.turns.unwrap_or(4),
                                    branch_check: r.branch_check,
                                    on_defer: match r.on_defer {
                                        Some(Scout::Inspect) => s3graph::zipper::OnDefer::Inspect,
                                        Some(Scout::Follow) => s3graph::zipper::OnDefer::Follow,
                                        None => s3graph::zipper::OnDefer::Resume,
                                    },
                                    show_samples: !matches!(mode, Explore::Blind),
                                    history: matches!(mode, Explore::History | Explore::Backtrack),
                                    backtrack: matches!(mode, Explore::Backtrack),
                                },
                            )?;
                            if let Some(mode) = r.tools {
                                z = z.with_fact_tools(
                                    provider,
                                    hints.as_ref(),
                                    mode == Tools::Context,
                                )?;
                            }
                        } else if r.predicates {
                            ensure!(
                                !provider.options.assess && provider.options.navigate,
                                "predicate decisions use --choice-only with navigation or both"
                            );
                            z = z.with_direction_model(
                                provider,
                                r.direction_rounds.unwrap_or(2),
                                provider.options.rank,
                            )?;
                        } else {
                            z = z.with_decisions(provider, provider.options)?;
                        }
                    }
                    if use_routing {
                        z = z
                            .with_routing(routing)?
                            .with_predicate_options(r.rank_predicates, r.relation_reads)?;
                    }
                    if let Some(width) = r.path_beam {
                        z = z.with_path_beam(width)?;
                    }
                    if r.retain_answers || model.is_some() {
                        z = z.with_answer_selection(r.retain_answers, model.as_ref())?;
                    }
                    if let Some(driver) = &attention {
                        z = z.with_steering(driver)?;
                    }
                    if let Some(driver) = &neural {
                        z = z.with_steering(driver)?;
                    }
                    if let Some(driver) = &steering {
                        z = z.with_steering(driver)?;
                    }
                    if selector.is_some() {
                        z = z.with_verified_alternatives()?;
                    }
                    let remaining = limit.saturating_sub(now.elapsed());
                    let progress = if opts != Default::default() {
                        let (progress, trace) = z.deliberate(remaining, opts)?;
                        item["deliberation"] = json!(trace);
                        progress
                    } else {
                        z.think(remaining)?
                    };
                    item["us"] = json!(now.elapsed().as_micros());
                    if steering.is_some() || neural.is_some() || attention.is_some() {
                        item["steering"] = json!(z.steering_trace());
                    }
                    item["decision"] = json!(z.decision_stats());
                    if r.explore.is_some() {
                        item["exploration"] = json!(z.exploration_trace());
                    }
                    if selection {
                        item["anchors"] = json!(hits.len());
                        item["recall"] = json!(z.recall_trace());
                    }
                    item["directions"] = json!(z.direction_stats());
                    item["navigation"] = json!(z.navigation());
                    item["cost"] = json!(progress.cost);
                    item["stop"] = json!(progress.stop);
                    if let Some(a) = progress.best {
                        item["query"] = json!(a.sparql);
                        item["answers"] =
                            json!(a.values.iter().map(ToString::to_string).collect::<Vec<_>>());
                    }
                }
                if r.tools.is_some() {
                    let reviewed = z.reviewed_values();
                    item["review_used"] = json!(reviewed.is_some());
                    if let Some(values) = reviewed {
                        item["candidate_query"] = item["query"].take();
                        item["answers"] =
                            json!(values.iter().map(ToString::to_string).collect::<Vec<_>>());
                    }
                    item["us"] = json!(now.elapsed().as_micros());
                }
                if let Some((selector, profile, _)) = &selector {
                    let start = Instant::now();
                    let alternative = z.select_verified(selector, profile)?;
                    item["select_us"] = json!(start.elapsed().as_micros());
                    item["selected_alternative"] = json!(alternative.is_some());
                    if let Some(answer) = alternative {
                        item["query"] = json!(answer.sparql);
                        item["answers"] = json!(
                            answer
                                .values
                                .iter()
                                .map(ToString::to_string)
                                .collect::<Vec<_>>()
                        );
                        item["candidate_query"] = Value::Null;
                        item["review_used"] = json!(false);
                    }
                    item["us"] = json!(now.elapsed().as_micros());
                }
                if let Some(scope) = r.facts {
                    use s3graph::zipper::{FactOptions, FactScope};
                    if r.fact_probes != 0 {
                        z.grant_probes(r.fact_probes)?;
                    }
                    let options = FactOptions {
                        limit: r.fact_limit.unwrap_or(usize::MAX),
                        ..Default::default()
                    };
                    let facts = z.select_facts(
                        match scope {
                            Facts::Focus | Facts::Strongest => FactScope::Focus,
                            Facts::Winner | Facts::Narrow => FactScope::Winner,
                            Facts::Contextual => FactScope::ContextualWinner,
                        },
                        decisions.as_ref().context("missing fact provider")?,
                        options,
                        Duration::from_secs(30).saturating_sub(now.elapsed()),
                    )?;
                    let mut used = false;
                    if let Some(f) = &facts {
                        if direct
                            || (f.complete()
                                && (!matches!(scope, Facts::Narrow | Facts::Contextual)
                                    || f.votes.iter().any(|v| v.accepted)))
                        {
                            let values = if scope == Facts::Strongest {
                                item["selected_direction"] = json!(f.strongest_direction());
                                f.strongest_values()
                            } else {
                                f.values()
                            };
                            item["answers"] =
                                json!(values.iter().map(ToString::to_string).collect::<Vec<_>>());
                            used = true;
                            if let Some(q) = item.get_mut("query") {
                                let q = q.take();
                                item["candidate_query"] = q;
                            }
                        }
                        item["cost"] = json!(f.cost);
                        item["fact_complete"] = json!(f.complete());
                        item["fact_stop"] = json!(f.stop);
                        if direct {
                            item["stop"] = json!(f.stop);
                        }
                    }
                    item["us"] = json!(now.elapsed().as_micros());
                    item["facts"] = json!(facts);
                    item["fact_used"] = json!(used);
                }
            }
        }
        if let Some(c) = decisions
            .as_ref()
            .map(|p| p.counters())
            .transpose()?
            .flatten()
        {
            item["learned"] = json!(c);
        }
        if r.prepared_routes.is_some() {
            item["rss"] = json!(resident());
        }
        item["io"] = json!(rd.metrics());
        writeln!(out, "{item}")?;
        Ok(())
    })?;
    if let Some(p) = &mut pool {
        p.finish()?;
    }
    out.sync_all()?;
    fs::write(r.output.join("complete"), "ok\n")?;
    Ok(())
}

#[path = "policy/walks.rs"]
pub mod walks;

#[path = "policy/neighborhood.rs"]
pub mod neighborhood;
