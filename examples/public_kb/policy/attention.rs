//! Export only factual paired outcomes. Neither the reference path nor the
//! expected answer enters a scene. Each record is one legal cursor menu.
use super::*;
use s3graph::policy::steering::attention::{DIM, Scene, WIDTH_IN};

#[derive(Default)]
struct Record {
    choices: [Option<(usize, usize)>; 2],
    states: RefCell<Vec<Scene>>,
    menus: RefCell<Vec<Vec<OptionValue>>>,
}

impl Driver for Record {
    fn uses_attention(&self) -> bool {
        true
    }
    fn choose(&self, _: &[OptionValue]) -> Option<usize> {
        None
    }
    fn choose_scene(&self, m: &[OptionValue], s: &Scene) -> Result<Option<usize>> {
        let i = self.states.borrow().len();
        self.states.borrow_mut().push(s.clone());
        self.menus.borrow_mut().push(m.to_vec());
        Ok(self
            .choices
            .iter()
            .flatten()
            .find(|(t, _)| *t == i)
            .map(|(_, k)| *k))
    }
}

const MAGIC: &[u8; 8] = b"S3SCENE1";
pub(super) struct Export {
    dir: PathBuf,
    writer: Option<BufWriter<File>>,
    shards: Vec<Value>,
    count: usize,
    questions: usize,
    labels: [usize; 2],
    after_follow: usize,
}

impl Export {
    pub(super) fn new(dir: &Path) -> Self {
        Self {
            dir: dir.into(),
            writer: None,
            shards: vec![],
            count: 0,
            questions: 0,
            labels: [0; 2],
            after_follow: 0,
        }
    }
    fn filename(&self) -> String {
        format!("states-{:05}.bin", self.shards.len())
    }
    fn flush(&mut self) -> Result<()> {
        if let Some(mut w) = self.writer.take() {
            w.flush()?;
            let filename = self.filename();
            let hash = digest(&self.dir.join(&filename))?;
            self.shards
                .push(json!({"file":filename,"sha256":hash,"end":self.count}));
        }
        Ok(())
    }
    fn write(&mut self, t: &Task, scene: &Scene, labels: &[(Action, f32, f32)]) -> Result<()> {
        ensure!(scene.moves() == labels.len() && !labels.is_empty());
        if self.count.is_multiple_of(2048) {
            self.flush()?;
            let mut w = BufWriter::new(File::create_new(self.dir.join(self.filename()))?);
            w.write_all(MAGIC)?;
            self.writer = Some(w);
        }
        let w = self.writer.as_mut().unwrap();
        w.write_all(&Sha256::digest(key(&t.root)))?;
        w.write_all(&[
            scene.history_len() as u8,
            scene.len_tokens() as u8,
            labels.len() as u8,
            u8::from(t.id.starts_with("hop-")),
        ])?;
        for &(action, df, dr) in labels {
            w.write_all(&[action as u8])?;
            w.write_all(&df.to_le_bytes())?;
            w.write_all(&dr.to_le_bytes())?;
        }
        for f in scene.values() {
            w.write_all(&f.to_le_bytes())?;
        }
        self.count += 1;
        Ok(())
    }
    pub(super) fn collect(
        &mut self,
        t: &Task,
        mut run: impl FnMut(&dyn Driver) -> Result<Outcome>,
    ) -> Result<()> {
        ensure!(!t.valid, "calibration question in training export");
        self.questions += 1;
        let mut prefix = None;
        loop {
            let trace = Record {
                choices: [prefix, None],
                ..Default::default()
            };
            let base = run(&trace)?;
            let menus = trace.menus.into_inner();
            let states = trace.states.into_inner();
            let eligible = |m: &OptionValue| matches!(m.action, Action::Follow | Action::Verify);
            let turns = if let Some((at, _)) = prefix {
                // Observe the first useful state after a real descent too.
                menus
                    .iter()
                    .enumerate()
                    .skip(at + 1)
                    .filter(|(_, m)| m.iter().any(eligible))
                    .take(1)
                    .map(|(i, _)| i)
                    .collect()
            } else {
                hops::sampled_turns(&menus, true)
            };
            for turn in turns {
                let Some(menu) = menus.get(turn).filter(|m| m.iter().any(eligible)) else {
                    continue;
                };
                let mut labels = vec![];
                for (slot, m) in menu.iter().enumerate() {
                    if !eligible(m) {
                        labels.push((m.action, 0., 0.));
                        continue;
                    }
                    let forced = Record {
                        choices: [prefix, Some((turn, slot))],
                        ..Default::default()
                    };
                    let result = run(&forced)?;
                    ensure!(
                        forced.menus.borrow().get(..=turn) == Some(&menus[..=turn])
                            && forced.states.borrow().get(..=turn) == Some(&states[..=turn]),
                        "attention prefix changed"
                    );
                    self.labels[usize::from(m.action == Action::Verify)] += 1;
                    labels.push((
                        m.action,
                        (result.f1 - base.f1) as f32,
                        (result.reward - base.reward) as f32,
                    ));
                }
                self.write(t, &states[turn], &labels)?;
                self.after_follow += usize::from(prefix.is_some());
            }
            if prefix.is_some() {
                break;
            }
            prefix = menus.iter().take(11).enumerate().find_map(|(i, m)| {
                m.iter()
                    .position(|x| x.action == Action::Follow)
                    .map(|j| (i, j))
            });
            if prefix.is_none() {
                break;
            }
        }
        Ok(())
    }
    pub(super) fn finish(
        mut self,
        r: &Train,
        e5: &Vectors,
        walks: usize,
        paths: Option<&hops::Extra>,
    ) -> Result<()> {
        self.flush()?;
        ensure!(
            self.count > 0 && e5.dimensions == DIM,
            "no usable E5 scenes"
        );
        let m = json!({"format":"S3SCENE1","width":WIDTH_IN,"encoder":e5.model,"states":self.count,
            "walks":walks,"questions":self.questions,"after_follow":self.after_follow,
            "follow":self.labels[0],"verify":self.labels[1],"shards":self.shards,
            "training":digest(&r.training)?,"snapshot":digest(Path::new("inputs.json"))?,
            "policy":digest(&r.weights)?,"agent":digest(&r.agent)?,"transition":digest(&r.transition)?,
            "names":digest(&r.names)?,"paths":paths.map(|x|&x.digest),"vectors":paths.map(|x|&x.embeddings)});
        let mut f = File::create_new(self.dir.join("manifest.json"))?;
        serde_json::to_writer_pretty(&mut f, &m)?;
        println!("{m}");
        Ok(())
    }
}
