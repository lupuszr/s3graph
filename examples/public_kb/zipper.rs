//! Single-arm, pinned replay. Gold answers are read by grade-live only.
use super::*;
use s3graph::zipper::{
    Answer, Ontology, SearchBudget, SemanticZipper, ShapePolicy, Shapes, Source,
};
use std::{path::PathBuf, time::Duration};
#[derive(Clone, Copy, clap::ValueEnum, Debug, PartialEq, Eq)]
pub enum Mode {
    Planner,
    Symbolic,
    Semantic,
    Selective,
    /// Autonomous proposals without additional embeddings.
    AgentLexical,
    /// Autonomous proposals with contextual embeddings.
    Agent,
    /// Same policy with four times the directional probes and two extra hops.
    AgentDeep,
}
#[derive(Clone, Copy, clap::ValueEnum, Debug, PartialEq, Eq)]
pub enum Rules {
    None,
    Owl,
    Shacl,
    Both,
    ShaclGrounded,
    BothGrounded,
}
const TIMES: [u64; 4] = [100, 1000, 5000, 30000];

pub(super) fn bank(rd: &Reader, anchor: &Anchor) -> Result<Arc<Interleaved>> {
    let mut lines = BufReader::new(File::open("filters/pins")?).lines();
    ensure!(lines.next().context("missing pin")?? == anchor.sha256);
    let filters = lines.map(|l| -> Result<_> {
        let l = l?;
        let fields: Vec<_> = l.split_whitespace().collect();
        ensure!(fields.len() == 3);
        let i: usize = fields[0].parse()?;
        let j: usize = fields[1].parse()?;
        let pin = hex::decode(fields[2])?
            .try_into()
            .ok()
            .context("digest length")?;
        SectionFilters::from_scratch(&fs::read(format!("filters/{i}-{j}"))?, pin)
    });
    Ok(Arc::new(Interleaved::build(rd, filters, 4usize << 30)?))
}

fn record(a: &Answer, us: u64) -> serde_json::Value {
    json!({"us":us,"answers":a.values.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "query":a.sparql,"depth":a.trails.first().map(Vec::len),"score":a.score,
        "evidence":a.trails.iter().map(|t|t.iter().map(|e|e.as_ref()).collect::<Vec<_>>()).collect::<Vec<_>>()})
}
pub fn run(
    output: &Path,
    mode: Mode,
    rules: Rules,
    query: Option<PathBuf>,
    passage: Option<PathBuf>,
    remote: bool,
) -> Result<()> {
    let anchor: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let schema = schema()?;
    ensure!(
        rules == Rules::None || matches!(mode, Mode::AgentLexical | Mode::Agent | Mode::AgentDeep),
        "rules require an autonomous mode"
    );
    let start = Instant::now();
    let mut vocabulary = Ontology::new(&schema);
    if matches!(rules, Rules::Owl | Rules::Both | Rules::BothGrounded) {
        vocabulary = vocabulary.with_owl()
    }
    let shapes = matches!(
        rules,
        Rules::Shacl | Rules::Both | Rules::ShaclGrounded | Rules::BothGrounded
    )
    .then(|| Shapes::from_ranges(&schema));
    let setup_us = start.elapsed().as_micros() as u64;
    let hash = digest(Path::new(INPUT))?;
    let mut rd = reader(&anchor, remote)?;
    rd.set_interleaved(Some(bank(&rd, &anchor)?))?;
    let encoders = if matches!(
        mode,
        Mode::Semantic | Mode::Selective | Mode::Agent | Mode::AgentDeep
    ) {
        Some((
            LocalModel::open(query.context("missing query model")?)?,
            LocalModel::open(passage.context("missing passage model")?)?,
        ))
    } else {
        None
    };
    fs::create_dir(output)?;
    let mut out = File::create_new(output.join("trace.jsonl"))?;
    let mut samples = TIMES
        .map(|t| File::create_new(output.join(format!("{t}.jsonl"))))
        .into_iter()
        .collect::<std::io::Result<Vec<_>>>()?;
    for_rank(&anchor, &hash, |n, task, r, row, hits| {
        rd.replay();
        let mut events = vec![];
        let t = Instant::now();
        let mut end = json!(null);
        if mode == Mode::Planner {
            let res = measure(&mut rd, task, r, row, hits, &schema);
            ensure!(res.get("error").is_none(), "planner failed on {}", task.id);
            events.push(res);
        } else {
            let mut z = SemanticZipper::new(
                &task.text,
                &schema,
                hits,
                vec![Source::local(&rd, GRAPH)?],
                if mode == Mode::AgentDeep {
                    SearchBudget {
                        max_probes: 64,
                        max_depth: 5,
                        ..Default::default()
                    }
                } else {
                    SearchBudget::default()
                },
            )?;
            z = if matches!(mode, Mode::AgentLexical | Mode::Agent | Mode::AgentDeep) {
                z.autonomous(&vocabulary)?
            } else {
                z.with_planner()?
            };
            if let Some(s) = &shapes {
                z = z.with_shapes(
                    s,
                    if matches!(rules, Rules::BothGrounded | Rules::ShaclGrounded) {
                        ShapePolicy::Grounded
                    } else {
                        ShapePolicy::Advisory
                    },
                )?;
            }
            if let Some((q, p)) = &encoders {
                ensure!(q.model() == r.model, "seed and query encoder mismatch");
                z = z.with_embeddings(q, p)?;
            }
            if mode == Mode::Selective {
                z = z.selective();
            }
            let state = z.stream(
                Duration::from_secs(30).saturating_sub(t.elapsed()),
                |answer, _| {
                    events.push(record(answer, t.elapsed().as_micros() as u64));
                    true
                },
            )?;
            end = json!({"cost":state.cost,"stop":state.stop,"pending":state.pending,"navigation":z.navigation()});
        }
        let us = t.elapsed().as_micros() as u64;
        writeln!(
            out,
            "{}",
            json!({"id":task.id,"mode":format!("{mode:?}"),"rules":format!("{rules:?}"),"setup_us":setup_us,"shape_count":shapes.as_ref().map_or(0,Shapes::len),"pin":anchor.sha256,"model":r.model,"elapsed":us,"io":rd.metrics(),"progress":end,"events":events})
        )?;
        for (ms, f) in TIMES.into_iter().zip(&mut samples) {
            let mut item = events
                .iter()
                .rev()
                .find(|v| v["us"].as_u64().is_some_and(|u| u <= ms * 1000))
                .cloned()
                .unwrap_or_else(|| json!({"answers":[]}));
            item["mode"] = json!("auto");
            item["id"] = json!(task.id);
            item["us"] = json!(us.min(ms * 1000));
            writeln!(f, "{item}")?;
        }
        eprintln!("{} {} {} us {} events", n + 1, task.id, us, events.len());
        Ok(())
    })?;
    Ok(())
}
