//! Replay keyed by the complete input, independent of question IDs and gold data.
use super::*;
use s3graph::policy::{
    Question,
    transition::{
        Controller, Index, Model,
        learning::{Agent, Learned, Mode},
        neighborhood::Space,
    },
};
use s3graph::zipper::decision::{
    Decision, DecisionModel, DecisionOptions, FactModel, FactRequest, Request, SystemOne,
};
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, sync::Mutex};

#[derive(Clone, Copy, Debug, clap::ValueEnum, Default)]
enum Use {
    #[default]
    Both,
    Rank,
    Navigate,
}
#[derive(clap::Args, Clone)]
pub(super) struct Args {
    /// Local Ollama HOST:PORT with tev1:0.8b. Records the distribution for every request.
    #[arg(long, conflicts_with = "decisions")]
    tev1: Option<SocketAddr>,
    /// Local Bekko System One bridge, using the 17M checkpoint.
    #[arg(long = "bekko-17m", conflicts_with_all = ["decisions","tev1","bekko_68m"])]
    bekko_17m: Option<SocketAddr>,
    /// Local Bekko System One bridge, using the 68M checkpoint.
    #[arg(long = "bekko-68m", conflicts_with_all = ["decisions","tev1"])]
    bekko_68m: Option<SocketAddr>,
    /// Run the local transition network with the current E5 state.
    #[arg(long, requires="choice_only", conflicts_with_all=["tev1","bekko_17m","bekko_68m","decisions"])]
    transition_model: Option<PathBuf>,
    /// Optional residual on a pinned transition checkpoint.
    #[arg(long, requires = "transition_model", conflicts_with = "walk_suite")]
    pub(super) learned_agent: Option<PathBuf>,
    /// Locally encoded names. Required by the context and combined arms.
    #[arg(long, requires = "transition_model")]
    pub(super) neighborhood_vectors: Option<PathBuf>,
    /// Give every menu to the planner as a control.
    #[arg(long, requires="choice_only", conflicts_with_all=["tev1","bekko_17m","bekko_68m","decisions","transition_model"])]
    defer_controller: bool,
    /// Reuse a decision log. Any previously unseen input is an error.
    #[arg(long)]
    decisions: Option<PathBuf>,
    #[arg(long)]
    choice_only: bool,
    /// Short lookup prompt with neutral letter labels (including abstain).
    #[arg(long, requires = "tev1")]
    compact_prompt: bool,
    #[arg(long, value_enum)]
    decision_use: Option<Use>,
}
pub(super) struct Provider<'r> {
    learned: Option<(Learned, Option<Space>, String)>,
    native: Option<(Index<'r>, Model, String)>,
    defer: bool,
    live: Option<SystemOne>,
    frozen: BTreeMap<String, Decision>,
    facts: BTreeMap<String, Vec<f64>>,
    file: Mutex<File>,
    pub options: DecisionOptions,
    pub compact_prompt: bool,
}
impl Args {
    pub fn open<'r>(
        &self,
        output: &Path,
        cursor: bool,
        ranker: Option<&'r Ranker>,
    ) -> Result<Option<Provider<'r>>> {
        let endpoint = self
            .tev1
            .map(|s| (s, "tev1:0.8b"))
            .or_else(|| self.bekko_17m.map(|s| (s, "bekko-v0:17m")))
            .or_else(|| self.bekko_68m.map(|s| (s, "bekko-v0:68m")));
        if endpoint.is_none()
            && self.decisions.is_none()
            && self.transition_model.is_none()
            && !self.defer_controller
        {
            ensure!(
                self.decision_use.is_none() && !self.choice_only,
                "missing decision provider"
            );
            return Ok(None);
        }
        ensure!(cursor, "decisions require an autonomous zipper arm");
        let live = endpoint
            .map(|(s, name)| SystemOne::new(s, name))
            .transpose()?;
        let live = live.map(|p| if self.compact_prompt { p.compact() } else { p });
        let mut frozen = BTreeMap::new();
        let mut facts = BTreeMap::new();
        if let Some(path) = &self.decisions {
            for line in BufReader::new(File::open(path)?).lines() {
                let record: Value = serde_json::from_str(&line?)?;
                let k = record["sha256"].as_str().context("missing decision hash")?;
                if let Some(scores) = record.get("scores") {
                    let scores: Vec<f64> = serde_json::from_value(scores.clone())?;
                    if let Some(input) = record.get("input") {
                        let r: FactRequest = serde_json::from_value(input.clone())?;
                        r.validate(&scores)?;
                        ensure!(
                            k == hex::encode(Sha256::digest(serde_json::to_vec(&r)?)),
                            "mismatched fact input"
                        );
                    }
                    if let Some(previous) = facts.insert(k.to_owned(), scores.clone()) {
                        ensure!(previous == scores, "conflicting fact scores for one input");
                    }
                    continue;
                }
                if let Some(input) = record.get("input") {
                    let req: Request = serde_json::from_value(input.clone())?;
                    ensure!(
                        k == hex::encode(Sha256::digest(serde_json::to_vec(&req)?)),
                        "mismatched decision input"
                    );
                }
                let response: Decision = serde_json::from_value(record["decision"].clone())?;
                // Two focuses can have identical labels and ordered alternatives.
                // Replay is unambiguous only when their distributions also agree.
                if let Some(previous) = frozen.insert(k.to_owned(), response.clone()) {
                    ensure!(
                        serde_json::to_value(previous)? == serde_json::to_value(response)?,
                        "conflicting decisions for one input"
                    );
                }
            }
        }
        let mode = self.decision_use.unwrap_or_default();
        let native = if let Some(path) = &self.transition_model {
            let ranker = ranker.context("transition controller requires a ranked walk")?;
            Some((
                Index::new(ranker),
                Model::load(File::open(path)?)?,
                digest(path)?,
            ))
        } else {
            None
        };
        let learned = if let Some(path) = &self.learned_agent {
            let (_, _, hash) = native.as_ref().context("missing base checkpoint")?;
            let model = Learned::load(File::open(path)?, hash)?;
            let space = if matches!(model.mode, Mode::Context | Mode::All) {
                let vectors = Vectors::load(
                    self.neighborhood_vectors
                        .as_ref()
                        .context("expected --neighborhood-vectors")?,
                )?;
                Some(Space::new(vectors, &schema()?, ranker.context("ranker")?)?)
            } else {
                None
            };
            Some((model, space, digest(path)?))
        } else {
            None
        };
        Ok(Some(Provider {
            learned,
            native,
            defer: self.defer_controller,
            live,
            compact_prompt: self.compact_prompt,
            frozen,
            facts,
            file: Mutex::new(File::create_new(output.join("decisions.jsonl"))?),
            options: DecisionOptions {
                assess: !self.choice_only,
                rank: !matches!(mode, Use::Navigate),
                navigate: !matches!(mode, Use::Rank),
                ..Default::default()
            },
        }))
    }
}
pub(super) struct Session<'a> {
    source: &'a Provider<'a>,
    controller: Option<Controller<'a>>,
    agent: Option<Agent<'a>>,
}
impl<'a> std::ops::Deref for Session<'a> {
    type Target = Provider<'a>;
    fn deref(&self) -> &Self::Target {
        self.source
    }
}
impl Provider<'_> {
    pub fn bind<'a>(&'a self, question: Option<&'a Question<'_>>) -> Result<Session<'a>> {
        let mut controller = if let Some((index, model, _)) = &self.native {
            Some(model.bind(index.state(question.context("missing question vector")?)?)?)
        } else {
            None
        };
        let agent = if let Some((learned, space, _)) = &self.learned {
            Some(learned.bind(
                controller.take().context("base policy")?,
                space.as_ref(),
                None,
            )?)
        } else {
            None
        };
        Ok(Session {
            agent,
            source: self,
            controller,
        })
    }
    pub fn extension(&self) -> Option<Value> {
        self.learned.as_ref().map(|(model,space,hash)|json!({"mode":model.mode,"digest":hash,"vector_bytes":space.as_ref().map_or(0,Space::retained_vectors)}))
    }
    pub fn model(&self) -> Option<&str> {
        if self.defer {
            return Some("defer");
        }
        self.native
            .as_ref()
            .map(|(_, _, id)| id.as_str())
            .or_else(|| self.live.as_ref().map(SystemOne::model))
    }
    pub fn live(&self) -> bool {
        self.live.is_some() || self.native.is_some() || self.defer
    }
}
impl Session<'_> {
    pub fn counters(&self) -> Result<Option<[usize; 6]>> {
        self.agent.as_ref().map(Agent::counters).transpose()
    }
}
impl DecisionModel for Session<'_> {
    fn cursor_memory(&self) -> Result<s3graph::policy::steering::neural::Memory<'_>> {
        Ok(self
            .agent
            .as_ref()
            .map(DecisionModel::cursor_memory)
            .transpose()?
            .unwrap_or_default())
    }
    fn decide(&self, req: &Request, remaining: Duration) -> Result<Decision> {
        let key = hex::encode(Sha256::digest(serde_json::to_vec(req)?));
        let start = Instant::now();
        let response = if let Some(agent) = &self.agent {
            agent.decide(req, remaining)?
        } else if let Some(controller) = &self.controller {
            controller.decide(req, remaining)?
        } else if self.defer {
            Decision::Choice {
                probabilities: vec![0.; req.paths.len()],
                abstain: 1.,
            }
        } else if let Some(tev) = &self.live {
            tev.decide(req, remaining)?
        } else {
            self.frozen
                .get(&key)
                .context("missing exact decision for these paths")?
                .clone()
        };
        let us = start.elapsed().as_micros();
        response.validate(req)?;
        writeln!(
            self.file
                .lock()
                .map_err(|_| anyhow::anyhow!("decision log lock poisoned"))?,
            "{}",
            json!({"sha256":key,"decision":response,"us":us,"input":req})
        )?;
        Ok(response)
    }
}

impl FactModel for Session<'_> {
    fn score(&self, req: &FactRequest, remaining: Duration) -> Result<Vec<f64>> {
        let key = hex::encode(Sha256::digest(serde_json::to_vec(req)?));
        let start = Instant::now();
        let scores = if let Some(agent) = &self.agent {
            agent.score(req, remaining)?
        } else if let Some(controller) = &self.controller {
            controller.score(req, remaining)?
        } else if self.defer {
            anyhow::bail!("defer control cannot grade facts")
        } else if let Some(tev) = &self.live {
            tev.score(req, remaining)?
        } else {
            self.facts
                .get(&key)
                .context("missing exact fact scores")?
                .clone()
        };
        req.validate(&scores)?;
        writeln!(
            self.file
                .lock()
                .map_err(|_| anyhow::anyhow!("decision log lock poisoned"))?,
            "{}",
            json!({"sha256":key,"scores":scores,"us":start.elapsed().as_micros(),"input":req})
        )?;
        Ok(scores)
    }
}
