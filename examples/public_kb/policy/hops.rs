//! Build two-hop training targets from a pinned, finite RDF slice. No queries
//! or answer keys from evaluation are used to enumerate paths or rank actions.
use super::*;
use oxrdf::NamedNode;
use s3graph::policy::Step;

type Links = BTreeMap<Step, BTreeSet<String>>;
type Graph = BTreeMap<String, Links>;

fn add(graph: &mut Graph, s: &str, p: &str, o: &str) -> Result<()> {
    for (a, b, inverse) in [(s, o, false), (o, s, true)] {
        if a.starts_with('<') {
            graph
                .entry(a.to_owned())
                .or_default()
                .entry(Step {
                    predicate: p.parse()?,
                    inverse,
                })
                .or_default()
                .insert(b.to_owned());
        }
    }
    Ok(())
}

#[derive(Serialize)]
pub(super) struct Target {
    via: BTreeSet<String>,
    first: String,
    second: String,
}

fn label(edge: &Step) -> String {
    format!("{}{}", if edge.inverse { "^" } else { "" }, edge.predicate)
}

fn question(first: &Step, second: &Step, name: &str) -> String {
    let left = Vocabulary::predicate_text(&first.predicate).to_lowercase();
    let right = Vocabulary::predicate_text(&second.predicate).to_lowercase();
    let via = if first.inverse {
        format!("an entity with {name} as its {left}")
    } else {
        format!("the {left} of {name}")
    };
    if second.inverse {
        format!("Which entities have {via} as their {right}?")
    } else {
        format!("What is the {right} of {via}?")
    }
}

struct Example {
    text: String,
    gold: BTreeSet<String>,
    target: Target,
}

fn enumerate(graph: &Graph, root: &str, excluded: &BTreeSet<String>) -> Result<Vec<Example>> {
    let Some(links) = graph.get(root) else {
        return Ok(vec![]);
    };
    let name = Vocabulary::predicate_text(&root.parse()?);
    let direct: BTreeSet<_> = links.values().flatten().collect();
    let mut examples = vec![];
    for (first, via) in links {
        if via.len() > 2
            || via.contains(root)
            || !excluded.is_disjoint(via)
            || via.iter().any(|v| !graph.contains_key(v))
        {
            continue;
        }
        let mut endings = BTreeMap::<&Step, BTreeSet<String>>::new();
        for v in via {
            for (second, values) in &graph[v] {
                endings
                    .entry(second)
                    .or_default()
                    .extend(values.iter().cloned());
            }
        }
        for (second, gold) in endings {
            // Never drop individual bindings to make a path pass the checks.
            if gold.len() > 5
                || gold.contains(root)
                || !gold.is_disjoint(excluded)
                || gold
                    .iter()
                    .any(|v| direct.contains(v) || !v.starts_with('<'))
            {
                continue;
            }
            let useful: BTreeSet<_> = via
                .iter()
                .filter(|v| graph[*v].contains_key(second))
                .cloned()
                .collect();
            let text = question(first, second, &name);
            examples.push(Example {
                text,
                gold,
                target: Target {
                    first: label(first),
                    second: label(second),
                    via: useful,
                },
            });
        }
    }
    // Deterministic sampling independent of the current policy and its scores.
    examples.sort_by_cached_key(|e| Sha256::digest(&e.text));
    Ok(examples)
}

pub(super) struct Extra {
    pub targets: BTreeMap<String, Target>,
    pub digest: String,
    pub embeddings: String,
}

pub(super) fn extend(
    rows: &mut Vec<(Task, Fact)>,
    expected: &BTreeMap<String, Task>,
    vectors: &mut Vectors,
    source: &Path,
    out: &Path,
) -> Result<Extra> {
    let mut graph = Graph::new();
    scan("training.nt", |s, p, o| add(&mut graph, s, p, o))?;
    let excluded = expected
        .values()
        .filter(|t| t.valid)
        .map(|t| t.root.clone())
        .collect();
    let mut texts: BTreeSet<_> = live::tasks()?
        .iter()
        .map(|t| key(&t.text))
        .chain(expected.values().map(|t| key(&t.text)))
        .collect();
    let mut targets = BTreeMap::new();
    let mut extra = vec![];
    let mut roots = BTreeSet::new();
    let path = out.join("paths.jsonl");
    let mut manifest = BufWriter::new(File::create_new(&path)?);
    for (t, seed) in rows.iter().filter(|(t, _)| !t.valid) {
        if !roots.insert(&t.root) {
            continue;
        }
        let mut used = BTreeSet::new();
        for e in enumerate(&graph, &t.root, &excluded)? {
            if used.contains(&e.target.first) || !texts.insert(key(&e.text)) {
                continue;
            }
            used.insert(e.target.first.clone());
            let task = Task {
                id: format!("hop-{}", extra.len()),
                text: e.text,
                root: t.root.clone(),
                gold: e.gold,
                valid: false,
            };
            writeln!(manifest, "{}", json!({"task":task,"route":e.target}))?;
            targets.insert(task.id.clone(), e.target);
            // Keep the original seed even when it is unrelated to the route.
            extra.push((task, seed.clone()));
            if used.len() == 3 {
                break;
            }
        }
    }
    manifest.flush()?;
    drop(graph);
    ensure!(!extra.is_empty(), "no two-hop training pairs");
    let inputs: Vec<_> = extra.iter().map(|(t, _)| t.text.clone()).collect();
    let encoded = out.join("paths.json");
    if source.extension().is_some_and(|x| x == "json") {
        fs::copy(source, &encoded)?;
    } else {
        encode(&LocalModel::open(source)?, &inputs, &encoded)?;
    }
    let encoded_vectors = Vectors::load(&encoded)?;
    ensure!(
        vectors.model == encoded_vectors.model
            && vectors.dimensions == encoded_vectors.dimensions
            && encoded_vectors.vectors.len() == inputs.len()
            && inputs.iter().all(
                |q| !vectors.vectors.contains_key(q) && encoded_vectors.vectors.contains_key(q)
            ),
        "mismatched training vectors"
    );
    vectors.vectors.extend(encoded_vectors.vectors);
    rows.extend(extra);
    Ok(Extra {
        targets,
        digest: digest(&path)?,
        embeddings: digest(&encoded)?,
    })
}

impl Target {
    pub(super) fn matches(&self, predicate: &NamedNode, inverse: bool, node: &NamedNode) -> bool {
        self.first == format!("{}{predicate}", if inverse { "^" } else { "" })
            && self.via.contains(&node.to_string())
    }
}

// Keep the observed terminal delta intact in logs. The auxiliary target gives
// partial credit for reaching the correct intermediate when the suffix fails.
pub(super) fn gain(base: Outcome, result: Outcome, guided: bool) -> f64 {
    let delta = result.reward - base.reward;
    if guided && result.f1 >= base.f1 {
        delta + (1. - result.f1) * 0.5
    } else {
        delta
    }
}

pub(super) fn sampled_turns(menus: &[Vec<OptionValue>], extra: bool) -> BTreeSet<usize> {
    let mut turns = BTreeSet::from([0, menus.len() / 2, menus.len().saturating_sub(1)]);
    if extra {
        // State sampling uses only legal action types, never route labels.
        turns.extend(
            menus
                .iter()
                .enumerate()
                .filter(|(_, m)| m.iter().any(|v| v.action == Action::Follow))
                .take(2)
                .map(|(i, _)| i),
        );
    }
    turns
}

pub(super) fn audit(
    id: &str,
    target: &Target,
    mut drive: impl FnMut(&dyn Driver, usize, bool) -> Result<(Outcome, Value)>,
    out: &mut impl Write,
) -> Result<()> {
    let mut chosen = BTreeMap::new();
    for (limit, backtrack) in [(64, true), (128, true), (64, false)] {
        let trace = Replay {
            contextual: true,
            target: Some(target),
            ..Default::default()
        };
        let base = drive(&trace, limit, backtrack)?;
        let menus = trace.observed.borrow();
        let offered = trace.useful.borrow();
        if limit == 64 && backtrack {
            let turns = sampled_turns(&menus, true);
            chosen.extend(
                offered
                    .iter()
                    .filter(|((turn, _), _)| turns.contains(turn))
                    .map(|(k, v)| (*k, v.clone())),
            );
            if chosen.is_empty() {
                break;
            }
        }
        for (&(turn, slot), node) in &chosen {
            // Changing the budget can change the search. Require the same
            // action, child and directed predicate for a paired comparison.
            if offered.get(&(turn, slot)) != Some(node) {
                continue;
            }
            let forced = Replay {
                contextual: true,
                force: Some((turn, slot)),
                ..Default::default()
            };
            let outcome = drive(&forced, limit, backtrack)?;
            ensure!(
                forced.observed.borrow().get(..=turn) == Some(&menus[..=turn])
                    && forced.inputs.borrow().get(..=turn) == Some(&trace.inputs.borrow()[..=turn]),
                "audit prefix changed"
            );
            writeln!(
                out,
                "{}",
                json!({"id":id,"turn":turn,"slot":slot,"limit":limit,"backtrack":backtrack,
                "base":base,"outcome":outcome})
            )?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Result<Graph> {
        let mut graph = Graph::new();
        for (s, p, o) in [
            ("a", "p", "b"),
            ("a", "p", "c"),
            ("d", "q", "b"),
            ("e", "q", "c"),
            ("e", "q", "c"),
        ] {
            add(
                &mut graph,
                &format!("<urn:{s}>"),
                &format!("<urn:{p}>"),
                &format!("<urn:{o}>"),
            )?;
        }
        Ok(graph)
    }

    #[test]
    fn inverse_step_unions_all_targets_and_checks_direction() -> Result<()> {
        let graph = fixture()?;
        let examples = enumerate(&graph, "<urn:a>", &BTreeSet::new())?;
        assert_eq!(examples.len(), 1);
        let e = &examples[0];
        assert_eq!(e.gold, BTreeSet::from(["<urn:d>".into(), "<urn:e>".into()]));
        assert_eq!(e.target.second, "^<urn:q>");
        let p = NamedNode::new("urn:p")?;
        let b = NamedNode::new("urn:b")?;
        assert!(e.target.matches(&p, false, &b));
        assert!(!e.target.matches(&p, true, &b));
        assert!(!e.target.matches(&p, false, &p));
        assert_eq!(
            e.text,
            enumerate(&graph, "<urn:a>", &BTreeSet::new())?[0].text
        );
        Ok(())
    }

    #[test]
    fn rejects_shortcuts_and_calibration_nodes_without_trimming() -> Result<()> {
        let mut g = fixture()?;
        for banned in ["<urn:b>", "<urn:e>"] {
            assert!(enumerate(&g, "<urn:a>", &BTreeSet::from([banned.to_owned()]))?.is_empty());
        }
        add(&mut g, "<urn:e>", "<urn:r>", "<urn:a>")?;
        let rows = enumerate(&g, "<urn:a>", &BTreeSet::new())?;
        assert!(rows.is_empty());
        Ok(())
    }

    #[test]
    fn no_credit_for_unproductive_sibling_or_worse_answer() -> Result<()> {
        let mut g = fixture()?;
        g.get_mut("<urn:c>").unwrap().clear();
        let e = enumerate(&g, "<urn:a>", &BTreeSet::new())?.remove(0);
        assert_eq!(e.target.via, BTreeSet::from(["<urn:b>".into()]));
        let zero = Outcome::default();
        let win = Outcome {
            f1: 1.,
            reward: 1.,
            ..zero
        };
        assert_eq!(gain(zero, zero, true), 0.5);
        assert_eq!(gain(zero, zero, false), 0.);
        assert_eq!(gain(win, zero, true), -1.);
        assert_eq!(gain(zero, win, true), 1.);
        Ok(())
    }
}
