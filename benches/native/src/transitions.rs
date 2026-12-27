//! Isolated RustFS for the 150-question transition experiment.
use crate::*;

#[derive(Args)]
pub struct Options {
    /// Directory with the pinned small RDF graph, filters and ranked anchors.
    prepared: PathBuf,
    payload: PathBuf,
    runtime: PathBuf,
    model: PathBuf,
    /// A new run name. Each order creates a separate subdirectory.
    name: String,
    #[arg(long)]
    rustfs: PathBuf,
    #[arg(long)]
    public_kb: PathBuf,
}

pub fn run(opts: Options) -> Result<()> {
    let db = store::Store::new(Engine::Rustfs, Some(&opts.rustfs))?;
    let result = (|| -> Result<()> {
        let data = opts.prepared.join("data");
        ensure!(
            json_file(&data.join("pin.json"))?["sha256"]
                == "40f669e9e4e5c5b476a7267406ebc688ac018f31ca8b6846eda69a48af994b89",
            "unexpected control"
        );
        ensure!(
            !opts.name.is_empty()
                && opts
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
        println!("{}", db.stage(&data)?);
        for (order, reverse) in [("forward", "0"), ("reverse", "1")] {
            let mut cmd = Command::new("node");
            db.env(&mut cmd);
            let status = cmd
                .arg(repo().join("benches/bekko/deliberation/run.mjs"))
                .arg(&opts.prepared)
                .arg(&opts.payload)
                .arg(&opts.runtime)
                .arg(format!("{}-{order}", opts.name))
                .args(["small", "rustfs", "--transitions"])
                .env("PUBLIC_KB_BIN", opts.public_kb.canonicalize()?)
                .env("QA_BUCKET", &db.vars["RFC226_BUCKET"])
                .env("QA_PREFIX", &db.vars["HG_PREFIX"])
                .env("S3GRAPH_TRANSITION", opts.model.canonicalize()?)
                .env("S3GRAPH_REVERSE", reverse)
                .status()?;
            ensure!(status.success(), "failed {order} pass");
        }
        Ok(())
    })();
    println!("{}", db.finish()?);
    result
}
