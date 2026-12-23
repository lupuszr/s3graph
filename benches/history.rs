#[path = "support/history.rs"]
mod history;
fn main() -> anyhow::Result<()> {
    let Some(mode) = std::env::args().nth(1).filter(|s| !s.starts_with('-')) else {
        return Ok(());
    };
    history::bench(&mode, s3graph::tx::Database::update)
}
