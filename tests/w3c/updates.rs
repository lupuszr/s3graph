//! Compare the entire graph store, including empty named graphs, against
//! the expected Turtle files listed in each UpdateEvaluationTest.
use super::{File, PathBuf, RdfFormat, RdfParser, Triple, fs, graph};
use anyhow::{Context, Result, ensure};
use oxrdf::{Graph, Term};
use s3graph::{
    query::Answer,
    tx::{Database, Snapshot},
};
use std::{collections::BTreeMap, path::Path};

const BASE: &str = "https://example.org/fixtures/";
type State = BTreeMap<String, Graph>;
struct Fixtures {
    dir: PathBuf,
    manifest: Vec<Triple>,
}
fn turtle(path: &Path) -> Result<Vec<Triple>> {
    Ok(RdfParser::from_format(RdfFormat::Turtle)
        .with_base_iri(BASE)?
        .rename_blank_nodes()
        .for_reader(File::open(path)?)
        .map(|q| q.map(Triple::from))
        .collect::<Result<Vec<_>, _>>()?)
}
impl Fixtures {
    fn objects(&self, s: &Term, p: &str) -> Vec<Term> {
        self.manifest
            .iter()
            .filter(|t| Term::from(t.subject.clone()) == *s && t.predicate.as_str().ends_with(p))
            .map(|t| t.object.clone())
            .collect()
    }
    fn one(&self, s: &Term, p: &str) -> Result<Term> {
        let mut v = self.objects(s, p);
        ensure!(v.len() == 1, "expected one {p} for {s}");
        Ok(v.pop().unwrap())
    }
    fn path(&self, t: &Term) -> Result<PathBuf> {
        let Term::NamedNode(n) = t else {
            anyhow::bail!("expected fixture IRI")
        };
        let name = n.as_str().strip_prefix(BASE).context("unexpected IRI")?;
        ensure!(!name.contains('/') && !name.starts_with('.'));
        Ok(self.dir.join(name))
    }
    fn state(&self, s: &Term) -> Result<State> {
        let mut state = State::new();
        let mut default = vec![];
        for file in self.objects(s, "#data") {
            default.extend(turtle(&self.path(&file)?)?)
        }
        state.insert(String::new(), graph(default));
        for g in self.objects(s, "#graphData") {
            let Term::Literal(label) = self.one(&g, "#label")? else {
                anyhow::bail!("expected graph name")
            };
            let content = self.path(&self.one(&g, "#graph")?)?;
            ensure!(
                state
                    .insert(label.value().to_string(), graph(turtle(&content)?))
                    .is_none()
            );
        }
        Ok(state)
    }
    fn run(&self, test: &Term) -> Result<()> {
        let input = self.one(test, "#action")?;
        let expected = self.state(&self.one(test, "#result")?)?;
        let update = fs::read_to_string(self.path(&self.one(&input, "#request")?)?)?;
        let tmp = tempfile::tempdir()?;
        let db = Database::local(tmp.path())?;
        let mut tx = db.begin("initial")?;
        for (name, data) in self.state(&input)? {
            let mut text = String::from("INSERT DATA {");
            if !name.is_empty() {
                tx.apply(&format!("CREATE GRAPH <{name}>"))?;
                text += &format!(" GRAPH <{name}> {{");
            }
            for triple in &data {
                text += &format!(" {triple} .")
            }
            if !name.is_empty() {
                text.push('}')
            }
            text.push('}');
            tx.apply(&text)?;
        }
        tx.commit()?;
        db.update("request", &update)?;
        for id in ["request", "packed", "compacted"] {
            if id == "packed" {
                db.pack(id, s3graph::tx::DEFAULT_OBJECT_BYTES)?;
            }
            if id == "compacted" {
                db.compact(id)?;
            }
            let actual = read(&db.snapshot(None)?)?;
            ensure!(
                actual == expected,
                "{id} mismatch: {actual:?} vs {expected:?}"
            );
        }
        Ok(())
    }
}
fn read(snap: &Snapshot) -> Result<State> {
    let mut state = State::new();
    for name in std::iter::once("").chain(snap.reader.catalog.graphs.iter().map(String::as_str)) {
        let pattern = if name.is_empty() {
            "?s ?p ?o".to_owned()
        } else {
            format!("GRAPH <{name}> {{ ?s ?p ?o }}")
        };
        let Answer::Graph(data) =
            snap.query(&format!("CONSTRUCT {{ ?s ?p ?o }} WHERE {{ {pattern} }}"))?
        else {
            anyhow::bail!("expected graph")
        };
        let triples = data
            .iter()
            .map(|s| s.parse::<Triple>())
            .collect::<Result<Vec<_>, _>>()?;
        state.insert(name.to_owned(), graph(triples));
    }
    Ok(state)
}
#[test]
#[ignore = "set W3C_SUITE to the pinned rdf-tests checkout"]
fn official_updates() -> Result<()> {
    let suite = PathBuf::from(std::env::var("W3C_SUITE")?);
    let pin = std::process::Command::new("git")
        .current_dir(&suite)
        .args(["rev-parse", "HEAD"])
        .output()?;
    ensure!(String::from_utf8(pin.stdout)?.trim() == "03a6561af4a7e4ef782b00a37716ec1f8d3b76b3");
    let mut count = 0;
    let mut errors = Vec::new();
    for group in [
        "basic-update",
        "clear",
        "delete",
        "delete-data",
        "delete-insert",
        "delete-where",
        "drop",
    ] {
        let dir = suite.join("sparql/sparql11").join(group);
        let manifest = turtle(&dir.join("manifest.ttl"))?;
        let fixtures = Fixtures { dir, manifest };
        for t in &fixtures.manifest {
            if t.predicate.as_str().ends_with("#type")
                && matches!(&t.object,Term::NamedNode(n) if n.as_str().ends_with("#UpdateEvaluationTest"))
            {
                let name = Term::from(t.subject.clone());
                if let Err(e) = fixtures.run(&name) {
                    errors.push(format!("{name} {e:#}"))
                } else {
                    println!("update {name} PASS");
                    count += 1;
                }
            }
        }
    }
    ensure!(
        errors.is_empty(),
        "{count} passed, failures: {}",
        errors.join("\n")
    );
    assert_eq!(count, 61);
    Ok(())
}
