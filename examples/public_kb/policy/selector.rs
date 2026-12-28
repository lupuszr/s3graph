//! Offline fitting and streaming selection over verified answers. The selector
//! never reads the test grader's files and never generates a query or a binding.
use super::*;
use oxrdf::Term;
use s3graph::policy::{
    Step,
    answer::{
        AnswerModel,
        select::{Candidate, Label, Selector},
    },
};
use std::collections::HashSet;

#[derive(clap::Args)]
pub struct Train {
    training: PathBuf,
    weights: PathBuf,
    embeddings: PathBuf,
    output: PathBuf,
}
#[derive(clap::Args)]
pub struct Select {
    weights: PathBuf,
    embeddings: PathBuf,
    model: PathBuf,
    output: PathBuf,
    /// First directory provides the original answers.
    #[arg(required = true, num_args=2..)]
    replays: Vec<PathBuf>,
}

struct Set {
    path: Vec<Step>,
    values: Vec<Term>,
    ask: bool,
}
impl Set {
    fn view(&self) -> Candidate<'_> {
        Candidate {
            path: &self.path,
            values: &self.values,
        }
    }
    fn new(query: Option<&str>, values: Vec<Term>) -> Result<Self> {
        let parsed = query
            .map(|s| SparqlParser::new().parse_query(s))
            .transpose()?;
        let path = parsed.as_ref().and_then(predicate_path).unwrap_or_default();
        let ask = matches!(parsed, Some(spargebra::Query::Ask { .. }));
        Ok(Self { path, values, ask })
    }
    fn grading_keys(&self) -> Result<BTreeSet<String>> {
        if self.ask {
            let [Term::Literal(v)] = self.values.as_slice() else {
                anyhow::bail!("expected one boolean from ASK")
            };
            ensure!(
                v.datatype() == oxrdf::vocab::xsd::BOOLEAN,
                "invalid ASK value"
            );
            return Ok(BTreeSet::from([v.value().to_string()]));
        }
        self.values
            .iter()
            .map(|v| qa_metrics::key(&v.to_string()))
            .collect()
    }
}
type Neighborhoods = BTreeMap<String, BTreeMap<Step, BTreeSet<String>>>;
pub(super) fn neighbors(rows: &[(Task, Fact)]) -> Result<Neighborhoods> {
    let mut m: Neighborhoods = rows
        .iter()
        .map(|(t, _)| (t.root.clone(), BTreeMap::new()))
        .collect();
    scan("training.nt", |s, p, o| {
        for (root, other, inverse) in [(s, o, false), (o, s, true)] {
            if let Some(groups) = m.get_mut(root) {
                groups
                    .entry(Step {
                        predicate: p.parse()?,
                        inverse,
                    })
                    .or_default()
                    .insert(other.into());
            }
        }
        Ok(())
    })?;
    Ok(m)
}

fn labels(
    q: &s3graph::policy::Question<'_>,
    model: &AnswerModel,
    sets: &[Set],
    gold: &BTreeSet<String>,
) -> Result<Vec<Label>> {
    let views: Vec<_> = sets.iter().map(Set::view).collect();
    let mut out = Vec::new();
    for (features, s) in model.describe(q, &views)?.into_iter().zip(sets) {
        let values = s.grading_keys()?;
        let f1 = qa_metrics::grade_set(&values, gold)["f1"]
            .as_f64()
            .context("F1")?;
        out.push(Label { features, f1 });
    }
    Ok(out)
}

pub fn train(r: Train) -> Result<()> {
    let inputs: Value = serde_json::from_slice(&fs::read("inputs.json")?)?;
    ensure!(
        digest(Path::new("training.nt"))? == inputs["slice"]
            && digest(Path::new("data/catalog.z"))? == inputs["index"],
        "training snapshot mismatch"
    );
    let rows: Vec<(Task, Fact)> = serde_json::from_slice(&fs::read("walks.json")?)?;
    let vectors = Vectors::load("questions.json")?;
    let ranker = load(&r.weights, &r.embeddings)?;
    let schema = schema()?;
    let ontology = Ontology::new(&schema);
    let pin: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let mut rd = reader(&pin, false)?;
    rd.set_answer_expansion(true, true);
    // Each training question receives predictions from an answer model
    // fitted without any question rooted at the same entity.
    let models: Vec<_> = (0..5)
        .map(|i| AnswerModel::fit(&vectors, &examples(&r.training, Some(i))?))
        .collect::<Result<_>>()?;
    let final_model = AnswerModel::fit(&vectors, &examples(&r.training, None)?)?;
    let groups = neighbors(&rows)?;
    let mut train = vec![];
    let mut calibration = vec![];
    let mut by_fold = [0; 5];
    for (task, seed) in &rows {
        let root = task.root.parse::<oxrdf::NamedNode>()?;
        let profile = if task.valid {
            &final_model
        } else {
            let i = fold(&task.root);
            by_fold[i] += 1;
            &models[i]
        };
        let bound = ranker.question(&vectors, &task.text)?;
        let mut hits = vec![Hit {
            graph: GRAPH.to_owned(),
            iri: task.root.clone(),
            score: 1.,
            cosine: 1.,
            context: TripleContext {
                statement: statement(seed)?,
                text: String::new(),
                dependencies: vec![],
            },
        }];
        let mut observed = Vec::new();
        for (step, values) in &groups[&task.root] {
            if values.len() > 512 {
                continue;
            }
            let values = values
                .iter()
                .map(|v| v.parse::<Term>())
                .collect::<std::result::Result<Vec<_>, _>>()?;
            let (a, b) = if step.inverse {
                (values[0].clone(), Term::from(root.clone()))
            } else {
                (Term::from(root.clone()), values[0].clone())
            };
            let t = Statement {
                subject: a,
                predicate: step.predicate.clone(),
                object: b,
            };
            if t != hits[0].context.statement {
                let cosine = f64::from(bound.predicate_cosine(&step.predicate).unwrap_or(0.));
                hits.push(Hit {
                    graph: GRAPH.into(),
                    iri: task.root.clone(),
                    score: cosine,
                    cosine,
                    context: TripleContext {
                        statement: t,
                        text: String::new(),
                        dependencies: vec![],
                    },
                });
            }
            observed.push(Set {
                path: vec![step.clone()],
                values,
                ask: false,
            });
        }
        hits[1..].sort_by(|a, b| b.cosine.total_cmp(&a.cosine));
        hits.truncate(32);
        // Use the same five options on the independent training graph. The
        // starting entity is supplied by trace-prepare, never by a test query.
        let mut alternatives = vec![];
        for arm in ["baseline", "judge", "keep", "beam", "pool"] {
            rd.replay();
            let seeds = if arm == "pool" {
                hits.as_slice()
            } else {
                &hits[..1]
            };
            let mut z = SemanticZipper::new(
                &task.text,
                &schema,
                seeds,
                vec![Source::local(&rd, GRAPH)?],
                SearchBudget {
                    max_probes: 64,
                    ..Default::default()
                },
            )?
            .autonomous(&ontology)?
            .with_policy(&bound, true, false)?
            .with_predicates()?;
            z = match arm {
                "judge" => z.with_answer_selection(false, Some(profile))?,
                "keep" => z.with_answer_selection(true, None)?,
                "beam" => z.with_path_beam(3)?,
                _ => z,
            };
            let progress = z.think(Duration::from_secs(30))?;
            ensure!(
                matches!(progress.stop, Stop::Drained | Stop::Probes | Stop::Verified),
                "training interrupted"
            );
            let set = match progress.best {
                Some(a) => Set::new(a.sparql.as_deref(), a.values)?,
                None if arm == "baseline" => Set::new(None, vec![])?,
                None => continue,
            };
            if !alternatives.iter().any(|s: &Set| s.values == set.values) {
                alternatives.push(set)
            }
        }
        if task.valid {
            calibration.push(labels(&bound, profile, &alternatives, &task.gold)?);
        } else {
            for s in observed {
                if !alternatives
                    .iter()
                    .any(|a| a.path == s.path && a.values == s.values)
                {
                    alternatives.push(s);
                }
            }
            train.push(labels(&bound, profile, &alternatives, &task.gold)?);
        }
    }
    let (model, report) = Selector::fit(vectors.model(), &train, &calibration)?;
    fs::create_dir(&r.output)?;
    let path = r.output.join("selector.json");
    model.save(File::create_new(&path)?)?;
    let profile = r.output.join("answer.json");
    final_model.save(File::create_new(&profile)?)?;
    let receipt = json!({"fit":report,"folds":by_fold,"training":inputs,"selector":digest(&path)?,
        "profile":digest(&profile)?,"path_policy":digest(&r.weights)?,"walks":digest(Path::new("walks.json"))?,
        "passages":digest(&r.embeddings.join("passages.json"))?,"predicates":digest(&r.embeddings.join("predicates.txt"))?});
    fs::write(
        r.output.join("fit.json"),
        serde_json::to_vec_pretty(&receipt)?,
    )?;
    println!("{}", receipt["fit"]);
    Ok(())
}

#[derive(Deserialize)]
struct ReplayRow {
    id: String,
    answers: Vec<String>,
    query: Option<String>,
    candidate_query: Option<String>,
    #[serde(default)]
    review_used: bool,
    us: u64,
    io: Traffic,
}
#[derive(Deserialize)]
struct Traffic {
    gets: u64,
    reads: u64,
    bytes: u64,
}
impl ReplayRow {
    fn set(&self) -> Result<Set> {
        ensure!(self.answers.len() <= 512, "oversize answer");
        let values = self
            .answers
            .iter()
            .map(|v| v.parse::<Term>())
            .collect::<std::result::Result<_, _>>()?;
        Set::new(
            self.query.as_deref().or(self.candidate_query.as_deref()),
            values,
        )
    }
}
pub(crate) fn open(
    directory: &Path,
    weights: &Path,
    embeddings: &Path,
) -> Result<(Selector, AnswerModel, Value)> {
    let receipt: Value = serde_json::from_slice(&fs::read(directory.join("fit.json"))?)?;
    let model = directory.join("selector.json");
    let profile = directory.join("answer.json");
    ensure!(
        digest(&model)? == receipt["selector"]
            && digest(&profile)? == receipt["profile"]
            && digest(weights)? == receipt["path_policy"]
            && digest(&embeddings.join("passages.json"))? == receipt["passages"]
            && digest(&embeddings.join("predicates.txt"))? == receipt["predicates"],
        "selector inputs changed"
    );
    let selector = Selector::load(File::open(model)?)?;
    let profile = AnswerModel::load(File::open(profile)?)?;
    Ok((selector, profile, receipt))
}
pub fn select(r: Select) -> Result<()> {
    let (selector, profile, receipt) = open(&r.model, &r.weights, &r.embeddings)?;
    let ranker = load(&r.weights, &r.embeddings)?;
    let vectors = Vectors::load(r.embeddings.join("questions.json"))?;
    let questions = live::tasks()?;
    let pin: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let seeds = digest(Path::new(OUTPUT))?;
    let frontier = digest(Path::new(INPUT))?;
    let mut streams = Vec::new();
    let mut hashes = HashSet::new();
    let mut sources = vec![];
    for directory in &r.replays {
        ensure!(
            fs::read_to_string(directory.join("complete"))?.trim() == "ok",
            "incomplete replay"
        );
        let config: Value = serde_json::from_slice(&fs::read(directory.join("setup.json"))?)?;
        ensure!(
            config["catalog"] == pin.sha256
                && config["seeds"] == seeds
                && config["frontier"] == frontier
                && config["weights"] == receipt["path_policy"],
            "wrong snapshot, seeds or path model"
        );
        let file = directory.join("rows.jsonl");
        let hash = digest(&file)?;
        ensure!(hashes.insert(hash.clone()), "repeated input stream");
        sources.push(json!({"rows":hash,"options":config["recall"]}));
        streams.push(BufReader::new(File::open(file)?).lines());
    }
    fs::create_dir(&r.output)?;
    let mut out = BufWriter::new(File::create_new(r.output.join("rows.jsonl"))?);
    let mut switches = 0;
    let mut total_us = 0;
    for q in &questions {
        let rows = streams
            .iter_mut()
            .map(|stream| -> Result<ReplayRow> {
                let row: ReplayRow =
                    serde_json::from_str(&stream.next().context("short replay")??)?;
                ensure!(row.id == q.id, "misaligned replay");
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let now = Instant::now();
        let bound = ranker.question(&vectors, &q.text)?;
        let sets = rows
            .iter()
            .map(ReplayRow::set)
            .collect::<Result<Vec<_>>>()?;
        let candidates = sets.iter().map(Set::view).collect::<Vec<_>>();
        let choice = selector.choose(&profile, &bound, &candidates)?;
        let us = now.elapsed().as_micros() as u64;
        total_us += us;
        let picked = &rows[choice.index];
        switches += usize::from(choice.index != 0);
        let item = json!({"id":q.id,"mode":"auto","answers":picked.answers,"query":picked.query,
            "candidate_query":picked.candidate_query,"review_used":picked.review_used,"choice":choice,
            "select_us":us,"us":us+rows.iter().map(|x|x.us).sum::<u64>(),
            "io":{"gets":rows.iter().map(|x|x.io.gets).sum::<u64>(),"reads":rows.iter().map(|x|x.io.reads).sum::<u64>(),
            "bytes":rows.iter().map(|x|x.io.bytes).sum::<u64>()}});
        writeln!(out, "{item}")?;
    }
    ensure!(
        streams.iter_mut().all(|s| s.next().is_none()),
        "trailing replay rows"
    );
    out.flush()?;
    let info = json!({"catalog":pin.sha256,"frontier":frontier,"seeds":seeds,"selector":receipt["selector"],
        "sources":sources,"count":questions.len(),"switches":switches,"select_us":total_us});
    fs::write(
        r.output.join("setup.json"),
        serde_json::to_vec_pretty(&info)?,
    )?;
    fs::write(r.output.join("complete"), "ok\n")?;
    println!(
        "{} questions, {switches} switches in {total_us} us",
        questions.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn training_distinguishes_ask_from_projected_boolean_literals() -> Result<()> {
        let value = Term::from(oxrdf::Literal::from(true));
        let ask = Set::new(Some("ASK { ?s ?p ?o }"), vec![value.clone()])?;
        let select = Set::new(Some("SELECT ?o WHERE { ?s ?p ?o }"), vec![value])?;
        assert_eq!(ask.grading_keys()?, BTreeSet::from(["true".into()]));
        assert_eq!(
            select.grading_keys()?,
            BTreeSet::from(["literal:true".into()])
        );
        Ok(())
    }
}
