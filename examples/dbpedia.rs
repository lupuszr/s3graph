//! Run the real DBpedia retrieval benchmark. See examples/projection/dbpedia/README.md.
use anyhow::{Context, Result, ensure};
use oxrdf::{NamedNode, Term, vocab::rdfs};
use oxrdfio::{RdfFormat, RdfParser};
use s3graph::tx::Database;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    fs,
    path::Path,
};

const DBO: &str = "http://dbpedia.org/ontology/";
const DBR: &str = "http://dbpedia.org/resource/";
const TASKS: &str = include_str!("projection/dbpedia/tasks.tsv");
const SCHEMA: &str = "urn:dbpedia:ontology";
const GRAPH: &str = "urn:dbpedia:facts";

#[derive(Debug, Serialize, Deserialize)]
struct Question {
    language: String,
    question: String,
    subject: String,
    predicate: String,
    object: String,
}
fn prepare(dir: &Path) -> Result<()> {
    let root = dir.join("db");
    ensure!(!root.exists(), "refusing to overwrite a database");
    let parser = RdfParser::from_format(RdfFormat::NTriples);
    let mut labels = BTreeMap::new();
    for row in parser.clone().for_slice(&fs::read(dir.join("labels.nt"))?) {
        let row = row?;
        if let (oxrdf::NamedOrBlankNode::NamedNode(name), Term::Literal(l)) =
            (row.subject, row.object)
            && row.predicate.as_ref() == rdfs::LABEL
            && l.language() == Some("en")
        {
            labels.insert(name, l);
        }
    }
    let mut by_subject = BTreeMap::<NamedNode, BTreeSet<(NamedNode, NamedNode)>>::new();
    let slice = fs::read(dir.join("slice.nt"))?;
    ensure!(
        hex::encode(Sha256::digest(&slice))
            == "e45aaed809f7294289faf2e8fbca707f7fcd81e3b672ad70d3be9ca48fa1fcb1"
    );
    for row in parser.clone().for_slice(&slice) {
        let row = row?;
        let (oxrdf::NamedOrBlankNode::NamedNode(s), Term::NamedNode(o)) = (row.subject, row.object)
        else {
            continue;
        };
        if row.predicate.as_str().starts_with(DBO)
            && s.as_str().starts_with(DBR)
            && o.as_str().starts_with(DBR)
        {
            by_subject.entry(s).or_default().insert((row.predicate, o));
        }
    }
    let mut chosen = BTreeSet::new();
    let mut questions = vec![];
    let mut templates = String::new();
    for task in TASKS.lines() {
        let [rel, en, sr, template]: [&str; 4] =
            task.split('\t').collect::<Vec<_>>().try_into().unwrap();
        let p = NamedNode::new(format!("{DBO}{rel}"))?;
        writeln!(
            templates,
            "{p} <urn:s3graph:vector:template> {} <{SCHEMA}> .",
            oxrdf::Literal::new_simple_literal(template)
        )?;
        let mut candidates = vec![];
        for (s, edges) in &by_subject {
            if !(2..=12).contains(&edges.len())
                || chosen.contains(s)
                || !labels.contains_key(s)
                || !edges.iter().all(|(_, o)| labels.contains_key(o))
            {
                continue;
            }
            let mut objects = edges.iter().filter(|(pred, _)| pred == &p);
            if let Some((_, o)) = objects.next()
                && objects.next().is_none()
                && s != o
            {
                candidates.push((Sha256::digest(s.as_str()), s, o));
            }
        }
        candidates.sort_unstable_by_key(|x| x.0);
        ensure!(
            candidates.len() >= 10,
            "only {} eligible for {rel}",
            candidates.len()
        );
        for (idx, (_, s, o)) in candidates.into_iter().take(10).enumerate() {
            chosen.insert(s.clone());
            if idx % 2 == 1 {
                continue;
            }
            for (lang, pattern) in [("en", en), ("sr", sr)] {
                questions.push(Question {
                    language: lang.into(),
                    question: pattern.replace('@', labels[s].value()),
                    subject: s.to_string(),
                    predicate: p.to_string(),
                    object: o.to_string(),
                });
            }
        }
    }
    let mut terms = BTreeSet::new();
    let mut facts = String::new();
    let mut relations = 0;
    for s in &chosen {
        terms.insert(s);
        for (p, o) in &by_subject[s] {
            terms.insert(o);
            writeln!(facts, "{s} {p} {o} <{GRAPH}> .")?;
            relations += 1;
        }
    }
    for t in &terms {
        writeln!(facts, "{t} {} {} <{GRAPH}> .", rdfs::LABEL, labels[*t])?;
    }
    let schema = fs::read(dir.join("dbpedia_2016-10.nt"))?;
    ensure!(
        hex::encode(Sha256::digest(&schema))
            == "2f0dc5b3f9fc570716e11d3428fb2a5468b1aae73b2903c1067feb28e26672f3"
    );
    let mut ontology = String::new();
    let mut english = String::new();
    for row in parser.for_slice(&schema) {
        let row = row?;
        let line = format!(
            "{} {} {} <{SCHEMA}> .\n",
            row.subject, row.predicate, row.object
        );
        ontology.push_str(&line);
        if !matches!(&row.object, Term::Literal(l) if l.language().is_some_and(|lang| lang!="en")) {
            english.push_str(&line);
        }
    }
    let db = Database::local(root)?;
    // The same RDF graph is present in all versions. Only the ontology varies.
    for (id, data) in [
        ("full", ontology.as_str()),
        ("templates", templates.as_str()),
        ("english", english.as_str()),
    ] {
        let mut t = db.begin(id)?;
        match id {
            "full" => t.insert_nquads(facts.as_bytes())?,
            "english" => t.apply("CLEAR GRAPH <urn:dbpedia:ontology>")?,
            _ => {}
        }
        t.insert_nquads(data.as_bytes())?;
        let v = t.commit()?.version;
        eprintln!("{id} version {v} with {} input rows", data.lines().count());
    }
    fs::write(
        dir.join("questions.json"),
        serde_json::to_vec_pretty(&questions)?,
    )?;
    fs::write(dir.join("facts.nq"), &facts)?;
    eprintln!(
        "{} subjects, {relations} relations, {} labels, {} questions, facts sha256 {}",
        chosen.len(),
        terms.len(),
        questions.len(),
        hex::encode(Sha256::digest(facts.as_bytes()))
    );
    Ok(())
}
#[derive(Serialize)]
struct Outcome {
    rank: usize,
    score: f64,
    best: usize,
    subject_rank: usize,
    relation_only_rank: usize,
    within_subject_rank: usize,
    within_predicate_rank: usize,
    label_first: bool,
}

fn summarize(results: &[&Outcome]) -> serde_json::Value {
    let hits = |k| results.iter().filter(|r| r.rank <= k).count();
    let n = results.len();
    let mut ranks = results.iter().map(|r| r.rank).collect::<Vec<_>>();
    ranks.sort_unstable();
    serde_json::json!({
        "n":n, "hit1":hits(1), "hit3":hits(3), "hit10":hits(10),
        "subject1":results.iter().filter(|r|r.subject_rank==1).count(),
        "subject10":results.iter().filter(|r|r.subject_rank<=10).count(),
        "relation_only1":results.iter().filter(|r|r.relation_only_rank==1).count(),
        "relation_only10":results.iter().filter(|r|r.relation_only_rank<=10).count(),
        "within_subject1":results.iter().filter(|r|r.within_subject_rank==1).count(),
        "within_predicate1":results.iter().filter(|r|r.within_predicate_rank==1).count(),
        "label_first":results.iter().filter(|r|r.label_first).count(),
        "median_rank":(ranks[(n-1)/2]+ranks[n/2]) as f64/2.,
        "mrr":ranks.iter().map(|&r|1./r as f64).sum::<f64>()/n as f64
    })
}

fn measure(dir: &Path, executable: &Path) -> Result<()> {
    use s3graph::tx::projection::{Embedder, LocalModel};
    use serde_json::json;
    let model = LocalModel::open(executable)?;
    let raw = fs::read(dir.join("questions.json"))?;
    ensure!(
        hex::encode(Sha256::digest(&raw))
            == "0bb6556316325513042b6fe69d20aea14147e48c6dbdedb344cdbd219a304023",
        "question set changed"
    );
    let questions: Vec<Question> = serde_json::from_slice(&raw)?;
    ensure!(questions.len() == 100);
    let mut qvec = vec![];
    for chunk in questions.chunks(64) {
        qvec.extend(
            model.embed(
                &chunk
                    .iter()
                    .map(|q| q.question.as_str())
                    .collect::<Vec<_>>(),
            )?,
        );
    }
    ensure!(qvec.len() == questions.len());
    let facts = fs::read_to_string(dir.join("facts.nq"))?;
    let digest = hex::encode(Sha256::digest(facts.as_bytes()));
    ensure!(digest == "e0fb2c4ada7cc49bfd60eeee203a8853110bad04b2a826bce95dcff7769e8f5a");
    let ids: BTreeMap<_, _> = facts.lines().enumerate().map(|(i, t)| (t, i)).collect();
    ensure!(ids.len() == 1341);
    let db = Database::local(dir.join("db"))?;
    let s = db.snapshot(None)?;
    let version = s.version;
    let mut report = BTreeMap::new();
    for p in s.projections()? {
        let name = p
            .name
            .strip_prefix("urn:rank:")
            .context("unexpected projection")?;
        ensure!(p.graph == GRAPH && p.triples == ids.len() && p.model == model.model());
        let snapshot = db.snapshot(Some(version))?;
        let mut outcomes = Vec::new();
        let mut text_bytes = 0;
        let mut index = BTreeMap::new();
        for (i, (q, vector)) in questions.iter().zip(&qvec).enumerate() {
            let hits = snapshot.search_vector(&p.name, model.model(), vector, ids.len())?;
            ensure!(hits.len() == ids.len());
            if i == 0 {
                for h in &hits {
                    let t = &h.context.statement;
                    let key = format!("{} {} {} <{}> .", t.subject, t.predicate, t.object, h.graph);
                    let id = *ids.get(key.as_str()).context("candidate mismatch")?;
                    ensure!(index.insert(h.iri.clone(), id).is_none());
                    text_bytes += h.context.text.len();
                }
                ensure!(index.values().collect::<BTreeSet<_>>().len() == ids.len());
            }
            let answer = format!("{} {} {} <{GRAPH}> .", q.subject, q.predicate, q.object);
            let target = ids[answer.as_str()];
            let rank = hits
                .iter()
                .position(|h| index[&h.iri] == target)
                .context("missing target")?;
            let expected = &hits[rank].context.statement;
            let subject_rank = hits
                .iter()
                .position(|h| h.context.statement.subject == expected.subject)
                .context("missing subject")?;
            // Diagnostics only. The primary ranking never uses answer keys.
            let higher = || hits[..rank].iter().map(|h| &h.context.statement);
            let relation_only_rank = 1 + higher()
                .filter(|t| t.predicate.as_ref() != rdfs::LABEL)
                .count();
            let within_subject_rank =
                1 + higher().filter(|t| t.subject == expected.subject).count();
            let within_predicate_rank = 1 + higher()
                .filter(|t| t.predicate == expected.predicate)
                .count();
            outcomes.push(Outcome {
                rank: rank + 1,
                best: index[&hits[0].iri],
                score: hits[rank].score,
                subject_rank: subject_rank + 1,
                relation_only_rank,
                within_subject_rank,
                within_predicate_rank,
                label_first: hits[0].context.statement.predicate.as_ref() == rdfs::LABEL,
            });
        }
        let all = summarize(&outcomes.iter().collect::<Vec<_>>());
        let lang = |lang: &str| {
            summarize(
                &outcomes
                    .iter()
                    .zip(&questions)
                    .filter_map(|(x, q)| (q.language == lang).then_some(x))
                    .collect::<Vec<_>>(),
            )
        };
        eprintln!("{name} {all}");
        report.insert(name.to_owned(),json!({
            "all":all,"en":lang("en"),"sr":lang("sr"),"outcomes":outcomes,
            "ontology_version":p.ontology_version,"vectors":p.vectors,"bytes":p.bytes,"text_bytes":text_bytes
        }));
    }
    ensure!(!report.is_empty());
    let output = json!({
        "model":model.model(),"dimensions":model.dimensions(),"facts_sha256":digest,
        "candidates":ids.len(),"questions":questions,"runs":report
    });
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let dir = args.next().context("provide the input directory")?;
    let dir = Path::new(&dir);
    if let Some(model) = args.next() {
        measure(dir, Path::new(&model))
    } else {
        prepare(dir)
    }
}
