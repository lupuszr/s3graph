//! Offline only. Build an independent training graph from actual DBpedia rows.
//! Gold queries give starting entities, never predicate filters or fake RDF.
use super::*;
#[path = "continuations.rs"]
mod continuations;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[derive(clap::Args)]
pub struct PrepareWalks {
    training: PathBuf,
    objects: PathBuf,
    literals: PathBuf,
    query: PathBuf,
}
#[derive(Serialize, Deserialize)]
struct Task {
    id: String,
    text: String,
    root: String,
    valid: bool,
    gold: BTreeSet<String>,
}
fn tasks(training: &Path) -> Result<Vec<Task>> {
    ensure!(
        digest(training)? == "1f85913e6d62a0a55d52b6b70ccb3e828aeaa5e79cd888d270d2a251417bdb9c",
        "expected original QALD-9 train"
    );
    let heldout: BTreeSet<_> = live::tasks()?.iter().map(|q| key(&q.text)).collect();
    let mut seen = BTreeSet::new();
    let source: Value = serde_json::from_reader(BufReader::new(File::open(training)?))?;
    let entity = regex::Regex::new(r"<http://dbpedia\.org/resource/[^>]+>")?;
    let mut result = vec![];
    for row in source["questions"].as_array().context("questions")? {
        let text = row["question"]
            .as_array()
            .context("languages")?
            .iter()
            .find(|q| q["language"] == "en")
            .and_then(|v| v["string"].as_str())
            .context("English")?
            .trim();
        if heldout.contains(&key(text)) || !seen.insert(key(text)) {
            continue;
        }
        let raw = row["query"]["sparql"].as_str().context("query")?;
        let Some(parsed) = SparqlParser::new().parse_query(raw).ok().or_else(|| {
            SparqlParser::new()
                .parse_query(&qald::repair(raw).ok()?)
                .ok()
        }) else {
            continue;
        };
        let Some(iri) = entity
            .find(&parsed.to_string())
            .map(|m| m.as_str().to_owned())
        else {
            continue;
        };
        let Ok(gold) = qald::expected(&row["answers"][0]) else {
            continue;
        };
        if gold.is_empty() {
            continue;
        }
        let hash = Sha256::digest(key(&iri));
        let valid = u32::from_be_bytes(hash[..4].try_into()?).is_multiple_of(5);
        result.push(Task {
            id: row["id"].as_str().context("id")?.into(),
            text: text.into(),
            root: iri,
            valid,
            gold,
        });
    }
    Ok(result)
}
#[derive(Default)]
struct Neighborhood {
    outgoing: usize,
    incoming: usize,
    seed: Option<Fact>,
    neighbors: BTreeSet<String>,
}
impl Neighborhood {
    fn visit(&mut self, f: [&str; 3], inverse: bool, limit: usize) -> bool {
        let n = if inverse {
            &mut self.incoming
        } else {
            &mut self.outgoing
        };
        if *n >= limit {
            return false;
        }
        *n += 1;
        if self.seed.is_none() || (!inverse && self.outgoing == 1) {
            self.seed = Some(f.map(str::to_owned))
        }
        let other = if inverse { f[0] } else { f[2] };
        if self.neighbors.len() < 8 && other.starts_with('<') {
            self.neighbors.insert(other.into());
        }
        true
    }
}
fn collect(
    path: &Path,
    map: &mut HashMap<String, Neighborhood>,
    limit: usize,
    output: &mut impl Write,
) -> Result<()> {
    scan(path.to_str().context("input path")?, |s, p, o| {
        let f = [s, p, o];
        let a = map.get_mut(s).is_some_and(|x| x.visit(f, false, limit));
        let b = map.get_mut(o).is_some_and(|x| x.visit(f, true, limit));
        if a || b {
            writeln!(output, "{s} {p} {o} .")?;
        }
        Ok(())
    })
}
pub fn prepare_walks(r: PrepareWalks) -> Result<()> {
    let tasks = tasks(&r.training)?;
    let mut map: HashMap<String, Neighborhood> = tasks
        .iter()
        .map(|q| (q.root.clone(), Neighborhood::default()))
        .collect();
    eprintln!(
        "{} rows, {} distinct starting entities",
        tasks.len(),
        map.len()
    );
    let mut file = BufWriter::new(File::create_new("training.nt")?);
    collect(&r.objects, &mut map, 192, &mut file)?;
    let mut adjacent: HashMap<String, Neighborhood> = map
        .values()
        .flat_map(|x| x.neighbors.iter())
        .filter(|n| !map.contains_key(*n))
        .map(|n| (n.clone(), Neighborhood::default()))
        .collect();
    collect(&r.objects, &mut adjacent, 16, &mut file)?;
    // Give literals their own outgoing allowance. Prefer the first literal
    // as a seed when present so the other endpoint is not another entity.
    for n in map.values_mut() {
        n.outgoing = 0;
    }
    collect(&r.literals, &mut map, 128, &mut file)?;
    file.flush()?;
    let tmp = tempfile::tempdir_in(".")?;
    let dir = tmp.path().join("rdf");
    s3graph::prepare::prepare(Path::new("training.nt"), &dir, "train")?;
    let sizes = s3graph::writer::from_prepared(
        [(dir.as_path(), GRAPH)],
        Path::new("data"),
        Default::default(),
    )?;
    let included: Vec<_> = tasks
        .iter()
        .filter_map(|q| Some((q, map[&q.root].seed.as_ref()?)))
        .collect();
    let texts: Vec<_> = included.iter().map(|(q, _)| q.text.clone()).collect();
    encode(
        &LocalModel::open(r.query)?,
        &texts,
        Path::new("questions.json"),
    )?;
    let manifest = json!({
        "training": digest(&r.training)?,
        "objects": digest(&r.objects)?,
        "literals": digest(&r.literals)?,
        "slice": digest(Path::new("training.nt"))?,
        "index": digest(Path::new("data/catalog.z"))?,
        "encoded": digest(Path::new("questions.json"))?,
        "eligible": tasks.len(), "covered": included.len(),
        "roots": map.len(), "neighbors": adjacent.len(), "triples": sizes.triples
    });
    fs::write("walks.json", serde_json::to_vec(&included)?)?;
    fs::write("inputs.json", serde_json::to_vec_pretty(&manifest)?)?;
    println!("{manifest}");
    Ok(())
}

use s3graph::zipper::{
    Exploration, OnDefer, Shapes, Stop,
    decision::{Decision, DecisionModel, FactModel, FactRequest, Request},
};
use std::sync::Mutex;

#[derive(clap::Args)]
pub struct Rollouts {
    /// Take one alternative and let the loopback 17M policy finish the walk.
    #[arg(long = "bekko-17m")]
    bekko: Option<std::net::SocketAddr>,
    weights: PathBuf,
    embeddings: PathBuf,
    output: PathBuf,
}
// The driver sees only the menu and the script. Each run starts from scratch.
// A missing action delegates to the normal planner, including the first peek.
struct Driver<'a> {
    script: &'a [usize],
    omit: Option<usize>,
    steps: Mutex<Vec<Request>>,
    votes: Mutex<Vec<FactRequest>>,
}
impl DecisionModel for Driver<'_> {
    fn decide(&self, r: &Request, _: Duration) -> Result<Decision> {
        let mut steps = self.steps.lock().unwrap();
        let mut probabilities = vec![0.; r.paths.len()];
        let mut abstain = 1.;
        if let Some(i) = self.script.get(steps.len()) {
            *probabilities.get_mut(*i).context("invalid script")? = 1.;
            abstain = 0.;
        }
        steps.push(r.clone());
        Ok(Decision::Choice {
            probabilities,
            abstain,
        })
    }
}
impl FactModel for Driver<'_> {
    fn score(&self, r: &FactRequest, _: Duration) -> Result<Vec<f64>> {
        let mut v = self.votes.lock().unwrap();
        ensure!(v.is_empty(), "only one review per training walk");
        v.push(r.clone());
        Ok((0..r.facts.len())
            .map(|i| if self.omit == Some(i) { 0. } else { 1. })
            .collect())
    }
}
struct Outcome {
    steps: Vec<Request>,
    facts: Option<FactRequest>,
    score: f64,
    review: bool,
    trace: Value,
}
fn indices(q: &Request, prefix: &str) -> impl Iterator<Item = usize> {
    q.paths
        .iter()
        .enumerate()
        .filter_map(move |(i, p)| p.starts_with(prefix).then_some(i))
}
fn probes(mut run: impl FnMut(&[usize], Option<usize>) -> Result<Outcome>) -> Result<Value> {
    let mut runs = vec![];
    let mut simulate = |script: &[usize], omit: Option<usize>| -> Result<Outcome> {
        let mut r = run(script, omit)?;
        runs.push(r.trace.take());
        Ok(r)
    };
    let baseline = simulate(&[], None)?;
    let mut menus = vec![];
    let mut binary = vec![];
    // One deferred run per prefix gives its actual continuation menu.
    let mut queue = vec![(Vec::new(), baseline)];
    while let Some((prefix, state)) = queue.pop() {
        let Some(q) = state.steps.get(prefix.len()) else {
            continue;
        };
        // The first entry is the result of delegation from this prefix.
        let mut outcomes = vec![(None, state.score)];
        let mut alternatives = vec![];
        if state.facts.is_some() {
            alternatives.extend(indices(q, "Finish via ").take(1));
        } else {
            alternatives.extend(
                indices(q, "Inspect -")
                    .chain(indices(q, "Inspect <"))
                    .take(if prefix.is_empty() { 4 } else { 2 }),
            );
            if prefix.is_empty() {
                alternatives.extend(indices(q, "Follow ").take(1));
                alternatives.extend(indices(q, "Explore relations of ").take(1));
            } else if prefix.len() == 1 {
                alternatives.extend(indices(q, "Back to ").take(1));
            }
        }
        for i in alternatives {
            let mut next = prefix.clone();
            next.push(i);
            let other = simulate(&next, None)?;
            ensure!(other.steps.get(prefix.len()) == Some(q), "divergent prefix");
            outcomes.push((Some(i), other.score));
            if let Some(f) = &state.facts {
                // Re-run the identical inspect path with one vote flipped.
                // If this removes the Finish option the controller defers.
                if !other.review {
                    continue;
                }
                for j in 0..f.facts.len() {
                    let omitted = simulate(&prefix, Some(j))?;
                    ensure!(
                        serde_json::to_vec(&omitted.facts)? == serde_json::to_vec(f)?,
                        "divergent review"
                    );
                    let alt = if let Some(k) = omitted
                        .steps
                        .get(prefix.len())
                        .and_then(|x| indices(x, "Finish via ").next())
                    {
                        let mut modified = prefix.clone();
                        modified.push(k);
                        simulate(&modified, Some(j))?
                    } else {
                        omitted
                    };
                    if other.score != alt.score {
                        binary.push(
                            json!({"input":f,"index":j,"include":other.score,"omit":alt.score}),
                        );
                    }
                }
            } else if next.len() < 4 {
                queue.push((next, other));
            }
        }
        if outcomes.len() > 1 {
            menus.push(json!({"input":q,"prefix":prefix,"outcomes":outcomes}));
        }
    }
    Ok(json!({"runs":runs,"menus":menus,"binary":binary}))
}

pub fn rollouts(r: Rollouts) -> Result<()> {
    let items: Vec<(Task, Fact)> = serde_json::from_slice(&fs::read("walks.json")?)?;
    let schema = schema()?;
    let ontology = Ontology::new(&schema);
    let shapes = Shapes::from_ranges(&schema);
    let ranker = load(&r.weights, &r.embeddings)?;
    let e5 = Vectors::load("questions.json")?;
    let pin: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let mut rd = reader(&pin, false)?;
    rd.set_answer_expansion(true, true);
    let model = r
        .bekko
        .map(|addr| s3graph::zipper::decision::SystemOne::new(addr, "bekko-v0:17m"))
        .transpose()?;
    let mut out = BufWriter::new(File::create_new(r.output)?);
    let mut total = 0;
    for (n, (task, seed)) in items.iter().enumerate() {
        let hit = Hit {
            graph: GRAPH.into(),
            iri: task.root.clone(),
            score: 1.,
            cosine: 1.,
            context: TripleContext {
                statement: statement(seed)?,
                text: String::new(),
                dependencies: vec![],
            },
        };
        let bound = ranker.question(&e5, &task.text)?;
        let mut execute = |actor: &dyn DecisionModel,
                           voter: &dyn FactModel|
         -> Result<(f64, bool, Value)> {
            rd.replay();
            let mut z = SemanticZipper::new(
                &task.text,
                &schema,
                std::slice::from_ref(&hit),
                vec![Source::local(&rd, GRAPH)?],
                SearchBudget {
                    max_probes: 64,
                    ..Default::default()
                },
            )?
            .autonomous(&ontology)?
            .with_policy(&bound, true, false)?
            .with_predicates()?
            .with_exploration(
                actor,
                Exploration {
                    on_defer: OnDefer::Inspect,
                    ..Default::default()
                },
            )?
            .with_fact_tools(voter, Some(&shapes), false)?;
            let progress = z.think(Duration::from_secs(30))?;
            ensure!(
                matches!(progress.stop, Stop::Drained | Stop::Probes),
                "interrupted walk {:?}",
                progress.stop
            );
            let reviewed = z.reviewed_values();
            let review = reviewed.is_some();
            let values = reviewed
                .as_ref()
                .or_else(|| progress.best.as_ref().map(|a| &a.values));
            let query = if review {
                None
            } else {
                progress.best.as_ref().and_then(|a| a.sparql.as_deref())
            };
            let terms: Vec<_> = values
                .into_iter()
                .flatten()
                .map(ToString::to_string)
                .collect();
            let predicted = qa_metrics::answers_from_plan(&json!({"answers":terms,"query":query}))?;
            let result = qa_metrics::grade_set(&predicted, &task.gold);
            let score = result["f1"].as_f64().context("invalid F1")?;
            let trace = json!({
                "f1": score, "exact": result["exact"], "size": terms.len(), "review": review,
                "moves": z.exploration_trace(), "probes": progress.cost.probes
            });
            Ok((score, review, trace))
        };
        let mut v = if let Some(provider) = &model {
            continuations::collect(provider, |actor, voter| Ok(execute(actor, voter)?.2))
        } else {
            probes(|script, omit| {
                let driver = Driver {
                    script,
                    omit,
                    steps: Default::default(),
                    votes: Default::default(),
                };
                let (score, review, mut trace) = execute(&driver, &driver)?;
                trace["script"] = json!(script);
                trace["omit"] = json!(omit);
                Ok(Outcome {
                    steps: driver.steps.into_inner().unwrap(),
                    facts: driver.votes.into_inner().unwrap().pop(),
                    score,
                    review,
                    trace,
                })
            })
        }
        .with_context(|| format!("training item {}", task.id))?;
        total += v["runs"].as_array().context("missing rollout log")?.len();
        v["id"] = json!(task.id);
        v["valid"] = json!(task.valid);
        v["gold_size"] = json!(task.gold.len());
        writeln!(out, "{v}")?;
        if n % 20 == 0 {
            out.flush()?;
            eprintln!("{} questions, {total} walks", n + 1);
        }
    }
    out.flush()?;
    println!("{} questions, {total} walks", items.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directions_have_independent_allowances() {
        let mut n = Neighborhood::default();
        let edge = ["<urn:s>", "<urn:p>", "<urn:o>"];
        assert!(n.visit(edge, true, 1));
        assert!(!n.visit(edge, true, 1));
        assert!(n.visit(edge, false, 1));
        assert!(!n.visit(edge, false, 1));
        assert_eq!(n.neighbors.len(), 2);
    }

    #[test]
    fn a_losing_move_cannot_supply_a_fact_label() -> Result<()> {
        let mut count = 0;
        let rows = probes(|script, omit| {
            count += 1;
            ensure!(omit.is_none());
            let mut steps = vec![Request {
                question: "Which?".into(),
                paths: vec!["Inspect -[r]-> value".into(), "Follow A".into()],
                check: None,
                context: None,
            }];
            let facts = script.starts_with(&[0]).then(|| FactRequest {
                question: "Which?".into(),
                focus: "A".into(),
                facts: vec!["sample".into()],
                context: None,
            });
            if facts.is_some() {
                steps.push(Request {
                    question: "Which?".into(),
                    paths: vec!["Finish via R".into(), "Discard".into()],
                    check: None,
                    context: None,
                });
            }
            Ok(Outcome {
                steps,
                facts,
                score: 0.,
                review: false,
                trace: json!({"script":script}),
            })
        })?;
        assert_eq!(count, 4);
        assert_eq!(rows["runs"].as_array().unwrap().len(), 4);
        assert_eq!(rows["binary"], json!([]));
        Ok(())
    }
}

#[path = "learn.rs"]
mod learn;
pub use learn::{Learn, learn};
#[path = "selector.rs"]
pub mod selector;
#[path = "steer.rs"]
pub mod steer;

fn fold(root: &str) -> usize {
    let h = Sha256::digest(key(root));
    usize::from(h[4]) % 5
}

/// Fit on the established training partition, with the same entity holdout
/// and exclusion of English test questions as the transition model.
pub fn fit_answers(training: PathBuf, output: PathBuf) -> Result<()> {
    use s3graph::policy::answer::AnswerModel;
    let data = examples(&training, None)?;
    let paths = data.iter().filter(|e| e.path.is_some()).count();
    let vectors = Vectors::load("questions.json")?;
    let model = AnswerModel::fit(&vectors, &data)?;
    let file = File::create_new(&output)?;
    model.save(&file)?;
    file.sync_all()?;
    println!(
        "{}",
        json!({"fit":data.len(),"direction_labels":paths,"training":digest(&training)?,"walks":digest(Path::new("walks.json"))?,"vectors":digest(Path::new("questions.json"))?,"model":digest(&output)?,"bytes":file.metadata()?.len()})
    );
    Ok(())
}

fn examples(
    training: &Path,
    exclude: Option<usize>,
) -> Result<Vec<s3graph::policy::answer::Example>> {
    use s3graph::policy::answer::{Example, Kind};
    let tasks = tasks(training)?;
    let inputs: Value = serde_json::from_slice(&fs::read("inputs.json")?)?;
    ensure!(
        digest(Path::new("questions.json"))? == inputs["encoded"],
        "changed question vectors"
    );
    let rows: Vec<(Task, Fact)> = serde_json::from_slice(&fs::read("walks.json")?)?;
    let training_data: Value = serde_json::from_slice(&fs::read(training)?)?;
    let labels: BTreeMap<_, _> = training_data["questions"]
        .as_array()
        .context("questions")?
        .iter()
        .map(|v| (v["id"].as_str().unwrap(), v))
        .collect();
    let mut seen = BTreeSet::new();
    let mut data = vec![];
    for (item, _) in rows {
        let t = tasks
            .iter()
            .find(|t| t.id == item.id)
            .context("unknown training row")?;
        ensure!(
            seen.insert(item.id)
                && t.text == item.text
                && t.root == item.root
                && t.valid == item.valid
                && t.gold == item.gold,
            "training split mismatch"
        );
        if t.valid || Some(fold(&t.root)) == exclude {
            continue;
        }
        let row = labels[&t.id.as_str()];
        let kind = match row["answertype"].as_str() {
            Some("resource" | "uri") => Kind::Resource,
            Some("number") => Kind::Number,
            Some("date") => Kind::Date,
            Some("string") => Kind::Text,
            Some("boolean") => Kind::Boolean,
            _ => anyhow::bail!("missing training type"),
        };
        let raw = row["query"]["sparql"].as_str().context("training query")?;
        let path = SparqlParser::new()
            .parse_query(raw)
            .ok()
            .or_else(|| {
                SparqlParser::new()
                    .parse_query(&qald::repair(raw).ok()?)
                    .ok()
            })
            .and_then(|q| predicate_path(&q));
        data.push(Example {
            question: t.text.clone(),
            kind,
            multiple: t.gold.len() > 1,
            path,
        });
    }
    Ok(data)
}
