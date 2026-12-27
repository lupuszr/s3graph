//! Precompute only names from the published ontology, the available anchor
//! frontiers or training observations. No test answers or test SPARQL.
use super::*;
use oxrdf::{Term, vocab::rdfs};

#[derive(clap::Args)]
pub struct Prepare {
    passage: PathBuf,
    output: PathBuf,
    /// Observations from training only. Without this, use the inference frontier.
    #[arg(long)]
    train: Option<PathBuf>,
}
pub fn prepare(args: Prepare) -> Result<()> {
    let mut words = BTreeSet::new();
    let mut add = |name: &str| {
        let label = name
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
            .join(" ");
        if !label.is_empty() && label.len() <= 100 {
            words.insert(label);
        }
    };
    for s in schema()? {
        if matches!(
            s.predicate.as_ref(),
            rdfs::DOMAIN | rdfs::RANGE | rdfs::SUB_CLASS_OF
        ) && let Term::NamedNode(n) = s.object
        {
            add(&Vocabulary::predicate_text(&n));
        }
    }
    if let Some(file) = args.train {
        for row in BufReader::new(File::open(file)?).lines() {
            let item: Value = serde_json::from_str(&row?)?;
            if item["valid"] != false {
                continue;
            }
            for menu in item["menus"].as_array().context("menus")? {
                let req = &menu["input"];
                if let Some(focus) = req["context"]["focus"].as_str() {
                    add(focus)
                }
                for p in req["paths"].as_array().context("paths")? {
                    if let Some((_, name)) = p.as_str().context("path")?.split_once(" (example ")
                        && let Some((v, _)) = name.rsplit_once(", ")
                    {
                        add(v);
                    }
                }
            }
            for row in item["binary"].as_array().context("votes")? {
                for p in row["input"]["facts"].as_array().context("facts")? {
                    if let Some((l, r)) = p.as_str().context("fact")?.split_once(" — ")
                        && let Some((_, o)) = r.split_once(" → ")
                    {
                        add(l);
                        add(o);
                    }
                }
            }
        }
    } else {
        let anchor: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
        let hash = digest(Path::new(INPUT))?;
        for_rank(&anchor, &hash, |_, _, _, row, hits| {
            for hit in hits {
                let t = &hit.context.statement;
                for term in [&t.subject, &t.object] {
                    if let Term::NamedNode(n) = term {
                        add(&Vocabulary::predicate_text(n));
                    }
                }
            }
            // The frontier has already been read during retrieval.
            for [s, _, o] in &row.facts {
                for v in [s, o] {
                    if let Ok(n) = v.parse::<oxrdf::NamedNode>() {
                        add(&Vocabulary::predicate_text(&n));
                    }
                }
            }
            Ok(())
        })?;
    }
    let names: Vec<_> = words.into_iter().collect();
    eprintln!("encoding {} distinct local labels", names.len());
    let encoder = LocalModel::open(args.passage)?;
    let us = encode(&encoder, &names, &args.output)?;
    println!(
        "{}",
        json!({"encoder":encoder.model(),"count":names.len(),"us":us,"sha":digest(&args.output)?})
    );
    Ok(())
}
