#![cfg(feature = "lateral")]
use anyhow::Result;
use oxrdf::{Dataset, GraphName, NamedNode, Quad, Variable};
use s3graph::spareval::{QueryEvaluator, QueryResults};
use spargebra::SparqlParser;
use sparopt::algebra::{GraphPattern as G, JoinAlgorithm};

fn bag(result: QueryResults<'_>) -> Result<Vec<Vec<Option<String>>>> {
    let QueryResults::Solutions(rows) = result else {
        panic!("expected SELECT")
    };
    let mut bag = rows
        .map(|r| {
            Ok(r?
                .values()
                .iter()
                .map(|v| v.as_ref().map(ToString::to_string))
                .collect())
        })
        .collect::<Result<Vec<_>>>()?;
    bag.sort();
    Ok(bag)
}

#[test]
fn planner_override_keeps_composite_keys_and_duplicates() -> Result<()> {
    let mut db = Dataset::new();
    for (p, o) in [
        ("urn:a", "urn:1"),
        ("urn:a", "urn:2"),
        ("urn:a", "urn:3"),
        ("urn:b", "urn:1"),
        ("urn:b", "urn:2"),
    ] {
        let quad = Quad::new(
            NamedNode::new("urn:x")?,
            NamedNode::new(p)?,
            NamedNode::new(o)?,
            GraphName::DefaultGraph,
        );
        db.insert(quad.as_ref());
    }
    let q = SparqlParser::new()
        .parse_query("SELECT ?x ?absent WHERE { ?x <urn:a> ?y . ?x <urn:b> ?y }")?;
    let eval = QueryEvaluator::new();
    let expected = bag(eval.prepare(&q).execute(&db)?)?;
    assert_eq!(expected.len(), 2);
    assert_eq!(expected[0], expected[1]);
    assert_eq!(expected[0][1], None);
    let mut calls = 0;
    let actual = eval.prepare(&q).execute_with_planner(&db, |_| {
        calls += 1;
        None
    })?;
    assert_eq!(calls, 1);
    assert_eq!(bag(actual)?, expected);
    let override_plan = |root: &G| {
        let G::Project { variables, inner } = root else {
            panic!()
        };
        let G::Join { left, right, .. } = inner.as_ref() else {
            panic!()
        };
        Some(G::Project {
            variables: variables.clone(),
            inner: Box::new(G::join(
                *right.clone(),
                *left.clone(),
                JoinAlgorithm::HashBuildLeftProbeRight {
                    keys: vec![Variable::new_unchecked("y"), Variable::new_unchecked("x")],
                },
            )),
        })
    };
    let (answer, explanation) = eval.prepare(&q).explain_with_planner(&db, override_plan);
    assert_eq!(bag(answer?)?, expected);
    let mut json = Vec::new();
    explanation.write_in_json(&mut json)?;
    assert!(String::from_utf8(json)?.contains("keys = ?y, ?x"));
    assert_eq!(
        bag(eval.prepare(&q).execute_with_planner(&db, override_plan)?)?,
        expected
    );
    assert_eq!(
        bag(eval
            .prepare(&q)
            .execute_with_planner(Packed(&db), override_plan)?)?,
        expected
    );
    let raw = QueryEvaluator::new().without_optimizations();
    assert_eq!(
        bag(raw
            .prepare(&q)
            .execute_with_planner(&db, |_| panic!("disabled"))?)?,
        expected
    );
    let ask = SparqlParser::new().parse_query("ASK {}")?;
    assert!(matches!(
        eval.prepare(&ask)
            .execute_with_planner(&db, |_| panic!("not a SELECT"))?,
        QueryResults::Boolean(true)
    ));
    Ok(())
}

// Every legal physical tree for a four-edge star, with one
// variable shared. Oriented hash and single-leaf lateral joins are distinct.
fn trees(mask: u32, leaves: &[G], key: &Variable) -> Vec<G> {
    if mask.is_power_of_two() {
        return vec![leaves[mask.trailing_zeros() as usize].clone()];
    }
    let mut plans = vec![];
    for a in 1..mask {
        if a & !mask != 0 {
            continue;
        }
        let b = mask ^ a;
        for l in trees(a, leaves, key) {
            for r in trees(b, leaves, key) {
                plans.push(G::join(
                    l.clone(),
                    r.clone(),
                    JoinAlgorithm::HashBuildLeftProbeRight {
                        keys: vec![key.clone()],
                    },
                ));
                if b.is_power_of_two() {
                    plans.push(G::lateral(l.clone(), r));
                }
            }
        }
    }
    plans
}

#[test]
fn all_physical_star_trees_preserve_solution_multiplicity() -> Result<()> {
    let mut db = Dataset::new();
    for n in 0..4 {
        for i in 0..=n % 2 {
            let q = Quad::new(
                NamedNode::new("urn:key")?,
                NamedNode::new(format!("urn:p{n}"))?,
                NamedNode::new(format!("urn:o{i}"))?,
                GraphName::DefaultGraph,
            );
            db.insert(q.as_ref());
        }
    }
    let parser = SparqlParser::new();
    let mut leaves = vec![];
    let mut body = String::new();
    let evaluator = QueryEvaluator::new();
    for n in 0..4 {
        let edge = format!("?x <urn:p{n}> ?v{n} . ");
        body.push_str(&edge);
        let q = parser
            .clone()
            .parse_query(&format!("SELECT ?x WHERE {{ {edge} }}"))?;
        let spargebra::Query::Select { pattern, .. } = q else {
            panic!()
        };
        let G::Project { inner, .. } = G::from(&pattern) else {
            panic!()
        };
        leaves.push(*inner);
        if n == 0 {
            continue;
        }
        let q = parser
            .clone()
            .parse_query(&format!("SELECT ?x WHERE {{ {body} }}"))?;
        let expected = bag(evaluator.prepare(&q).execute(&db)?)?;
        assert_eq!(
            expected,
            vec![vec![Some("<urn:key>".to_owned())]; 1 << ((n + 1) / 2)]
        );
        let key = Variable::new("x")?;
        for tree in trees((1 << (n + 1)) - 1, &leaves, &key) {
            let plan = G::Project {
                inner: Box::new(tree),
                variables: vec![key.clone()],
            };
            let actual = evaluator
                .prepare(&q)
                .execute_with_planner(&db, |_| Some(plan.clone()))?;
            assert_eq!(bag(actual)?, expected);
            let packed = evaluator
                .prepare(&q)
                .execute_with_planner(Packed(&db), |_| Some(plan))?;
            assert_eq!(bag(packed)?, expected);
        }
    }
    Ok(())
}

// Make every distinct term hash to the same bucket. A composite hash hit
// still requires full binding compatibility, even for dictionary IDs.
#[derive(Clone, PartialEq, Eq)]
struct Collision(oxrdf::Term);
impl std::hash::Hash for Collision {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u8(0);
    }
}
struct Packed<'a>(&'a Dataset);
impl<'a> s3graph::spareval::QueryableDataset<'a> for Packed<'a> {
    const PACKED_HASH_JOIN: bool = true;
    type InternalTerm = Collision;
    type Error = std::convert::Infallible;

    fn internalize_term(&self, term: oxrdf::Term) -> Result<Collision, Self::Error> {
        Ok(Collision(term))
    }

    fn externalize_term(&self, term: Collision) -> Result<oxrdf::Term, Self::Error> {
        Ok(term.0)
    }

    fn internal_quads_for_pattern(
        &self,
        s: Option<&Collision>,
        p: Option<&Collision>,
        o: Option<&Collision>,
        g: Option<Option<&Collision>>,
    ) -> impl Iterator<Item = Result<s3graph::spareval::InternalQuad<Collision>, Self::Error>> + use<'a>
    {
        assert!(matches!(g, Some(None)));
        let bindings = [s, p, o].map(|v| v.cloned());
        self.0.iter().filter_map(move |q| {
            let terms = [
                Collision(q.subject.into_owned().into()),
                Collision(q.predicate.into_owned().into()),
                Collision(q.object.into_owned()),
            ];
            if bindings
                .iter()
                .zip(&terms)
                .any(|(bound, t)| bound.as_ref().is_some_and(|b| b != t))
            {
                return None;
            }
            let [subject, predicate, object] = terms;
            Some(Ok(s3graph::spareval::InternalQuad {
                subject,
                predicate,
                object,
                graph_name: None,
            }))
        })
    }
}
