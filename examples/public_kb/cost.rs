//! Compare answer routing after a fixed ranking. No reference answers are loaded.
use super::*;
use oxrdf::{NamedNode, Term};
use s3graph::reader::EntityIndex;
use std::{collections::BTreeSet, path::PathBuf};
#[derive(Clone, Copy, clap::ValueEnum, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    Baseline,
    Direct,
    Entity,
    Budget,
    Combined,
}
impl Mode {
    fn entity(self) -> bool {
        matches!(self, Self::Entity | Self::Combined)
    }
    fn name(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::Direct => "direct",
            Self::Entity => "entity",
            Self::Budget => "budget",
            Self::Combined => "combined",
        }
    }
}
#[derive(clap::Args)]
pub struct Trial {
    output: PathBuf,
    #[arg(long)]
    rustfs: bool,
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "baseline,direct,entity,budget,combined"
    )]
    arms: Vec<Mode>,
    #[arg(long, default_value_t = 64)]
    cache_mib: usize,
    #[arg(long, default_value_t = 128)]
    probe_reads: u64,
    /// One bare IRI per line. Otherwise index the frozen ranking's endpoint vocabulary.
    #[arg(long)]
    vocabulary: Option<PathBuf>,
    /// Rotate the order between trials.
    #[arg(long, default_value_t = 0)]
    rotation: usize,
}
pub(super) fn build_routes(
    anchor: &Anchor,
    hash: &str,
    bank: &Arc<Interleaved>,
    vocabulary: Option<PathBuf>,
) -> Result<(Arc<EntityIndex>, serde_json::Value)> {
    let start = Instant::now();
    let mut names = BTreeSet::new();
    let source = if let Some(file) = vocabulary {
        for iri in BufReader::new(File::open(&file)?).lines() {
            names.insert(NamedNode::new(iri?)?);
        }
        digest(&file)?
    } else {
        for_rank(anchor, hash, |_, _, _, _, hits| {
            for hit in hits {
                let t = &hit.context.statement;
                for term in [&t.subject, &t.object] {
                    if let Term::NamedNode(n) = term {
                        names.insert(n.clone());
                    }
                }
            }
            Ok(())
        })?;
        "ranked-endpoints".into()
    };
    let count = names.len();
    // Build once on the pinned local mirror, without warming any trial reader.
    let mut mirror = reader(anchor, false)?;
    mirror.set_read_limits(ReadLimits {
        reads: 20_000_000,
        bytes: 512 << 30,
        decoded: 1024 << 30,
        seconds: 86400,
    });
    mirror.set_interleaved(Some(bank.clone()))?;
    let index = Arc::new(EntityIndex::build(&mirror, names, 512 << 20)?);
    let info = json!({"vocabulary":source,"terms":count,"postings":index.postings(),"retained_bytes":index.bytes(),"build_us":start.elapsed().as_micros(),"mirror":mirror.metrics()});
    Ok((index, info))
}

pub fn run(trial: Trial) -> Result<()> {
    let Trial {
        output,
        rustfs,
        arms,
        cache_mib,
        probe_reads,
        vocabulary,
        rotation,
    } = trial;
    ensure!(
        !arms.is_empty() && arms.iter().collect::<BTreeSet<_>>().len() == arms.len(),
        "empty or duplicate arms"
    );
    let anchor: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let schema = schema()?;
    let hash = digest(Path::new(INPUT))?;
    fs::create_dir(&output)?;
    let mut data = Vec::new();
    let mut open = json!({});
    for &mode in &arms {
        let start = Instant::now();
        let mut rd = reader(&anchor, rustfs)?;
        rd.set_cache_mib(cache_mib)?;
        rd.set_answer_expansion(true, true);
        rd.set_direct_first(matches!(mode, Mode::Direct | Mode::Combined));
        if matches!(mode, Mode::Budget | Mode::Combined) {
            rd.set_expansion_budget(Some(probe_reads));
        }
        open[mode.name()] = json!({"us":start.elapsed().as_micros(),"io":rd.metrics()});
        data.push(Arm {
            name: mode.name(),
            rd,
            out: File::create_new(output.join(format!("{}.jsonl", mode.name())))?,
        });
    }
    let now = Instant::now();
    let bank = zipper::bank(&data[0].rd, &anchor)?;
    for arm in &mut data {
        arm.rd.set_interleaved(Some(bank.clone()))?;
    }
    let ibf_us = now.elapsed().as_micros();
    let mut entity = json!(null);
    if arms.iter().any(|m| m.entity()) {
        let (index, info) = build_routes(&anchor, &hash, &bank, vocabulary)?;
        entity = info;
        for (m, arm) in arms.iter().zip(&mut data) {
            if m.entity() {
                arm.rd.set_entity_index(Some(index.clone()))?;
            }
        }
    }
    fs::write(
        output.join("setup.json"),
        serde_json::to_vec_pretty(
            &json!({"catalog":anchor.sha256,"seeds":digest(Path::new(OUTPUT))?,"frontier":hash,"rustfs":rustfs,"cache_mib":cache_mib,"probe_reads":probe_reads,"ibf_us":ibf_us,"ibf_bytes":bank.bytes(),"entity":entity,"open":open,"rss":resident()}),
        )?,
    )?;
    for_rank(&anchor, &hash, |i, q, rank, row, hits| {
        for k in 0..data.len() {
            let pos = (i + k + rotation % data.len()) % data.len();
            let arm = &mut data[pos];
            let mut result = measure(&mut arm.rd, q, rank, row, hits, &schema);
            result["arm"] = json!(arm.name);
            result["order"] = json!(k);
            result["shared_rss"] = json!(resident());
            for (key, expansion, verification) in [
                ("reads", "expansion_reads", "verification_reads"),
                ("gets", "expansion_gets", "verification_gets"),
                ("bytes", "expansion_bytes", "verification_bytes"),
            ] {
                let metric = |k: &str| result["metrics"][k].as_u64().unwrap();
                ensure!(
                    result["io"][key] == metric(expansion) + metric(verification),
                    "unattributed {key}"
                );
            }
            if matches!(arms[pos], Mode::Budget | Mode::Combined) {
                ensure!(result["metrics"]["expansion_reads"].as_u64().unwrap() <= probe_reads);
            }
            writeln!(arm.out, "{result}")?;
            eprintln!(
                "{} {} {} {}us {} reads error={}",
                i + 1,
                arm.name,
                q.id,
                result["us"],
                result["io"]["reads"],
                result.get("error").is_some()
            );
        }
        Ok(())
    })?;
    for arm in data {
        arm.out.sync_all()?;
    }
    fs::write(output.join("complete"), b"150\n")?;
    Ok(())
}
