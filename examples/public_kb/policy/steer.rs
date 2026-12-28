//! Paired interventions on training-only RDF states. Each alternative has
//! the same prefix as a reference walk and delegates all subsequent moves.
use super::*;
use s3graph::policy::steering::neural::{ActorCritic, Observation, Trial};
use s3graph::policy::{
    steering::{Action, Driver, Model, OptionValue},
    transition::{Index, Model as Transition, learning::Learned, neighborhood::Space},
};
use s3graph::zipper::Routing;
use std::cell::RefCell;
#[path = "attention.rs"]
mod attention;
#[path = "hops.rs"]
mod hops;

enum Fitted {
    Linear(Box<Model>),
    Neural(Box<ActorCritic>),
}
impl Fitted {
    fn driver(&mut self, margin: f64) -> Result<&dyn Driver> {
        match self {
            Self::Linear(m) => {
                m.set_margin(margin)?;
                Ok(&**m)
            }
            Self::Neural(m) => {
                m.set_margin(margin)?;
                Ok(&**m)
            }
        }
    }
    fn save(&self, f: File) -> Result<()> {
        match self {
            Self::Linear(m) => m.save(f),
            Self::Neural(m) => m.save(f),
        }
    }
}

#[derive(clap::Args)]
pub struct Train {
    /// Fit a neural actor and critic over the same paired interventions.
    #[arg(long)]
    actor_critic: bool,
    /// Add two-hop training questions. Pass a local query encoder or saved paths.json.
    #[arg(long, requires = "actor_critic")]
    multi_hop_query: Option<PathBuf>,
    /// Also give partial credit for a verified intermediate on synthetic paths.
    #[arg(long, requires = "multi_hop_query")]
    hop_guidance: bool,
    /// Audit two probe budgets and backtracking on useful first hops without fitting.
    #[arg(long, requires = "multi_hop_query", conflicts_with = "hop_guidance")]
    audit_hops: bool,
    /// Export genuine paired action outcomes for offline Transformer training. Do not fit.
    #[arg(long, conflicts_with_all=["audit_hops","hop_guidance"])]
    export_attention: bool,
    training: PathBuf,
    weights: PathBuf,
    embeddings: PathBuf,
    transition: PathBuf,
    agent: PathBuf,
    names: PathBuf,
    output: PathBuf,
}
#[derive(Default)]
struct Replay<'a> {
    target: Option<&'a hops::Target>,
    useful: RefCell<BTreeMap<(usize, usize), oxrdf::NamedNode>>,
    contextual: bool,
    inputs: RefCell<Vec<Observation>>,
    // Only the training driver records menus. Production only counts actions.
    observed: RefCell<Vec<Vec<OptionValue>>>,
    force: Option<(usize, usize)>,
    prefix: Option<(usize, usize)>,
}
impl Driver for Replay<'_> {
    fn observe_first_hop(
        &self,
        slot: usize,
        p: &oxrdf::NamedNode,
        inverse: bool,
        node: &oxrdf::NamedNode,
    ) {
        if self.target.is_some_and(|t| t.matches(p, inverse, node)) {
            self.useful
                .borrow_mut()
                .insert((self.observed.borrow().len(), slot), node.clone());
        }
    }
    fn uses_context(&self) -> bool {
        self.contextual
    }
    fn choose_in(&self, moves: &[OptionValue], input: &Observation) -> Option<usize> {
        self.inputs.borrow_mut().push(input.clone());
        self.choose(moves)
    }
    fn choose(&self, moves: &[OptionValue]) -> Option<usize> {
        let mut menus = self.observed.borrow_mut();
        let turn = menus.len();
        menus.push(moves.to_vec());
        self.prefix
            .filter(|&(i, _)| i == turn)
            .or(self.force)
            .filter(|&(i, _)| i == turn)
            .map(|(_, j)| j)
    }
}
#[derive(serde::Serialize, Clone, Copy, Default)]
struct Outcome {
    f1: f64,
    reward: f64,
    probes: usize,
    reads: u64,
}
impl Outcome {
    fn add(&mut self, o: Self) {
        self.reward += o.reward;
        self.f1 += o.f1;
        self.probes += o.probes;
        self.reads += o.reads;
    }
}
pub fn train(r: Train) -> Result<()> {
    let inputs: Value = serde_json::from_slice(&fs::read("inputs.json")?)?;
    ensure!(
        digest(Path::new("training.nt"))? == inputs["slice"]
            && digest(Path::new("data/catalog.z"))? == inputs["index"],
        "training snapshot mismatch"
    );
    let mut items: Vec<(Task, Fact)> = serde_json::from_slice(&fs::read("walks.json")?)?;
    let expected: BTreeMap<_, _> = tasks(&r.training)?
        .into_iter()
        .map(|t| (t.id.clone(), t))
        .collect();
    let mut seen = BTreeSet::new();
    for (task, _) in &items {
        let t = expected
            .get(&task.id)
            .context("unknown training question")?;
        ensure!(
            seen.insert(&task.id)
                && task.text == t.text
                && task.root == t.root
                && task.gold == t.gold
                && task.valid == t.valid,
            "wrong training split"
        );
    }
    ensure!(
        items.len() as u64 == inputs["covered"],
        "missing training questions"
    );
    let schema = schema()?;
    let ontology = Ontology::new(&schema);
    let shapes = Shapes::from_ranges(&schema);
    let ranker = load(&r.weights, &r.embeddings)?;
    ensure!(
        digest(Path::new("questions.json"))? == inputs["encoded"],
        "wrong training embeddings"
    );
    let mut e5 = Vectors::load("questions.json")?;
    let index = Index::new(&ranker);
    let net = Transition::load(File::open(&r.transition)?)?;
    let agent = Learned::load(File::open(&r.agent)?, &digest(&r.transition)?)?;
    let space = Space::new(Vectors::load(&r.names)?, &schema, &ranker)?;
    let groups = selector::neighbors(&items)?;
    let pin: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    fs::create_dir(&r.output)?;
    let extra = r
        .multi_hop_query
        .as_ref()
        .map(|source| hops::extend(&mut items, &expected, &mut e5, source, &r.output))
        .transpose()?;
    let mut guided = 0usize;
    let mut export = r
        .export_attention
        .then(|| attention::Export::new(&r.output));
    let mut reachable = 0usize;
    let mut log = BufWriter::new(File::create_new(r.output.join(if r.audit_hops {
        "audit.jsonl"
    } else {
        "rewards.jsonl"
    }))?);
    let mut samples = vec![];
    let mut batches = vec![];
    let mut coverage = [0usize; 4];
    let mut model: Option<Fitted> = None;
    let margins = [0., 0.005, 0.01, 0.025, 0.05, 0.10, 2.];
    let mut calibration = [Outcome::default(); 7];
    let mut fit = 0usize;
    let mut holdout = 0;
    let mut states = 0;
    let mut changed = 0;
    let mut walks = 0;
    for validation in [false, true] {
        for (task, seed) in items.iter().filter(|(t, _)| t.valid == validation) {
            let target = extra.as_ref().and_then(|e| e.targets.get(&task.id));
            if r.audit_hops && target.is_none() {
                continue;
            }
            let bound = ranker.question(&e5, &task.text)?;
            let root = task.root.parse::<oxrdf::NamedNode>()?;
            let mut hits = vec![Hit {
                graph: GRAPH.into(),
                iri: task.root.clone(),
                cosine: 1.,
                score: 1.,
                context: TripleContext {
                    statement: statement(seed)?,
                    text: String::new(),
                    dependencies: vec![],
                },
            }];
            // Add same-root distractors from observed predicates. Neither
            // question answers nor expected predicates order these hits.
            for (step, values) in &groups[&task.root] {
                let v = values.first().unwrap().parse::<oxrdf::Term>()?;
                let (subject, object) = if step.inverse {
                    (v, root.clone().into())
                } else {
                    (root.clone().into(), v)
                };
                let statement = Statement {
                    subject,
                    object,
                    predicate: step.predicate.clone(),
                };
                if statement == hits[0].context.statement {
                    continue;
                }
                let score = f64::from(bound.predicate_cosine(&step.predicate).unwrap_or(0.));
                hits.push(Hit {
                    graph: GRAPH.into(),
                    iri: task.root.clone(),
                    score,
                    cosine: score,
                    context: TripleContext {
                        statement,
                        text: String::new(),
                        dependencies: vec![],
                    },
                });
            }
            hits[1..].sort_by(|a, b| b.cosine.total_cmp(&a.cosine));
            hits.truncate(10);
            let mut drive = |driver: &dyn Driver,
                             max_probes: usize,
                             backtrack: bool|
             -> Result<(Outcome, Value)> {
                let mut rd = reader(&pin, false)?;
                rd.set_answer_expansion(true, true);
                rd.replay();
                let actor = agent.bind(net.bind(index.state(&bound)?)?, Some(&space), None)?;
                let mut z = SemanticZipper::new(
                    &task.text,
                    &schema,
                    &hits,
                    vec![Source::local(&rd, GRAPH)?],
                    SearchBudget {
                        max_probes,
                        max_gets: 8192,
                        max_bytes: 256 << 20,
                        ..Default::default()
                    },
                )?
                .autonomous(&ontology)?
                .with_policy(&bound, true, false)?
                .with_predicates()?
                .with_exploration(
                    &actor,
                    Exploration {
                        on_defer: OnDefer::Inspect,
                        backtrack,
                        ..Default::default()
                    },
                )?
                .with_fact_tools(&actor, Some(&shapes), false)?
                .with_routing(Routing {
                    direct_first: true,
                    choose_first: true,
                    batch_expansion: true,
                    verified_exit: true,
                    exploration_reads: Some(128),
                })?
                .with_steering(driver)?;
                let progress = z.think(Duration::from_secs(30))?;
                ensure!(
                    matches!(
                        progress.stop,
                        Stop::Drained | Stop::Probes | Stop::Verified | Stop::Exploration
                    ),
                    "training interrupted {:?}",
                    progress.stop
                );
                let review = z.reviewed_values();
                let terms: Vec<_> = review
                    .as_ref()
                    .or_else(|| progress.best.as_ref().map(|a| &a.values))
                    .into_iter()
                    .flatten()
                    .map(ToString::to_string)
                    .collect();
                let query = if review.is_some() {
                    None
                } else {
                    progress.best.as_ref().and_then(|a| a.sparql.as_deref())
                };
                let predicted =
                    qa_metrics::answers_from_plan(&json!({"answers":terms,"query":query}))?;
                let f1 = qa_metrics::grade_set(&predicted, &task.gold)["f1"]
                    .as_f64()
                    .context("missing F1")?;
                let probes = progress.cost.probes;
                let reads = progress.cost.reads;
                let reward = f1
                    - 0.03 * (probes as f64 / max_probes as f64).min(1.)
                    - 0.02 * (reads as f64 / 128.).min(1.);
                walks += 1;
                let detail = if r.audit_hops {
                    let e = z.exploration_trace().context("missing exploration trace")?;
                    let stats = z.direction_stats().context("missing direction stats")?;
                    json!({"stop":format!("{:?}",progress.stop),"query":progress.best.as_ref().and_then(|a|a.sparql.as_ref()),
                        "review":review.is_some(),"follows":e.follows,"peeks":e.peeks,"returns":e.returns,
                        "events":e.events,"pages":stats.pages,"foci":stats.foci})
                } else {
                    Value::Null
                };
                Ok((
                    Outcome {
                        f1,
                        reward,
                        probes,
                        reads,
                    },
                    detail,
                ))
            };
            if r.audit_hops {
                hops::audit(
                    &task.id,
                    target.context("missing training path")?,
                    drive,
                    &mut log,
                )?;
                continue;
            }
            let mut run = |driver: &dyn Driver| drive(driver, 64, true).map(|(score, _)| score);
            if let Some(dataset) = export.as_mut() {
                dataset.collect(task, run)?;
                fit += 1;
                if fit.is_multiple_of(50) {
                    eprintln!("{fit} questions, {walks} walks");
                }
                continue;
            }
            if validation {
                holdout += 1;
                let m = model.as_mut().unwrap();
                for (i, margin) in margins.iter().enumerate() {
                    calibration[i].add(run(m.driver(*margin)?)?);
                }
            } else {
                fit += 1;
                let trace = Replay {
                    target,
                    contextual: r.actor_critic,
                    ..Default::default()
                };
                let base = run(&trace)?;
                let menus = trace.observed.into_inner();
                // Visit a legal child even if the reference pilot always delegates.
                // Compare returning with staying after the identical forced descent.
                if let Some((at, slot)) = menus.iter().take(11).enumerate().find_map(|(i, m)| {
                    m.iter()
                        .position(|x| x.action == Action::Follow)
                        .map(|j| (i, j))
                }) {
                    let prefix = Some((at, slot));
                    let child = Replay {
                        contextual: r.actor_critic,
                        prefix,
                        ..Default::default()
                    };
                    let stay = run(&child)?;
                    let child_menus = child.observed.into_inner();
                    ensure!(
                        child_menus.get(..=at) == Some(&menus[..=at]),
                        "branch prefix changed"
                    );
                    if let Some((turn, i)) =
                        child_menus
                            .iter()
                            .enumerate()
                            .skip(at + 1)
                            .find_map(|(i, m)| {
                                m.iter()
                                    .position(|x| x.action == Action::Back)
                                    .map(|j| (i, j))
                            })
                    {
                        let back = Replay {
                            contextual: r.actor_critic,
                            prefix,
                            force: Some((turn, i)),
                            ..Default::default()
                        };
                        let outcome = run(&back)?;
                        ensure!(
                            back.observed.borrow().get(..=turn) == Some(&child_menus[..=turn]),
                            "return prefix changed"
                        );
                        let m = child_menus[turn][i];
                        states += 1;
                        changed += usize::from(outcome.f1 != stay.f1);
                        samples.push((m, outcome.reward - stay.reward));
                        if r.actor_critic {
                            let inputs = child.inputs.borrow();
                            ensure!(
                                trace.inputs.borrow()[..=at] == inputs[..=at]
                                    && back.inputs.borrow()[..=turn] == inputs[..=turn],
                                "recurrent return prefix changed"
                            );
                            for (c, n) in coverage.iter_mut().zip(inputs[turn].coverage()) {
                                *c += n
                            }
                            batches.push(vec![Trial::new(
                                &inputs[turn],
                                i,
                                &m,
                                outcome.reward - stay.reward,
                            )?]);
                        }
                        writeln!(
                            log,
                            "{}",
                            json!({"id":task.id,"turn":turn,"prefix":prefix,"choice":i,"move":m,"base":stay,"outcome":outcome})
                        )?;
                    }
                }
                // First, middle, and last eligible states, deduplicated.
                let turns = hops::sampled_turns(&menus, target.is_some());
                let useful = trace.useful.into_inner();
                reachable += usize::from(useful.keys().any(|(turn, _)| turns.contains(turn)));
                for turn in turns {
                    let Some(menu) = menus.get(turn) else {
                        continue;
                    };
                    states += 1;
                    let mut batch = vec![];
                    for (i, m) in menu.iter().enumerate() {
                        let forced = Replay {
                            contextual: r.actor_critic,
                            force: Some((turn, i)),
                            ..Default::default()
                        };
                        let outcome = run(&forced)?;
                        ensure!(
                            forced.observed.borrow().get(..=turn) == Some(&menus[..=turn]),
                            "prefix changed during replay"
                        );
                        changed += usize::from(outcome.f1 != base.f1);
                        let on_route = useful.contains_key(&(turn, i));
                        let gain = hops::gain(base, outcome, r.hop_guidance && on_route);
                        guided += usize::from(gain != outcome.reward - base.reward);
                        samples.push((*m, gain));
                        if r.actor_critic {
                            let inputs = trace.inputs.borrow();
                            ensure!(
                                forced.inputs.borrow()[..=turn] == inputs[..=turn],
                                "recurrent replay prefix changed"
                            );
                            if i == 0 {
                                for (c, n) in coverage.iter_mut().zip(inputs[turn].coverage()) {
                                    *c += n
                                }
                            }
                            batch.push(Trial::new(&inputs[turn], i, m, gain)?);
                        }
                        let mut row = json!({"id":task.id,"turn":turn,"choice":i,"move":m,"base":base,"outcome":outcome});
                        if trace.target.is_some() {
                            row["on_route"] = json!(on_route);
                            row["gain"] = json!(gain);
                        }
                        writeln!(log, "{row}")?;
                    }
                    if !batch.is_empty() {
                        batches.push(batch)
                    }
                }
            }
            if (fit + holdout).is_multiple_of(40) {
                eprintln!(
                    "{} questions, {walks} walks, {changed} F1 changes",
                    fit + holdout
                )
            }
        }
        if let Some(dataset) = export.take() {
            return dataset.finish(&r, &e5, walks, extra.as_ref());
        }
        if r.audit_hops {
            log.flush()?;
            return Ok(());
        }
        if !validation {
            model = Some(if r.actor_critic {
                ensure!(
                    batches.len() == states
                        && batches.iter().map(Vec::len).sum::<usize>() == samples.len(),
                    "incomplete actor data"
                );
                Fitted::Neural(Box::new(ActorCritic::fit(
                    e5.model(),
                    e5.dimensions(),
                    &batches,
                )?))
            } else {
                Fitted::Linear(Box::new(Model::fit(e5.model(), &samples)?))
            });
        }
    }
    log.flush()?;
    ensure!(holdout > 0, "empty validation partition");
    let best = (0..margins.len())
        .max_by(|&i, &j| calibration[i].reward.total_cmp(&calibration[j].reward))
        .unwrap();
    let mut model = model.context("missing steering model")?;
    model.driver(margins[best])?;
    let file = r.output.join("model.json");
    model.save(File::create_new(&file)?)?;
    let mut report = json!({"fit":fit,"holdout":holdout,"walks":walks,"states":states,"samples":samples.len(),"changed":changed,
        "margins":margins,"validation_sums":calibration,"selected":best,"inputs":inputs,"weights":digest(&file)?,
        "policy":digest(&r.weights)?,"transition":digest(&r.transition)?,"agent":digest(&r.agent)?,"names":digest(&r.names)?,
        "rewards":digest(&r.output.join("rewards.jsonl"))?});
    if r.actor_critic {
        report["context"] = json!({"question":coverage[0],"neighborhood":coverage[1],"memory":coverage[2],"offered_vectors":coverage[3]});
    }
    if let Some(e) = extra {
        report["two_hop"] = json!({"questions":e.targets.len(),"paths":e.digest,"vectors":e.embeddings,
            "guided":r.hop_guidance,"reachable_questions":reachable,"credited_moves":guided});
    }
    fs::write(
        r.output.join("fit.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    println!("{report}");
    Ok(())
}

/// Offline audit only. No reference query is loaded by the steering driver.
pub fn audit(test_path: PathBuf, output: PathBuf) -> Result<()> {
    let train: Vec<Value> = serde_json::from_slice(&fs::read("walks.json")?)?;
    let test: Value = serde_json::from_slice(&fs::read(test_path)?)?;
    let mut fit = BTreeSet::new();
    let mut val = BTreeSet::new();
    let mut texts = BTreeSet::new();
    for row in train {
        let t = &row[0];
        texts.insert(key(t["text"].as_str().context("training text")?));
        let roots = if t["valid"] == true {
            &mut val
        } else {
            &mut fit
        };
        roots.insert(key(t["root"].as_str().context("training root")?));
    }
    ensure!(fit.is_disjoint(&val));
    let mut rows = vec![];
    let e = regex::Regex::new(r"<http://dbpedia\.org/resource/[^>]+>")?;
    for q in test["questions"].as_array().context("test questions")? {
        let raw = q["query"]["sparql"].as_str().context("reference query")?;
        let text = q["question"]
            .as_array()
            .context("question")?
            .iter()
            .find(|x| x["language"] == "en")
            .context("English")?["string"]
            .as_str()
            .context("text")?;
        ensure!(!texts.contains(&key(text)));
        let parsed = SparqlParser::new().parse_query(raw).ok().or_else(|| {
            SparqlParser::new()
                .parse_query(&qald::repair(raw).ok()?)
                .ok()
        });
        let entities: Vec<_> = e
            .find_iter(&parsed.as_ref().map(|v| v.to_string()).unwrap_or_default())
            .map(|i| key(i.as_str()))
            .collect();
        rows.push(json!({"id":q["id"],"parsed":parsed.is_some(),"resources":entities.len(),"fit":entities.iter().any(|t|fit.contains(t)),"calibration":entities.iter().any(|t|val.contains(t)),"first":entities.first().is_some_and(|t|fit.contains(t)||val.contains(t))}));
    }
    serde_json::to_writer(
        File::create_new(output)?,
        &json!({"roots":[fit.len(),val.len()],"same_text":0,"rows":rows}),
    )?;
    Ok(())
}
