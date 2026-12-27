//! Public English DBpedia experiment only. The database server has no network
//! handler for SERVICE. This example sends read-only requests to one endpoint.
use super::*;
use oxrdf::{Literal, NamedNode, Term};
use rayon::prelude::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    sync::Mutex,
    time::{Duration, Instant},
};

const ENDPOINT: &str = "https://dbpedia.org/sparql";
const ROOT: &str = "http://dbpedia.org/resource/";
const ENGLISH: &str = "423fb92d055c2e6c166e6d2f5943fbe3b3f5d80fd220ea72ea9d1da6349a5f1a";
pub(super) fn tasks() -> Result<Vec<shortlist::Question>> {
    ensure!(
        hex::encode(Sha256::digest(fs::read("english.json")?)) == ENGLISH,
        "use the public QALD-9 English export"
    );
    shortlist::tasks()
}

fn cache_path(query: &str) -> std::path::PathBuf {
    Path::new("responses").join(format!(
        "{}.json",
        hex::encode(Sha256::digest(query.as_bytes()))
    ))
}

struct Endpoint {
    client: reqwest::blocking::Client,
    next: Mutex<Instant>,
    pool: rayon::ThreadPool,
}
impl Endpoint {
    fn new() -> Result<Self> {
        fs::create_dir_all("responses")?;
        Ok(Self {
            client: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(25))
                .redirect(reqwest::redirect::Policy::none())
                .user_agent("s3graph-db QALD research (https://github.com/lupuszr/s3graph)")
                .build()?,
            next: Mutex::new(Instant::now()),
            pool: rayon::ThreadPoolBuilder::new().num_threads(5).build()?,
        })
    }
    fn neighbors(&self, iri: &str, outgoing: bool, cached_only: bool) -> Result<Option<Value>> {
        let var = if outgoing { "s" } else { "o" };
        let values = format!(
            "SELECT ?s ?p ?o WHERE {{ VALUES ?{var} {{ {iri} }} ?s ?p ?o . {RELATIONS} }} LIMIT 256"
        );
        let bound = if outgoing {
            format!("SELECT ({iri} AS ?s) ?p ?o WHERE {{ {iri} ?p ?o . {RELATIONS} }} LIMIT 256")
        } else {
            let relations = RELATIONS.replace("?o", iri);
            format!("SELECT ?s ?p ({iri} AS ?o) WHERE {{ ?s ?p {iri} . {relations} }} LIMIT 256")
        };
        if cache_path(&values).is_file() {
            return self.request(&values).map(Some);
        }
        if cached_only && !cache_path(&bound).is_file() {
            return Ok(None);
        }
        self.request(&bound).map(Some)
    }

    fn request(&self, query: &str) -> Result<Value> {
        let key = hex::encode(Sha256::digest(query.as_bytes()));
        let path = cache_path(query);
        if path.is_file() {
            let v: Value = serde_json::from_slice(&fs::read(path)?)?;
            ensure!(v["query"] == query);
            return Ok(v);
        }
        let start = Instant::now();
        let mut url = reqwest::Url::parse(ENDPOINT)?;
        url.query_pairs_mut()
            .append_pair("query", query)
            .append_pair("format", "application/sparql-results+json");
        let mut last = None;
        for attempt in 1..=3 {
            if attempt > 1 {
                std::thread::sleep(Duration::from_secs(1 << attempt));
            }
            {
                let mut next = self.next.lock().unwrap();
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
                *next = Instant::now() + Duration::from_millis(350);
            }
            let res = match self.client.get(url.clone()).send() {
                Ok(r) => r,
                Err(e) => {
                    last = Some(e.without_url().to_string());
                    continue;
                }
            };
            if res.status().is_server_error() || res.status().as_u16() == 429 {
                last = Some(res.status().to_string());
                if res.status().as_u16() == 429 {
                    let delay = res
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
                        .unwrap_or(20);
                    *self.next.lock().unwrap() = Instant::now() + Duration::from_secs(delay);
                }
                continue;
            }
            let headers = res.headers();
            ensure!(
                !headers.contains_key("x-sparql-maxrows")
                    && !headers.contains_key("x-sql-state")
                    && !headers.contains_key("x-sql-message"),
                "partial DBpedia results for {key}"
            );
            let date = headers
                .get("date")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let status = res.status();
            let mut bytes = Vec::new();
            res.take(16 * 1024 * 1024).read_to_end(&mut bytes)?;
            ensure!(
                status.is_success(),
                "{status} {}",
                String::from_utf8_lossy(&bytes[..bytes.len().min(180)])
            );
            let data: Value = serde_json::from_slice(&bytes)?;
            ensure!(
                data["results"]["bindings"]
                    .as_array()
                    .is_some_and(|a| a.len() < 10000)
                    || data["boolean"].is_boolean(),
                "missing or incomplete answers"
            );
            let record = json!({"query":query,"elapsed_us":start.elapsed().as_micros(),"attempts":attempt,"bytes":bytes.len(),"date":date,"data":data});
            let mut tmp = tempfile::NamedTempFile::new_in("responses")?;
            serde_json::to_writer(&mut tmp, &record)?;
            tmp.persist(path)?;
            return Ok(record);
        }
        anyhow::bail!("DBpedia request {key} failed after retries {last:?}")
    }
    fn batch(&self, qs: &[String]) -> Result<Vec<Value>> {
        let results = self
            .pool
            .install(|| qs.par_iter().map(|q| self.request(q)).collect::<Vec<_>>());
        results.into_iter().collect()
    }
}

fn term(v: &Value) -> Result<Term> {
    let s = v["value"].as_str().context("value")?;
    Ok(match v["type"].as_str() {
        Some("uri") => NamedNode::new(s)?.into(),
        Some("literal" | "typed-literal") => {
            if let Some(l) = v["xml:lang"].as_str() {
                Literal::new_language_tagged_literal(s, l)?
            } else if let Some(dt) = v["datatype"].as_str() {
                Literal::new_typed_literal(s, NamedNode::new(dt)?)
            } else {
                Literal::new_simple_literal(s)
            }
        }
        .into(),
        _ => anyhow::bail!("unsupported term"),
    })
}

fn rows(v: &Value) -> Result<&Vec<Value>> {
    v["data"]["results"]["bindings"]
        .as_array()
        .context("SELECT bindings")
}
fn titles(text: &str) -> Vec<(usize, usize, String)> {
    let words: Vec<_> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    shortlist::spans(text)
        .into_iter()
        .map(|(a, b, _)| (a, b, format!("<{ROOT}{}>", words[a..b].join("_"))))
        .collect()
}

const RELATIONS: &str = r#"FILTER((STRSTARTS(STR(?p),"http://dbpedia.org/ontology/") || STRSTARTS(STR(?p),"http://dbpedia.org/property/") || ?p = <http://xmlns.com/foaf/0.1/homepage>) && !STRSTARTS(STR(?p),"http://dbpedia.org/ontology/wikiPage") && (!isLiteral(?o) || lang(?o) = "" || langMatches(lang(?o),"en")))"#;

pub fn candidates(cached_only: bool) -> Result<()> {
    let started = Instant::now();
    let tasks = tasks()?;
    let api = Endpoint::new()?;
    let mentions = tasks
        .iter()
        .flat_map(|q| titles(&q.text))
        .map(|t| t.2)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    eprintln!("{} title spans", mentions.len());
    let links=mentions.chunks(28).map(|chunk|format!("SELECT DISTINCT ?entity ?root WHERE {{ VALUES ?entity {{ {} }} ?entity <http://www.w3.org/2000/01/rdf-schema#label> ?label . OPTIONAL {{ ?entity <http://dbpedia.org/ontology/wikiPageRedirects> ?root }} }}",chunk.join(" "))).collect::<Vec<_>>();
    ensure!(
        !cached_only || links.iter().all(|q| cache_path(q).is_file()),
        "missing title responses"
    );
    let mut linked = BTreeMap::new();
    for row in api.batch(&links)? {
        for r in rows(&row)? {
            let title = term(&r["entity"])?.to_string();
            let real = if r["root"].is_null() {
                title.clone()
            } else {
                term(&r["root"])?.to_string()
            };
            if real.starts_with(&format!("<{ROOT}")) {
                linked.insert(title, real);
            }
        }
    }
    let mut ids = BTreeSet::new();
    let mut links = BTreeMap::new();
    for q in &tasks {
        let mut covered = BTreeSet::new();
        let mut roots = BTreeSet::new();
        for (a, b, title) in titles(&q.text) {
            if !(a..b).any(|i| covered.contains(&i))
                && let Some(entity) = linked.get(&title)
            {
                covered.extend(a..b);
                roots.insert(entity.clone());
                ids.insert(entity.clone());
            }
        }
        links.insert(q.id.clone(), roots);
    }
    fs::write("links.json", serde_json::to_vec_pretty(&links)?)?;
    eprintln!(
        "{} entities, {} questions linked",
        ids.len(),
        links.values().filter(|v| !v.is_empty()).count()
    );
    let mut pool = BTreeSet::new();
    let mut facts = BTreeSet::new();
    let mut rejected = 0usize;
    let mut capped = 0usize;
    let mut missing = Vec::new();
    let all: Vec<_> = ids.into_iter().collect();
    for chunk in all.chunks(150) {
        let responses = api
            .pool
            .install(|| {
                (0..chunk.len() * 2)
                    .into_par_iter()
                    .map(|i| api.neighbors(&chunk[i / 2], i % 2 == 0, cached_only))
                    .collect::<Vec<_>>()
            })
            .into_iter()
            .collect::<Result<Vec<_>>>()?;
        for (i, response) in responses.chunks(2).enumerate() {
            let mut by_predicate = BTreeMap::<String, BTreeSet<String>>::new();
            for (direction, r) in response.iter().enumerate() {
                let Some(r) = r else {
                    missing
                        .push(json!({"entity":chunk[i],"bound":(["subject","object"][direction])}));
                    continue;
                };
                let triples = rows(r)?;
                capped += usize::from(triples.len() == 256);
                for t in triples {
                    let (Ok(Term::NamedNode(s)), Ok(Term::NamedNode(p)), Ok(o)) =
                        (term(&t["s"]), term(&t["p"]), term(&t["o"]))
                    else {
                        rejected += 1;
                        continue;
                    };
                    let fact = format!("{s} {p} {o} .\n");
                    if fact.len() > 2048 {
                        rejected += 1;
                        continue;
                    }
                    facts.insert(fact.clone());
                    by_predicate.entry(p.to_string()).or_default().insert(fact);
                }
            }
            // Interleave predicates to avoid spending the entire passage budget on a hub.
            let mut groups = by_predicate
                .into_values()
                .map(|g| g.into_iter())
                .collect::<Vec<_>>();
            let mut chosen = 0;
            loop {
                let before = chosen;
                for group in &mut groups {
                    if let Some(row) = group.next() {
                        pool.insert(row);
                        chosen += 1;
                    }
                    if chosen >= 96 {
                        break;
                    }
                }
                if chosen == before || chosen >= 96 {
                    break;
                }
            }
        }
        eprintln!("{} facts, {} vector candidates", facts.len(), pool.len());
    }
    let report = json!({"titles":mentions.len(),"entities":all.len(),"linked_questions":links.values().filter(|v|!v.is_empty()).count(),"rejected":rejected,"at_limit":capped,"missing_probes":missing,"candidate_count":pool.len(),"facts":facts.len(),"duration_s":started.elapsed().as_secs_f64()});
    fs::write("pool.nt", pool.into_iter().collect::<String>())?;
    fs::write("edges.nt", facts.into_iter().collect::<String>())?;
    fs::write("acquisition.json", serde_json::to_vec_pretty(&report)?)?;
    eprintln!("{report}");
    Ok(())
}

// Remove only the two internal graph wrappers from the generated algebra.
// In particular a private graph name or a nested remote SERVICE is invalid.
fn full_graph(query: &str) -> Result<String> {
    use spargebra::{
        Query, SparqlParser,
        algebra::{AggregateExpression, AggregateFunction, Expression as E, GraphPattern as G},
        term::NamedNodePattern,
    };
    fn ungraph(p: &mut G) -> Result<()> {
        match p {
            G::Bgp { .. } => {}
            G::Join { left, right } => {
                ungraph(left)?;
                ungraph(right)?;
            }
            G::Filter {
                inner,
                expr: E::Not(test),
            } if matches!(test.as_ref(),E::SameTerm(a,b) if matches!(a.as_ref(),E::Variable(_))&&matches!(b.as_ref(),E::NamedNode(_)|E::Literal(_))) => {
                ungraph(inner)?
            }
            G::Extend {
                inner,
                expression: E::Variable(v),
                ..
            } => {
                // spargebra assigns a fresh internal name on each COUNT parse.
                // Bind the same stable name in the group and its projection.
                if let G::Group { aggregates, .. } = inner.as_mut() {
                    ensure!(aggregates.len() == 1 && aggregates[0].0 == *v);
                    *v = oxrdf::Variable::new("itemCount")?;
                    aggregates[0].0 = v.clone();
                }
                ungraph(inner)?;
            }
            G::Group {
                inner, aggregates, ..
            } if matches!(
                aggregates.as_slice(),
                [(
                    _,
                    AggregateExpression::FunctionCall {
                        name: AggregateFunction::Count,
                        expr: E::Variable(_),
                        distinct: true
                    }
                )]
            ) =>
            {
                ungraph(inner)?
            }
            G::Project { inner, .. } | G::Distinct { inner } => ungraph(inner)?,
            G::Graph {
                name: NamedNodePattern::NamedNode(g),
                inner,
            } if matches!(g.as_str(), "urn:dbpedia:facts" | "urn:dbpedia:neighbors") => {
                ungraph(inner)?;
                *p = *std::mem::replace(inner, Box::new(G::Bgp { patterns: vec![] }));
            }
            _ => anyhow::bail!("unexpected plan operator"),
        }
        Ok(())
    }
    let mut q = SparqlParser::new().parse_query(query)?;
    match &mut q {
        Query::Select {
            pattern,
            dataset: None,
            ..
        }
        | Query::Ask {
            pattern,
            dataset: None,
            ..
        } => ungraph(pattern)?,
        _ => anyhow::bail!("expected generated SELECT or ASK"),
    }
    Ok(q.to_string())
}

fn result(v: &Value) -> Result<BTreeSet<String>> {
    if let Some(b) = v["data"]["boolean"].as_bool() {
        return Ok(BTreeSet::from([Literal::from(b).to_string()]));
    }
    rows(v)?
        .iter()
        .map(|r| Ok(term(&r["answer"])?.to_string()))
        .collect()
}

pub fn execute(trace: &str, output: &Path) -> Result<()> {
    use std::io::Write;
    let tasks = tasks()?;
    let api = Endpoint::new()?;
    let mut inputs = read_plans(trace)?;
    ensure!(inputs.len() == tasks.len());
    let mut queries = BTreeSet::new();
    for t in &tasks {
        let v = inputs.get_mut(&t.id).context("missing plan row")?;
        if let Some(q) = v["query"].as_str() {
            let expanded = full_graph(q)?;
            queries.insert(expanded.clone());
            v["endpoint_query"] = json!(expanded);
        }
    }
    let mut responses = BTreeMap::new();
    let queries = queries.into_iter().collect::<Vec<_>>();
    for chunk in queries.chunks(24) {
        let output = api
            .pool
            .install(|| chunk.par_iter().map(|q| api.request(q)).collect::<Vec<_>>());
        for (q, r) in chunk.iter().zip(output) {
            responses.insert(q.as_str(), r);
        }
        eprintln!("{}/{} distinct queries", responses.len(), queries.len());
    }
    let mut out = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(output)?;
    for t in tasks {
        let mut row = inputs.remove(&t.id).unwrap();
        row["local_answers"] = row["answers"].take();
        row["answers"] = json!([]);
        row["status"] = json!("abstain");
        if let Some(q) = row["endpoint_query"].as_str() {
            let response = responses[q].as_ref();
            match response
                .map_err(|e| anyhow::anyhow!("{e:#}"))
                .and_then(|r| Ok((r, result(r)?)))
            {
                Ok((r, values)) => {
                    row["answers"] = json!(values);
                    row["status"] = json!("ok");
                    for key in ["bytes", "attempts", "date", "elapsed_us"] {
                        row[key] = r[key].clone();
                    }
                }
                Err(e) => {
                    row["status"] = json!("error");
                    row["error"] = json!(e.to_string());
                }
            }
        }
        writeln!(out, "{row}")?;
    }
    Ok(())
}

fn read_plans(trace: &str) -> Result<BTreeMap<String, Value>> {
    let mut inputs = BTreeMap::new();
    for line in BufReader::new(fs::File::open(trace)?).lines() {
        let row: Value = serde_json::from_str(&line?)?;
        if row["mode"] == "auto" {
            ensure!(
                inputs
                    .insert(row["id"].as_str().context("id")?.to_owned(), row)
                    .is_none()
            );
        }
    }
    Ok(inputs)
}

pub fn archive_patterns(traces: &[String]) -> Result<()> {
    use std::io::Write;
    let mut out = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open("questions.jsonl")?;
    for trace in traces {
        for (id, row) in read_plans(trace)? {
            if let Some(plan) = row["query"].as_str() {
                writeln!(out, "{}", json!({"id":id,"sparql":full_graph(plan)?}))?;
            }
        }
    }
    Ok(())
}

pub fn archive_plans(trace: &str, output: &Path) -> Result<()> {
    use s3graph::{query::Answer, reader::Reader, store::Local};
    use std::io::Write;
    let pin = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let mut reader = Reader::open(Box::new(Local("data".into())), &pin, Default::default())?;
    let mut inputs = read_plans(trace)?;
    let mut out = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(output)?;
    for t in tasks()? {
        let mut row = inputs.remove(&t.id).context("missing plan")?;
        row = json!({"id":t.id,"mode":"auto","us":row["us"],"query":row["query"],"answers":[]});
        if let Some(q) = row["query"].as_str() {
            let text = full_graph(q)?;
            reader.replay();
            let start = Instant::now();
            let values = match reader.query(&text).with_context(|| text.clone())? {
                Answer::Select { rows, .. } => rows
                    .into_iter()
                    .map(|r| r[0].clone().context("unbound"))
                    .collect::<Result<BTreeSet<_>>>()?,
                Answer::Ask(b) => BTreeSet::from([Literal::from(b).to_string()]),
                _ => anyhow::bail!("unexpected answer"),
            };
            row["archive_us"] = json!(start.elapsed().as_micros());
            row["answers"] = json!(values);
            row["archive_query"] = json!(text);
        }
        writeln!(out, "{row}")?;
    }
    ensure!(inputs.is_empty());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserve_query_semantics_and_literal_text() -> Result<()> {
        let q = r#"SELECT DISTINCT (?item AS ?answer) WHERE {
           GRAPH <urn:dbpedia:facts> { <urn:a> <urn:p> ?via }
           GRAPH <urn:dbpedia:neighbors> { ?item <urn:q> ?via }
           FILTER(!sameTerm(?item,"GRAPH <urn:dbpedia:facts>"))
        }"#;
        let result = full_graph(q)?;
        ensure!(
            result.contains("DISTINCT")
                && result.matches("GRAPH").count() == 1
                && result.contains("?via")
        );
        let count = full_graph(
            "SELECT (COUNT(DISTINCT ?item) AS ?answer) WHERE { GRAPH <urn:dbpedia:facts> { <urn:a> <urn:p> ?item } }",
        )?;
        ensure!(count.contains("COUNT(DISTINCT ?item)") && count.contains("?itemCount"));
        for invalid in [
            "ASK {SERVICE <https://example.org> {?s ?p ?o}}",
            "ASK {GRAPH <urn:private> {?s ?p ?o}}",
            "ASK { ?s ?p ?o FILTER EXISTS { SERVICE <https://example.org> { ?s ?p ?o } } }",
            "DROP ALL",
        ] {
            ensure!(full_graph(invalid).is_err());
        }
        Ok(())
    }
}
