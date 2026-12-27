//! Convert observed training walks into local action preferences. No test answers.
use super::*;
use s3graph::{
    policy::{
        Question,
        transition::{Index, Training},
    },
    zipper::decision::{FactRequest, Observation, Request},
};
use sha2::{Digest, Sha256};

#[derive(clap::Args)]
pub struct Fit {
    train: PathBuf,
    traces: PathBuf,
    weights: PathBuf,
    embeddings: PathBuf,
    output: PathBuf,
    #[arg(long, default_value_t = 27)]
    seed: u64,
    #[arg(long, default_value_t = 16)]
    epochs: usize,
    /// Imitate the shortest fully correct reviewed continuations in training.
    #[arg(long)]
    demonstrations: bool,
}
#[derive(Deserialize)]
struct Task {
    id: String,
    valid: bool,
    text: String,
    root: String,
}
#[derive(Deserialize)]
struct Record {
    id: String,
    valid: bool,
    menus: Vec<Menu>,
    runs: Vec<Run>,
    binary: Vec<Vote>,
}
#[derive(Deserialize)]
struct Menu {
    prefix: Vec<usize>,
    input: Request,
    outcomes: Vec<(Option<usize>, f64)>,
}
#[derive(Deserialize)]
struct Run {
    script: Vec<usize>,
    omit: Option<usize>,
    f1: f64,
    review: bool,
    probes: usize,
}
#[derive(Deserialize)]
struct Vote {
    input: FactRequest,
    index: usize,
    include: f64,
    omit: f64,
}

fn collect(
    data: &mut Training<'_>,
    q: &Question<'_>,
    record: Record,
    demonstrations: bool,
) -> Result<usize> {
    let mut taught = 0;
    for mut menu in record.menus {
        // Compare tried actions at the same exact prefix. A flipped fact vote
        // changes the state. It cannot contribute to another action's reward.
        for run in &record.runs {
            if run.omit.is_none()
                && let Some(rest) = run.script.strip_prefix(menu.prefix.as_slice())
                && let Some(&i) = rest.first()
            {
                let row = menu
                    .outcomes
                    .iter_mut()
                    .find(|p| p.0 == Some(i))
                    .context("unrecorded move")?;
                row.1 = row.1.max(run.f1);
            }
        }
        data.menu(q, &menu.input, &menu.outcomes, record.valid)?;
        // A handoff and an explicit finish often tie on F1. Learn from
        // successful demonstrations separately from the observed preferences.
        // Other actions need not be wrong. The extra target is imitation only.
        if demonstrations && !record.valid {
            let completions = record
                .runs
                .iter()
                .filter(|run| run.review && run.omit.is_none() && run.f1 == 1.)
                .filter_map(|r| r.script.strip_prefix(menu.prefix.as_slice()))
                .filter(|s| !s.is_empty());
            if let Some(shortest) = completions.clone().map(|s| s.len()).min() {
                let preferred: BTreeSet<_> = completions
                    .filter(|s| s.len() == shortest)
                    .map(|s| s[0])
                    .collect();
                ensure!(
                    preferred.iter().all(|&i| i < menu.input.paths.len()),
                    "invalid demonstration"
                );
                let mut imitation: Vec<_> = (0..menu.input.paths.len())
                    .map(|i| (Some(i), if preferred.contains(&i) { 1. } else { 0. }))
                    .collect();
                imitation.push((None, 0.));
                data.menu(q, &menu.input, &imitation, false)?;
                taught += 1;
            }
        }
    }
    // Plain mode has no per-vote history. Deduplicate within one question and
    // drop conflicting labels for the same observation.
    let mut votes = BTreeMap::new();
    for v in &record.binary {
        ensure!(v.input.question == q.text(), "wrong vote question");
        let fact = v.input.facts.get(v.index).context("invalid fact")?;
        if v.include == v.omit {
            continue;
        }
        let yes = v.include > v.omit;
        let entry = votes
            .entry((v.input.focus.clone(), fact.clone()))
            .or_insert(Some((&v.input, v.index, yes)));
        if entry.is_some_and(|(_, _, prev)| prev != yes) {
            *entry = None;
        }
    }
    for (input, index, yes) in votes.into_values().flatten() {
        data.vote(q, input, index, yes, record.valid)?;
    }
    Ok(taught)
}

// The archived rollouts predate choose-first. Supervise routing separately
// from one unambiguous training path and competing predicates. Mask the
// target in a second menu to teach which side to inspect when it is absent.
fn routing(
    data: &mut Training<'_>,
    q: &Question<'_>,
    task: &Task,
    query: &str,
    labels: &[String],
) -> Result<bool> {
    let parsed = SparqlParser::new().parse_query(query).ok().or_else(|| {
        SparqlParser::new()
            .parse_query(&qald::repair(query).ok()?)
            .ok()
    });
    let Some(steps) = parsed.as_ref().and_then(predicate_path) else {
        return Ok(false);
    };
    let first = &steps[0];
    let label = Vocabulary::predicate_text(&first.predicate);
    let focus = Vocabulary::predicate_text(&task.root.parse()?);
    let arrow = |p: &str, inv: bool| {
        if inv {
            format!("{focus} <-[{p}]- value")
        } else {
            format!("{focus} -[{p}]-> value")
        }
    };
    let mut paths = vec![arrow(&label, first.inverse), arrow(&label, !first.inverse)];
    // Select distractors independently of the held-out questions.
    let hash = Sha256::digest(task.text.as_bytes());
    for (i, b) in hash.chunks_exact(2).take(6).enumerate() {
        let s = &labels[u16::from_le_bytes([b[0], b[1]]) as usize % labels.len()];
        if s != &label {
            paths.push(arrow(s, i % 2 == 0));
        }
    }
    let context = Observation {
        phase: None,
        focus,
        tools: None,
        branch_evidence: None,
        route: vec![],
        inspected: vec![],
        recent: vec![],
        probes_left: 64,
        turns_left: 4,
    };
    for masked in [false, true] {
        let mut options = paths[if masked { 2 } else { 0 }..].to_vec();
        let best = if masked {
            options.len() + usize::from(first.inverse)
        } else {
            0
        };
        options.extend([
            "Inspect outgoing relations of the focus".into(),
            "Inspect incoming relations of the focus".into(),
        ]);
        let mut rewards: Vec<_> = (0..options.len())
            .map(|i| (Some(i), if i == best { 1. } else { 0. }))
            .collect();
        rewards.push((None, 0.));
        let req = Request {
            question: task.text.clone(),
            paths: options,
            check: None,
            context: Some(context.clone()),
        };
        data.menu(q, &req, &rewards, task.valid)?;
    }
    Ok(true)
}

pub fn train(r: Fit) -> Result<()> {
    let train_hash = digest(&r.train)?;
    ensure!(
        train_hash == "1f85913e6d62a0a55d52b6b70ccb3e828aeaa5e79cd888d270d2a251417bdb9c",
        "expected QALD-9 training data"
    );
    let heldout: BTreeSet<_> = live::tasks()?.iter().map(|q| key(&q.text)).collect();
    let source: Value = serde_json::from_reader(BufReader::new(File::open(&r.train)?))?;
    let lookup: BTreeMap<_, _> = source["questions"]
        .as_array()
        .context("questions")?
        .iter()
        .map(|row| Ok((row["id"].as_str().context("id")?, row)))
        .collect::<Result<_>>()?;
    let tasks: Vec<(Task, serde::de::IgnoredAny)> =
        serde_json::from_reader(BufReader::new(File::open("walks.json")?))?;
    let ranker = load(&r.weights, &r.embeddings)?;
    let labels: Vec<_> = predicates(&r.embeddings.join("predicates.txt"))?
        .keys()
        .map(Vocabulary::predicate_text)
        .collect();
    ensure!(!labels.is_empty(), "no predicate labels");
    let e5 = Vectors::load("questions.json")?;
    let index = Index::new(&ranker);
    let mut data = Training::new(&index);
    let mut traces = BufReader::new(File::open(&r.traces)?).lines();
    let mut seen = BTreeSet::new();
    let mut counts = [0; 2];
    let mut taught = 0;
    let mut routes = [0; 2];
    for (task, _) in tasks {
        let record: Record = serde_json::from_str(&traces.next().context("missing walk")??)?;
        let row = lookup
            .get(task.id.as_str())
            .context("unknown training id")?;
        let english = row["question"]
            .as_array()
            .context("language")?
            .iter()
            .find(|t| t["language"] == "en")
            .context("English")?;
        let normalized = key(&task.text);
        let hash = Sha256::digest(key(&task.root));
        ensure!(
            task.valid == u32::from_be_bytes(hash[..4].try_into()?).is_multiple_of(5)
                && task.valid == record.valid
                && task.id == record.id
                && english["string"].as_str().context("text")?.trim() == task.text
                && !heldout.contains(&normalized)
                && seen.insert(normalized),
            "bad split, question overlap or misaligned walk"
        );
        let q = ranker.question(&e5, &task.text)?;
        counts[usize::from(task.valid)] += 1;
        routes[usize::from(task.valid)] += usize::from(routing(
            &mut data,
            &q,
            &task,
            row["query"]["sparql"].as_str().context("training query")?,
            &labels,
        )?);
        taught += collect(&mut data, &q, record, r.demonstrations)?;
    }
    ensure!(traces.next().is_none(), "unexpected walks");
    let (model, [route, action, fact]) = data.fit(r.seed, r.epochs)?;
    let mut f = File::create_new(&r.output)?;
    model.save(&mut f)?;
    f.sync_all()?;
    println!(
        "{}",
        json!({"train":train_hash,"walks":digest(Path::new("walks.json"))?,"decisions":digest(&r.traces)?,
        "questions":digest(Path::new("questions.json"))?,"weights":digest(&r.weights)?,"encoder":e5.model(),
        "checkpoint":digest(&r.output)?,"parameters":model.parameters(),"bytes":f.metadata()?.len(),
        "demonstration_menus":taught,"seed":r.seed,"epochs":r.epochs,"split":counts,"heldout_excluded":heldout.len(),"route_questions":routes,"route":route,"action":action,"fact":fact})
    );
    Ok(())
}

use s3graph::policy::transition::{
    Controller,
    learning::{Corpus, Outcome},
    neighborhood::Space,
};
pub(super) fn examples(
    c: &Controller<'_>,
    data: &mut Corpus,
    space: &Space,
    line: &str,
    id: &str,
) -> Result<()> {
    let r: Record = serde_json::from_str(line)?;
    ensure!(id == r.id && !r.valid, "invalid training item");
    let by_prefix: BTreeMap<_, _> = r.menus.iter().map(|m| (&m.prefix[..], &m.input)).collect();
    for m in &r.menus {
        let history = m
            .prefix
            .iter()
            .enumerate()
            .map(|(i, &a)| Ok((*by_prefix.get(&m.prefix[..i]).context("missing prefix")?, a)))
            .collect::<Result<Vec<_>>>()?;
        let next = r
            .runs
            .iter()
            .filter(|v| v.omit.is_none())
            .filter_map(|v| Some((v, v.script.strip_prefix(m.prefix.as_slice())?)))
            .collect::<Vec<_>>();
        let mut observed = vec![];
        for &(action, _) in &m.outcomes {
            let matches = next
                .iter()
                .filter(|(_, tail)| tail.first().copied() == action)
                .map(|(v, _)| *v);
            // Use the strongest observed continuation with cost as a tiebreak.
            let best = matches
                .max_by(|a, b| a.f1.total_cmp(&b.f1).then(b.probes.cmp(&a.probes)))
                .context("missing action")?;
            observed.push((action, best.f1 as f32, best.probes as f32 / 64.));
        }
        let good: Vec<_> = next
            .iter()
            .filter(|(v, s)| v.review && v.f1 == 1. && !s.is_empty())
            .map(|(_, s)| (s.len(), s[0]))
            .collect();
        let shortest = good.iter().map(|v| v.0).min();
        let imitate = good
            .into_iter()
            .filter(|v| Some(v.0) == shortest)
            .map(|v| v.1)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        data.push(
            c,
            space,
            Outcome {
                input: &m.input,
                history,
                observed,
                imitate,
            },
        )?;
    }
    let mut votes = BTreeMap::new();
    for v in &r.binary {
        if v.include == v.omit {
            continue;
        }
        let fact = v.input.facts.get(v.index).context("vote")?;
        let yes = v.include > v.omit;
        let entry = votes
            .entry((&v.input.focus, fact))
            .or_insert(Some((v, yes)));
        if entry.is_some_and(|(_, old)| old != yes) {
            *entry = None;
        }
    }
    for (v, yes) in votes.into_values().flatten() {
        data.vote(c, space, &v.input, v.index, yes)?;
    }
    Ok(())
}
