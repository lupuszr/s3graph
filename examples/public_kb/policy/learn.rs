//! Learn from independent DBpedia training walks. Reference answers are only
//! visible after each walk, never in an observation or at inference time.
use super::*;
use rand::{Rng, SeedableRng, rngs::StdRng};
use s3graph::policy::transition::{
    Index, Model,
    learning::{Corpus, Mode},
    neighborhood::Space,
};

#[derive(clap::Args)]
pub struct Learn {
    train: PathBuf,
    traces: PathBuf,
    weights: PathBuf,
    embeddings: PathBuf,
    transition: PathBuf,
    names: PathBuf,
    output: PathBuf,
    #[arg(long, default_value_t = 27)]
    seed: u64,
    #[arg(long, default_value_t = 4)]
    samples: usize,
    #[arg(long, default_value_t = 2)]
    epochs: usize,
}

pub fn learn(r: Learn) -> Result<()> {
    ensure!((2..=32).contains(&r.samples) && (1..=40).contains(&r.epochs));
    let items: Vec<(Task, Fact)> = serde_json::from_slice(&fs::read("walks.json")?)?;
    let expected: BTreeMap<_, _> = tasks(&r.train)?
        .into_iter()
        .map(|t| (t.id.clone(), t))
        .collect();
    let mut seen = BTreeSet::new();
    let schema = schema()?;
    let ontology = Ontology::new(&schema);
    let shapes = Shapes::from_ranges(&schema);
    let ranker = load(&r.weights, &r.embeddings)?;
    let index = Index::new(&ranker);
    let model = Model::load(File::open(&r.transition)?)?;
    let space = Space::new(Vectors::load(&r.names)?, &schema, &ranker)?;
    let e5 = Vectors::load("questions.json")?;
    let mut corpus = Corpus::default();
    let mut lines = BufReader::new(File::open(&r.traces)?).lines();
    for (t, _) in &items {
        let row = lines.next().context("missing training question")??;
        let original = expected.get(&t.id).context("unknown training question")?;
        ensure!(
            seen.insert(&t.id)
                && t.text == original.text
                && t.root == original.root
                && t.gold == original.gold
                && t.valid == original.valid,
            "bad training split"
        );
        if t.valid {
            continue;
        }
        let q = ranker.question(&e5, &t.text)?;
        transition::examples(
            &model.bind(index.state(&q)?)?,
            &mut corpus,
            &space,
            &row,
            &t.id,
        )?;
    }
    ensure!(lines.next().is_none());
    let pin: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let execute = |task: &Task,
                   bound: &s3graph::policy::Question<'_>,
                   hit: &Hit,
                   actor: &dyn DecisionModel,
                   voter: &dyn FactModel|
     -> Result<(f32, f32, usize, u64, String)> {
        let mut rd = reader(&pin, false)?;
        rd.set_answer_expansion(true, true);
        rd.replay();
        let mut z = SemanticZipper::new(
            &task.text,
            &schema,
            std::slice::from_ref(hit),
            vec![Source::local(&rd, GRAPH)?],
            SearchBudget {
                max_probes: 64,
                ..Default::default()
            },
        )?
        .autonomous(&ontology)?
        .with_policy(bound, true, false)?
        .with_predicates()?
        .with_exploration(
            actor,
            Exploration {
                on_defer: OnDefer::Inspect,
                ..Default::default()
            },
        )?
        .with_fact_tools(voter, Some(&shapes), false)?
        .with_routing(s3graph::zipper::Routing {
            direct_first: true,
            choose_first: true,
            batch_expansion: true,
            verified_exit: true,
            exploration_reads: Some(128),
        })?;
        let progress = z.think(Duration::from_secs(30))?;
        ensure!(
            matches!(
                progress.stop,
                Stop::Drained | Stop::Probes | Stop::Verified | Stop::Exploration
            ),
            "incomplete training walk {:?}",
            progress.stop
        );
        let review = z.reviewed_values();
        let values = review
            .as_ref()
            .or_else(|| progress.best.as_ref().map(|a| &a.values));
        let terms: Vec<_> = values
            .into_iter()
            .flatten()
            .map(ToString::to_string)
            .collect();
        let query = if review.is_some() {
            None
        } else {
            progress.best.as_ref().and_then(|a| a.sparql.as_deref())
        };
        let predicted = qa_metrics::answers_from_plan(&json!({"answers":terms,"query":query}))?;
        let f1 = qa_metrics::grade_set(&predicted, &task.gold)["f1"]
            .as_f64()
            .context("F1")? as f32;
        let cost = &progress.cost;
        let reward = f1
            - 0.03 * (cost.probes as f32 / 64.).min(1.)
            - 0.02 * (cost.reads as f32 / 128.).min(1.);

        Ok((
            f1,
            reward,
            cost.probes,
            cost.reads,
            format!("{:?}", progress.stop),
        ))
    };
    // The original training log predates first-direction menus. Measure each
    // legal alternative once and allow the frozen controller to finish the walk.
    let mut routes = 0;
    let mut initial_walks = 0;
    for (task, seed) in items.iter().filter(|(t, _)| !t.valid) {
        let bound = ranker.question(&e5, &task.text)?;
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

        let base = model.bind(index.state(&bound)?)?;
        let test = |choice: Option<usize>| -> Result<_> {
            let first = First {
                controller: &base,
                choice,
                seen: Mutex::default(),
            };
            let (f1, reward, ..) = execute(task, &bound, &hit, &first, &base)?;
            let req = first.seen.into_inner().unwrap();
            Ok((req, (choice, f1, ((f1 - reward) / 0.05).clamp(0., 1.))))
        };
        let (req, defer) = test(None)?;
        initial_walks += 1;
        let Some(req) = req else { continue };
        let mut observed = vec![defer];
        for i in 0..req.paths.len() {
            let (next, result) = test(Some(i))?;
            ensure!(next.as_ref() == Some(&req), "inconsistent first choice");
            observed.push(result);
            initial_walks += 1;
        }
        corpus.push(
            &base,
            &space,
            s3graph::policy::transition::learning::Outcome {
                input: &req,
                history: vec![],
                observed,
                imitate: vec![],
            },
        )?;
        routes += 1;
    }
    let counts = corpus.counts();
    let base = digest(&r.transition)?;
    let fitted = corpus.fit(r.seed, base.clone())?;

    let training = items.iter().filter(|(t, _)| !t.valid).count();
    fs::create_dir(&r.output)?;
    let mut report = json!({"initial_walks":initial_walks,"route_menus":routes,"training":training,"validation_excluded":items.len()-training,"seed":r.seed,
        "epochs":r.epochs,"samples":r.samples,"base":base,"examples":counts,"catalog":pin.sha256,
        "traces":digest(&r.traces)?,"train":digest(&r.train)?,"labels":digest(&r.names)?,
        "questions":digest(Path::new("questions.json"))?,"path_policy":digest(&r.weights)?});
    let start = Instant::now();
    for mode in [
        Mode::Context,
        Mode::Memory,
        Mode::Value,
        Mode::Online,
        Mode::All,
    ] {
        let mut policy = fitted.variant(mode);
        let mut rng = StdRng::seed_from_u64(r.seed);
        let name = format!("{mode:?}").to_lowercase();
        let mut count = 0usize;
        let mut changed = 0;
        let mut distinct = 0;
        let mut rewards = 0.;
        if matches!(mode, Mode::Online | Mode::All) {
            let mut out = BufWriter::new(File::create_new(r.output.join(format!("{name}.jsonl")))?);
            for epoch in 0..r.epochs {
                for (task, seed) in items.iter().filter(|(t, _)| !t.valid) {
                    let bound = ranker.question(&e5, &task.text)?;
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
                    let mut batch = vec![];
                    let mut f1s = BTreeSet::new();
                    for _ in 0..r.samples {
                        let agent = policy.bind(
                            model.bind(index.state(&bound)?)?,
                            Some(&space),
                            Some(rng.random()),
                        )?;
                        let (f1, reward, probes, reads, stop) =
                            execute(task, &bound, &hit, &agent, &agent)?;
                        writeln!(
                            out,
                            "{}",
                            json!({"id":task.id,"epoch":epoch,"reward":reward,"f1":f1,
                            "calls":agent.counters()?,"reads":reads,"probes":probes,"stop":stop})
                        )?;
                        batch.push((agent.gradient()?, reward));
                        rewards += f64::from(reward);
                        f1s.insert(f1.to_bits());
                        count += 1;
                    }
                    distinct += usize::from(f1s.len() > 1);
                    changed += usize::from(batch.iter().any(|v| v.1 != batch[0].1));
                    policy.reinforce(&batch)?;
                }
                out.flush()?;
                eprintln!(
                    "{name} epoch {}: {count} walks, {distinct} batches with different answers",
                    epoch + 1
                );
            }
        }
        let path = r.output.join(format!("{name}.json"));
        policy.save(File::create_new(&path)?)?;
        report[&name] = json!({"sha256":digest(&path)?,"bytes":fs::metadata(path)?.len(),"walks":count,"reward_batches":changed,
            "f1_batches":distinct,"mean_reward":(count>0).then(||rewards/count as f64)});
    }
    report["rollout_seconds"] = json!(start.elapsed().as_secs_f64());
    fs::write(
        r.output.join("fit.json"),
        serde_json::to_vec_pretty(&report)?,
    )?;
    println!("{report}");
    Ok(())
}

struct First<'a> {
    controller: &'a dyn DecisionModel,
    choice: Option<usize>,
    seen: Mutex<Option<Request>>,
}
impl DecisionModel for First<'_> {
    fn decide(&self, req: &Request, left: Duration) -> Result<Decision> {
        let mut seen = self.seen.lock().unwrap();
        if seen.is_some() {
            return self.controller.decide(req, left);
        }
        *seen = Some(req.clone());
        let mut p = vec![0.; req.paths.len()];
        if let Some(i) = self.choice {
            *p.get_mut(i).context("invalid first choice")? = 1.;
        }
        Ok(Decision::Choice {
            probabilities: p,
            abstain: f64::from(self.choice.is_none()),
        })
    }
}
