//! Read the optional same-snapshot E5 reservoir in lockstep with the seeds.
use super::*;
use std::collections::HashSet;

pub(super) struct Pool(std::io::Lines<BufReader<File>>);
impl Pool {
    pub(super) fn open(path: &PathBuf) -> Result<Self> {
        Ok(Self(BufReader::new(File::open(path)?).lines()))
    }
    pub(super) fn finish(&mut self) -> Result<()> {
        ensure!(self.0.next().is_none(), "extra E5 ranking");
        Ok(())
    }
    pub(super) fn next(&mut self, seed: &Rank, f: &Frontier) -> Result<Vec<Hit>> {
        let wide: Rank = serde_json::from_str(&self.0.next().context("missing E5 ranking")??)?;
        ensure!(
            wide.frontier == seed.frontier
                && wide.model == seed.model
                && wide.id == seed.id
                && wide.hits.len() >= seed.hits.len()
                && wide
                    .hits
                    .iter()
                    .zip(&seed.hits)
                    .all(|(a, b)| a.position == b.position
                        && a.iri == b.iri
                        && a.evidence == b.evidence),
            "inconsistent E5 ranking for {}",
            seed.id
        );
        let mut unique = HashSet::new();
        ensure!(
            wide.hits
                .iter()
                .all(|h| h.score.is_finite() && h.cosine.is_finite() && unique.insert(h.position)),
            "duplicate or invalid hit"
        );
        let mut hits = restore_pool(&wide, f)?;
        // Preserve the frozen prefix (including its original scores).
        for (h, p) in hits.iter_mut().zip(&seed.hits) {
            h.score = p.score;
            h.cosine = p.cosine;
        }
        diversify(&mut hits, seed.hits.len());
        Ok(hits)
    }
}

// Greedy coverage of both endpoints, predicate and direction. No dependence
// on benchmark labels or a vocabulary of question words.
fn diversify(hits: &mut Vec<Hit>, prefix: usize) {
    use oxrdf::Term;
    let mut nodes = HashSet::new();
    let mut directions = HashSet::new();
    for start in 0..hits.len().min(32) {
        if start >= prefix {
            let utility = |h: &Hit| {
                let t = &h.context.statement;
                let mut u = h.cosine;
                for (inv, term) in [(false, &t.subject), (true, &t.object)] {
                    if let Term::NamedNode(n) = term {
                        if !nodes.contains(n) {
                            u += 0.016
                        }
                        if !directions.contains(&(n.clone(), t.predicate.clone(), inv)) {
                            u += 0.024
                        }
                    }
                }
                u
            };
            let best = (start..hits.len())
                .max_by(|&i, &j| {
                    utility(&hits[i])
                        .total_cmp(&utility(&hits[j]))
                        .then_with(|| hits[j].iri.cmp(&hits[i].iri))
                })
                .unwrap();
            hits.swap(start, best);
        }
        let t = &hits[start].context.statement;
        for (inv, term) in [(false, &t.subject), (true, &t.object)] {
            if let Term::NamedNode(n) = term {
                nodes.insert(n.clone());
                directions.insert((n.clone(), t.predicate.clone(), inv));
            }
        }
    }
    hits.truncate(32)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fact(i: usize) -> Hit {
        Hit {
            graph: GRAPH.into(),
            iri: format!("urn:t{i}"),
            score: 0.9,
            cosine: 0.9,
            context: TripleContext {
                statement: statement(&[
                    "<urn:s>".into(),
                    format!("<urn:p{}>", usize::from(i == 40)),
                    format!("\"{i}\""),
                ])
                .unwrap(),
                dependencies: vec![],
                text: String::new(),
            },
        }
    }
    #[test]
    fn wide_selection_preserves_prefix_and_admits_new_relation() {
        let mut a = (0..64).map(fact).collect();
        diversify(&mut a, 10);
        assert_eq!(a.len(), 32);
        for (i, h) in a.iter().take(10).enumerate() {
            assert_eq!(h.iri, format!("urn:t{i}"));
        }
        assert_eq!(a[10].iri, "urn:t40");
        let mut b = (0..64).map(fact).collect();
        diversify(&mut b, 10);
        assert!(a.iter().zip(b).all(|(l, r)| l.iri == r.iri));
    }

    #[test]
    fn pool_checks_snapshot_provenance_and_evidence() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("pool.jsonl");
        let f = Frontier {
            id: "q".into(),
            catalog: "snapshot".into(),
            text: "example".into(),
            facts: vec![["<urn:s>".into(), "<urn:p>".into(), "<urn:o>".into()]],
        };
        let valid = json!({
            "id":"q", "catalog":"snapshot","frontier":"frontier","model":"model",
            "us":1,"passages":1, "hits":[{"iri":"urn:h","position":0,
            "evidence":[0],"score":0.7,"cosine":0.4}]
        });
        let seed: Rank = serde_json::from_value(valid.clone())?;
        for key in [
            "catalog",
            "model",
            "frontier",
            "id",
            "evidence",
            "duplicate",
        ] {
            let mut row = valid.clone();
            match key {
                "evidence" => row["hits"][0]["evidence"] = json!([]),
                "duplicate" => row["hits"] = json!([valid["hits"][0], valid["hits"][0]]),
                _ => row[key] = json!("other"),
            }
            fs::write(&path, row.to_string())?;
            assert!(Pool::open(&path)?.next(&seed, &f).is_err(), "{key}");
        }
        fs::write(&path, format!("{valid}\n{valid}\n"))?;
        let mut pool = Pool::open(&path)?;
        assert_eq!(pool.next(&seed, &f)?.len(), 1);
        assert!(pool.finish().is_err());
        Ok(())
    }
}
