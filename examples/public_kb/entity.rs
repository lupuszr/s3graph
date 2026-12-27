use super::*;
use oxrdf::Literal;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::str::FromStr;
const ABSTRACTS: &str = "2015-10-short_abstracts_en.ttl.bz2";
const LABELS: &str = "2015-10-labels_en.ttl.bz2";
fn tokens(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|s| {
        !matches!(
            *s,
            "" | "a"
                | "an"
                | "of"
                | "by"
                | "what"
                | "the"
                | "for"
                | "in"
                | "and"
                | "with"
                | "who"
                | "which"
                | "to"
                | "from"
                | "on"
                | "was"
                | "is"
                | "are"
                | "where"
                | "when"
                | "do"
                | "how"
                | "did"
                | "or"
                | "that"
                | "as"
                | "has"
                | "at"
                | "does"
                | "were"
                | "i"
                | "me"
                | "can"
                | "you"
                | "give"
                | "list"
                | "all"
        )
    })
}
pub fn retrieve() -> Result<()> {
    let mut vocab = HashMap::new();
    let raw = fs::read_to_string("queries-v2.txt")?;
    let mut questions = vec![];
    for line in raw.lines() {
        let (id, q) = line.split_once('\t').context("query")?;
        let mut words = vec![];
        for token in tokens(&q.to_lowercase()) {
            let n = vocab.len();
            let t = *vocab.entry(token.to_owned()).or_insert(n);
            if !words.contains(&t) {
                words.push(t)
            }
        }
        questions.push((id, q, words));
    }
    ensure!(questions.len() == 467);
    // Only retain documents with a label and a short abstract. Index term
    // frequencies only for the vocabulary needed by the workload.
    let mut docs: HashMap<Box<str>, u32> = HashMap::with_capacity(4_800_000);
    scan(ABSTRACTS, |s, _, _| {
        docs.insert(s.into(), u32::MAX);
        Ok(())
    })?;
    let mut titles = vec![];
    scan(LABELS, |s, _, o| {
        if let Some(i) = docs.get_mut(s)
            && *i == u32::MAX
        {
            *i = titles.len() as u32;
            titles.push(Literal::from_str(o)?.value().to_owned());
        }
        Ok(())
    })?;
    eprintln!("{} abstracts, {} labeled", docs.len(), titles.len());
    let mut index = vec![Vec::<(u32, u32)>::new(); vocab.len()];
    let mut dl = vec![0u32; titles.len()];
    let mut tf = vec![0; vocab.len()];
    let mut touched = Vec::new();
    scan(ABSTRACTS, |s, _, o| {
        let i = docs[s];
        if i == u32::MAX || dl[i as usize] != 0 {
            return Ok(());
        }
        let title = &titles[i as usize];
        let body = o
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix("\"@en"))
            .context("abstract format")?;
        let len = &mut dl[i as usize];
        for (text, weight) in [(title.as_str(), 3), (body, 1)] {
            for tok in tokens(&text.to_lowercase()) {
                *len += weight;
                if let Some(&j) = vocab.get(tok) {
                    if tf[j] == 0 {
                        touched.push(j)
                    }
                    tf[j] += weight;
                }
            }
        }
        for j in touched.drain(..) {
            index[j].push((i, std::mem::take(&mut tf[j])));
        }
        Ok(())
    })?;
    let n = titles.len() as f64;
    let avg = dl.iter().map(|&x| x as f64).sum::<f64>() / n;
    let mut scores = vec![0f64; titles.len()];
    let mut keep = HashSet::new();
    let mut runs = vec![];
    for (id, q, words) in questions {
        let mut matches = vec![];
        for word in words {
            let posting = &index[word];
            let idf = ((n + 1.) / (posting.len() as f64 + 0.5)).ln();
            for &(i, count) in posting {
                let sc = &mut scores[i as usize];
                if *sc == 0. {
                    matches.push(i)
                }
                let freq = count as f64;
                *sc += idf * freq * 2.2 / (freq + 1.2 * (0.25 + 0.75 * dl[i as usize] as f64 / avg))
            }
        }
        let cmp = |a: &u32, b: &u32| {
            scores[*b as usize]
                .total_cmp(&scores[*a as usize])
                .then(a.cmp(b))
        };
        if matches.len() > 100 {
            matches.select_nth_unstable_by(100, cmp);
        }
        let k = matches.len().min(100);
        matches[..k].sort_unstable_by(cmp);
        keep.extend(matches[..k].iter().copied());
        runs.push((id, q, matches[..k].to_vec()));
        for i in matches {
            scores[i as usize] = 0.;
        }
    }
    let uris: HashMap<_, _> = docs
        .into_iter()
        .filter_map(|(s, i)| keep.contains(&i).then_some((i, s)))
        .collect();
    let out: Vec<_> = runs
        .iter()
        .map(|(id, q, ids)| {
            let rank: Vec<_> = ids.iter().map(|i| &uris[i]).collect();
            json!({"id":id,"query":q,"rank":rank})
        })
        .collect();
    fs::write(
        "bm25.json",
        serde_json::to_vec(&json!({"entities":titles.len(),"runs":out}))?,
    )?;
    let mut passages = std::collections::BTreeMap::new();
    let top: HashMap<_, _> = runs
        .iter()
        .flat_map(|r| r.2.iter().take(20))
        .map(|i| (&*uris[i], &titles[*i as usize]))
        .collect();
    scan(ABSTRACTS, |s, _, o| {
        if let Some(title) = top.get(s) {
            let text = Literal::from_str(o)?;
            let snippet = text
                .value()
                .split_whitespace()
                .take(48)
                .collect::<Vec<_>>()
                .join(" ");
            passages.insert(s.to_string(), format!("{title}. {snippet}"));
        }
        Ok(())
    })?;
    ensure!(passages.len() == top.len());
    fs::write("passages.json", serde_json::to_vec(&passages)?)?;
    eprintln!("{} questions, {} passages", runs.len(), passages.len());
    Ok(())
}
use s3graph::{
    query::Answer,
    tx::{
        Database,
        projection::{Embedder, LocalModel, ProjectionSpec, VectorEncoding},
    },
};
use serde_json::Value;
use std::{collections::BTreeMap, fmt::Write as _, time::Instant};
pub fn project(adapter: &str) -> Result<()> {
    let now = Instant::now();
    let provider = LocalModel::open(adapter)?;
    let model = provider.model().to_owned();
    ensure!(!Path::new("entities").exists(), "choose a fresh database");
    let db = Database::local("entities")?.with_embedder(provider)?;
    let docs: BTreeMap<String, String> = serde_json::from_slice(&fs::read("passages.json")?)?;
    let mut request = String::from(
        r#"INSERT DATA { GRAPH <urn:schema> { <http://www.w3.org/2000/01/rdf-schema#comment> <http://www.w3.org/2000/01/rdf-schema#label> "description" . } GRAPH <urn:entities> { "#,
    );
    for (iri, snippet) in docs {
        writeln!(
            request,
            "{iri} {} {} .",
            oxrdf::vocab::rdfs::COMMENT,
            Literal::new_simple_literal(snippet)
        )?;
    }
    request.push_str("} }");
    db.update("seed", &request)?;
    eprintln!("seeded in {:?}", now.elapsed());
    let report = db.put_projection_with_encoding(
        "e5",
        ProjectionSpec {
            name: "urn:rank",
            graph: "urn:entities",
            ontology: "urn:schema",
            ontology_version: 1,
            model: &model,
        },
        VectorEncoding::Int8,
    )?;
    let snap = db.snapshot(None)?;
    let projection = snap.projections()?.pop().context("projection")?;
    let result = json!({"projection":projection,"embedded":report.embedded,"seconds":now.elapsed().as_secs_f64()});
    eprintln!("{result}");
    fs::write("projection.json", serde_json::to_vec_pretty(&result)?)?;
    Ok(())
}
pub fn rerank(adapter: &str) -> Result<()> {
    use std::io::Write;
    let db = Database::local("entities")?.with_embedder(LocalModel::open(adapter)?)?;
    let mut snap = db.snapshot(None)?;
    let input: Value = serde_json::from_slice(&fs::read("bm25.json")?)?;
    let mut output = fs::File::create("rerank.jsonl")?;
    for row in input["runs"].as_array().unwrap() {
        let first: Vec<_> = row["rank"]
            .as_array()
            .unwrap()
            .iter()
            .take(20)
            .map(|x| x.as_str().unwrap())
            .collect();
        let filter = first.join(",");
        let q = Literal::new_simple_literal(row["query"].as_str().unwrap());
        let query = format!(
            r#"PREFIX vec: <urn:s3graph:vector:>
 SELECT ?s ?score WHERE {{ SERVICE vec:search {{
 ?hit vec:projection <urn:rank>; vec:query {q}; vec:candidates vec:all;
 vec:topK 20; vec:subject ?s; vec:graph ?g; vec:score ?score .
 FILTER EXISTS {{ GRAPH ?g {{ ?s <http://www.w3.org/2000/01/rdf-schema#comment> ?text . FILTER(?s IN ({filter})) }} }}
 }} }} ORDER BY DESC(?score) ?s"#
        );
        snap.reader.replay();
        let now = Instant::now();
        let Answer::Select { rows, .. } = snap.query(&query)? else {
            anyhow::bail!("expected SELECT")
        };
        let us = now.elapsed().as_micros();
        let rank: Vec<_> = rows.iter().map(|r| r[0].as_deref().unwrap()).collect();
        ensure!(
            rank.len() == first.len()
                && rank.iter().collect::<HashSet<_>>() == first.iter().collect::<HashSet<_>>(),
            "changed candidate set for {}",
            row["id"]
        );
        let v = snap.reader.metrics().vector.context("missing search")?;
        ensure!(v.searches == 1);
        writeln!(
            output,
            "{}",
            json!({"id":row["id"],"rank":rank,"us":us,"probes":v.probes,"cosines":v.cosines,"rdf_rows":v.rdf_rows})
        )?;
    }
    Ok(())
}
