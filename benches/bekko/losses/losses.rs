//! Offline evaluation on a pinned slice. No answer key is used during replay.
use super::*;
use s3graph::query::Answer;
use spargebra::algebra::GraphPattern;

fn direct(q: &Query) -> Option<[String; 3]> {
    let Query::Select { pattern, .. } = q else {
        return None;
    };
    let mut g = pattern;
    while let GraphPattern::Distinct { inner }
    | GraphPattern::Reduced { inner }
    | GraphPattern::Project { inner, .. } = g
    {
        g = inner;
    }
    let GraphPattern::Bgp { patterns } = g else {
        return None;
    };
    let [p] = patterns.as_slice() else {
        return None;
    };
    Some([
        p.subject.to_string(),
        p.predicate.to_string(),
        p.object.to_string(),
    ])
}

fn execute(db: &Dataset, q: &Query) -> Result<Answers> {
    let mut set = BTreeSet::new();
    match evaluator().prepare(q).execute(db)? {
        QueryResults::Boolean(v) => {
            set.insert(v.to_string());
        }
        QueryResults::Solutions(rows) => {
            for row in rows {
                let row = row?;
                let mut it = row.values().iter().flatten();
                if let Some(v) = it.next() {
                    ensure!(it.next().is_none(), "multi-column projection");
                    set.insert(qa_metrics::key(&v.to_string())?);
                }
            }
        }
        _ => anyhow::bail!("expected SELECT or ASK"),
    }
    Ok(set)
}
fn endpoints<'a>(facts: impl IntoIterator<Item = &'a Fact>) -> Result<Answers> {
    let mut set = Answers::new();
    for [s, _, o] in facts {
        set.insert(qa_metrics::key(s)?);
        set.insert(qa_metrics::key(o)?);
    }
    Ok(set)
}
fn expand<'a>(nodes: &Answers, facts: &'a [Fact]) -> Vec<&'a Fact> {
    facts
        .iter()
        .filter(|[s, _, o]| nodes.contains(s) || nodes.contains(o))
        .collect()
}

pub(crate) fn run(path: &Path) -> Result<()> {
    let pin: Anchor = serde_json::from_slice(&fs::read("data/pin.json")?)?;
    let rd = reader(&pin, false)?;
    let Answer::Select { vars, rows } =
        rd.query("SELECT ?s ?p ?o WHERE { GRAPH <urn:dbpedia:facts> { ?s ?p ?o } }")?
    else {
        anyhow::bail!("snapshot scan")
    };
    ensure!(vars.len() == 3 && rows.len() == 51551);
    let mut db = Dataset::new();
    let mut all = vec![];
    let named = GraphName::NamedNode(oxrdf::NamedNode::new(GRAPH)?);
    for r in rows {
        let [Some(s), Some(p), Some(o)]: [Option<String>; 3] =
            r.try_into().ok().context("triple")?
        else {
            anyhow::bail!("unbound term")
        };
        let mut quad = Quad::new(
            NamedOrBlankNode::try_from(s.parse::<oxrdf::Term>()?)?,
            p.parse::<oxrdf::NamedNode>()?,
            o.parse::<oxrdf::Term>()?,
            GraphName::DefaultGraph,
        );
        db.insert(quad.as_ref());
        quad.graph_name = named.clone();
        db.insert(quad.as_ref());
        all.push([s, p, o]);
    }
    all.sort();
    all.dedup();
    ensure!(all.len() == 51551);
    let terms = endpoints(&all)?;
    fs::write("triples.json", serde_json::to_vec(&all)?)?;
    let data = qald::data()?;
    let mut out = BufWriter::new(File::create_new("reference.jsonl")?);
    for_rank(&pin, &digest(Path::new(INPUT))?, |idx, task, r, row, _| {
        let entry = &data[idx];
        ensure!(task.id == entry["id"]);
        let gold = qald::expected(&entry["answers"][0])?;
        let (q, repaired) = reference(entry)?;
        let top: Vec<_> = r.hits.iter().map(|h| &row.facts[h.position]).collect();
        let roots: Answers = top
            .iter()
            .flat_map(|t| [&t[0], &t[2]])
            .filter(|n| n.starts_with('<'))
            .cloned()
            .collect();
        let one = expand(&roots, &all);
        let step: Answers = one
            .iter()
            .flat_map(|t| [&t[0], &t[2]])
            .filter(|n| n.starts_with('<'))
            .cloned()
            .collect();
        let two = expand(&step, &all);
        let grade = |pred: &Answers| qa_metrics::grade_set(pred, &gold);
        let reach = |pred: &Answers| gold.intersection(pred).count();
        let mut reference = serde_json::Map::new();
        let mut mentions = serde_json::Map::new();
        for (key, items) in [
            ("candidates", row.facts.iter().collect::<Vec<_>>()),
            ("anchors", top),
            ("one", one),
            ("two", two),
        ] {
            reference.insert(key.into(), grade(&evaluate(&q, items.iter().copied())?));
            mentions.insert(key.into(), json!(reach(&endpoints(items)?)));
        }
        let full = execute(&db, &q)?;
        reference.insert("slice".into(), grade(&full));
        mentions.insert("slice".into(), json!(reach(&terms)));
        let v = json!({"id":task.id,"text":task.text,"direct":direct(&q),"ask":matches!(q,Query::Ask{..}),"repaired":repaired,"gold":gold,"roots":roots,"reference":reference,"mentions":mentions,"candidates":row.facts.len(),"anchors":r.hits.len()});
        writeln!(out, "{v}")?;
        Ok(())
    })?;
    out.flush()?;
    // Evaluate each distinct proposed path on the same slice independently of
    // the planner. No untrusted external SPARQL is sent to another provider.
    let mut plans = Answers::new();
    for line in BufReader::new(File::open(path)?).lines() {
        let line = line?;
        let Some(s) = line.strip_prefix("AUDIT ") else {
            continue;
        };
        let row: Value = serde_json::from_str(s)?;
        if let Some(q) = row["query"].as_str() {
            plans.insert(q.to_owned());
        }
        if let Some(choices) = row["choices"].as_array() {
            for c in choices {
                if let Some(q) = c["query"].as_str() {
                    plans.insert(q.to_owned());
                }
            }
        }
    }
    let mut f = BufWriter::new(File::create_new("plans.jsonl")?);
    eprintln!("{} distinct queries", plans.len());
    for text in plans {
        let q = SparqlParser::new().parse_query(&text)?;
        let answers = execute(&db, &q)?;
        writeln!(f, "{}", json!({"query":text,"answers":answers}))?;
    }
    f.flush()?;
    Ok(())
}

// Some QALD reference queries cast literals to dates. The default evaluator
// has no xsd:date constructor. Register one for offline grading only.
pub(super) fn evaluator() -> QueryEvaluator {
    use oxrdf::{Literal, Term, vocab::xsd};
    use oxsdatatypes::{Date, DateTime};
    QueryEvaluator::new().with_custom_function(xsd::DATE.into_owned(), |args| {
        let [Term::Literal(t)] = args else {
            return None;
        };
        let value = match t.datatype() {
            xsd::DATE | xsd::STRING => t.value().parse::<Date>().ok()?,
            xsd::DATE_TIME => Date::try_from(t.value().parse::<DateTime>().ok()?).ok()?,
            _ => return None,
        };
        Some(Literal::new_typed_literal(value.to_string(), xsd::DATE).into())
    })
}
