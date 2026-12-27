use super::*;
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// The model name must identify immutable weights, preprocessing and revision.
/// Return one vector per input, in order. The inputs may contain source literals.
pub trait Embedder: Send + Sync {
    fn model(&self) -> &str;
    fn dimensions(&self) -> usize;
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>>;
}

pub(super) fn norm(dim: usize, v: &[f32]) -> Result<f64> {
    ensure!(dim != 0 && dim == v.len(), "embedding dimension mismatch");
    let n = v.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>().sqrt();
    ensure!(n > 0. && n.is_finite(), "nonfinite or zero embedding");
    Ok(n)
}

/// Precomputed vectors keyed by exact prepared text or exact question.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vectors {
    pub model: String,
    pub dimensions: usize,
    pub vectors: BTreeMap<String, Vec<f32>>,
}
impl Vectors {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let v: Self = serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(path)?))?;
        v.validate()?;
        Ok(v)
    }
    fn validate(&self) -> Result<()> {
        validate_model(&self.model, self.dimensions)?;
        for v in self.vectors.values() {
            norm(self.dimensions, v)?;
        }
        Ok(())
    }
}
pub(super) fn validate_model(id: &str, dim: usize) -> Result<()> {
    ensure!(
        !id.trim().is_empty() && id.len() <= u16::MAX as usize,
        "invalid model ID"
    );
    ensure!(
        (1..=u16::MAX as usize).contains(&dim),
        "invalid model dimension"
    );
    Ok(())
}
impl Embedder for Vectors {
    fn model(&self) -> &str {
        &self.model
    }
    fn dimensions(&self) -> usize {
        self.dimensions
    }
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        texts
            .iter()
            .map(|t| {
                self.vectors
                    .get(*t)
                    .cloned()
                    .context("missing precomputed text")
            })
            .collect()
    }
}

/// Trusted local executable configured by the operator. No shell, network
/// client or executable selection by SPARQL. Send [] to discover the model.
pub struct LocalModel {
    path: PathBuf,
    model: String,
    dim: usize,
}
impl LocalModel {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().canonicalize()?;
        let meta = Self::run(&path, &[])?;
        Ok(Self {
            path,
            model: meta.model,
            dim: meta.dimensions,
        })
    }
    fn run(path: &Path, texts: &[&str]) -> Result<Vectors> {
        let mut child = Command::new(path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let sent = serde_json::to_writer(child.stdin.take().unwrap(), texts);
        let output = child.wait_with_output()?;
        sent?;
        ensure!(output.status.success(), "local model failed");
        let v: Vectors = serde_json::from_slice(&output.stdout)?;
        v.validate()?;
        Ok(v)
    }
}
impl Embedder for LocalModel {
    fn model(&self) -> &str {
        &self.model
    }
    fn dimensions(&self) -> usize {
        self.dim
    }
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        let v = Self::run(&self.path, texts)?;
        ensure!(
            v.model == self.model && v.dimensions == self.dim,
            "local model changed"
        );
        v.embed(texts)
    }
}
impl Database {
    /// Configure before cloning or opening any snapshots. Multiple revisions
    /// can coexist so historical queries can still use their original model.
    pub fn with_embedder(mut self, provider: impl Embedder + 'static) -> Result<Self> {
        validate_model(provider.model(), provider.dimensions())?;
        let db =
            Arc::get_mut(&mut self.0).context("configure models before sharing the database")?;
        ensure!(
            !db.models.contains_key(provider.model()),
            "duplicate model ID"
        );
        db.models
            .insert(provider.model().into(), Arc::new(provider));
        Ok(self)
    }
}
