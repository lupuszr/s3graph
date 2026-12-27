use anyhow::Result;
use oxrdf::{NamedNode, Term, vocab::rdfs};
use s3graph::{
    tx::{Database, projection::Statement},
    zipper::{Navigation, Ontology, SearchBudget, SemanticZipper, ShapePolicy, Shapes, Source},
};
use std::time::Duration;

fn n(s: &str) -> NamedNode {
    NamedNode::new(format!("urn:{s}")).unwrap()
}
fn axiom(s: &str, p: &str, o: &str) -> Statement {
    Statement {
        subject: n(s).into(),
        predicate: NamedNode::new(format!("http://www.w3.org/2002/07/owl#{p}")).unwrap(),
        object: n(o).into(),
    }
}
fn schema(s: &str, p: oxrdf::NamedNodeRef, o: &str) -> Statement {
    Statement {
        subject: n(s).into(),
        predicate: p.into_owned(),
        object: n(o).into(),
    }
}
fn shapes(ttl: &str) -> Result<Shapes> {
    let doc = format!(
        "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix : <urn:> . @prefix xsd: <http://www.w3.org/2001/XMLSchema#> . {ttl}"
    );
    Shapes::from_turtle(doc.as_bytes())
}
fn db() -> Result<(tempfile::TempDir, Database)> {
    let temp = tempfile::tempdir()?;
    let db = Database::local(temp.path())?;
    db.update(
        "one",
        r#"PREFIX : <urn:> INSERT DATA { GRAPH :g {
        :Ana :p :Studio .
        :Studio a :Firm ; :code "001", "002" .
        :Tom :p :Other .
        :City :code "007", 8 .
        :Max :p :Ridge .
        :Ridge a :Hill .
        :Bob :code "006" .
        :Ann :a0 :One ; :a1 :Two .
        :One a :Firm . :Two a :Firm .
    } }"#,
    )?;
    Ok((temp, db))
}
fn run(
    db: &Database,
    root: &str,
    terms: &[Statement],
    owl: bool,
    shape: Option<(&Shapes, ShapePolicy)>,
) -> Result<(Vec<Term>, Navigation)> {
    let snap = db.snapshot(None)?;
    let mut vocabulary = Ontology::new(terms);
    if owl {
        vocabulary = vocabulary.with_owl();
    }
    let mut z = SemanticZipper::new(
        "Which employer?",
        terms,
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            max_depth: 1,
            ..Default::default()
        },
    )?
    .autonomous(&vocabulary)?;
    if let Some((s, p)) = shape {
        z = z.with_shapes(s, p)?;
    }
    z.focus(n(root));
    let result = z.think(Duration::from_secs(3))?;
    Ok((
        result.best.map_or_else(Vec::new, |a| a.values),
        z.navigation().unwrap().clone(),
    ))
}

#[test]
fn property_closure_keeps_orientation_and_breaks_cycles() {
    let mut sym = axiom("q", "dummy", "SymmetricProperty");
    sym.predicate = oxrdf::vocab::rdf::TYPE.into_owned();
    sym.object = NamedNode::new("http://www.w3.org/2002/07/owl#SymmetricProperty")
        .unwrap()
        .into();
    let input = [
        axiom("p", "equivalentProperty", "r"),
        axiom("r", "inverseOf", "s"),
        schema("s", rdfs::SUB_PROPERTY_OF, "t"),
        axiom("t", "inverseOf", "u"),
        sym,
    ];
    let plain = Ontology::new(&input);
    assert!(plain.property_consequences(&n("p")).is_empty());
    let o = plain.with_owl();
    let prop = n("p");
    let edges = o.property_consequences(&prop);
    assert_eq!(edges.len(), 4);
    for (term, rev) in [("r", false), ("s", true), ("t", true), ("u", false)] {
        assert!(edges.contains(&(&n(term), rev)));
    }
    assert!(
        !o.property_consequences(&n("t"))
            .iter()
            .any(|(k, _)| *k == &prop)
    );
    assert_eq!(o.property_consequences(&n("q")), [(&n("q"), true)]);
}

#[test]
fn owl_changes_an_opaque_predicate_choice_and_preserves_the_witness() -> Result<()> {
    let (_tmp, db) = db()?;
    let terms = [axiom("a1", "equivalentProperty", "employer")];
    let baseline = run(&db, "Ann", &terms, false, None)?.0;
    let (better, stats) = run(&db, "Ann", &terms, true, None)?;
    assert_eq!(baseline, [Term::from(n("One"))]);
    assert_eq!(better, [Term::from(n("Two"))]);
    assert!(stats.owl_boosts > 0);
    Ok(())
}

#[test]
fn class_equivalence_changes_shape_conformance_and_disjointness() -> Result<()> {
    let (_tmp, db) = db()?;
    let terms = [
        schema("Firm", rdfs::SUB_CLASS_OF, "Company"),
        axiom("Company", "equivalentClass", "Organization"),
        axiom("Company", "disjointWith", "Landform"),
        schema("Hill", rdfs::SUB_CLASS_OF, "Landform"),
    ];
    let s = shapes(":S a sh:NodeShape ; sh:targetObjectsOf :p ; sh:class :Organization .")?;
    let strict = Some((&s, ShapePolicy::Strict));
    assert!(run(&db, "Ana", &terms, false, strict)?.0.is_empty());
    let (values, stats) = run(&db, "Ana", &terms, true, strict)?;
    assert_eq!(values, [Term::from(n("Studio"))]);
    assert_eq!(stats.shape_pass, 1);
    let (values, stats) = run(&db, "Max", &terms, true, strict)?;
    assert!(values.is_empty());
    assert_eq!(stats.shape_violations, 1);
    let (values, stats) = run(&db, "Tom", &terms, true, Some((&s, ShapePolicy::Advisory)))?;
    assert_eq!(stats.shape_unknown, 1);
    assert_eq!(values, [Term::from(n("Other"))]);
    assert!(run(&db, "Tom", &terms, true, strict)?.0.is_empty());
    Ok(())
}

#[test]
fn property_counts_use_the_pinned_graph_and_all_values() -> Result<()> {
    let (_tmp, db) = db()?;
    let s = shapes(
        r#":S sh:targetObjectsOf :p ; sh:nodeKind sh:IRI ; sh:property [
        sh:path :code ; sh:hasValue "002" ; sh:minCount 2 ; sh:maxCount 2 ; sh:datatype xsd:string
    ] ."#,
    )?;
    let snap = db.snapshot(None)?;
    let schema = Ontology::new(&[]);
    let mut z = SemanticZipper::new(
        "Who?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        SearchBudget {
            fanout: 1,
            max_depth: 1,
            ..Default::default()
        },
    )?
    .autonomous(&schema)?
    .with_shapes(&s, ShapePolicy::Strict)?;
    z.focus(n("Ana"));
    db.update(
        "two",
        r#"INSERT DATA { GRAPH <urn:g> { <urn:Studio> <urn:code> "003" } }"#,
    )?;
    let answer = z.think(Duration::from_secs(2))?.best.unwrap();
    assert_eq!(answer.values, [Term::from(n("Studio"))]);
    assert_eq!(z.navigation().unwrap().shape_queries, 1);
    assert!(
        run(&db, "Ana", &[], false, Some((&s, ShapePolicy::Strict)))?
            .0
            .is_empty()
    );
    Ok(())
}

#[test]
fn no_partial_results_for_mixed_literal_types() -> Result<()> {
    let (_tmp, db) = db()?;
    let s = shapes(":S sh:targetObjectsOf :code ; sh:datatype xsd:string .")?;
    let (bad, stats) = run(&db, "City", &[], false, Some((&s, ShapePolicy::Strict)))?;
    assert!(bad.is_empty());
    assert_eq!(stats.shape_violations, 1);
    let (ok, stats) = run(&db, "Bob", &[], false, Some((&s, ShapePolicy::Strict)))?;
    assert_eq!(ok.len(), 1);
    assert_eq!(stats.shape_queries, 0);
    Ok(())
}

#[test]
fn inverse_and_class_and_explicit_targets_are_combined() -> Result<()> {
    let (_tmp, db) = db()?;
    let s = shapes(
        ":A sh:targetSubjectsOf :code ; sh:nodeKind sh:IRI . :B sh:targetNode :Ana ; sh:property [ sh:path :p ; sh:maxCount 0 ] . :C sh:targetClass :Firm ; sh:property [ sh:path :code ; sh:minCount 5 ] .",
    )?;
    assert_eq!(s.len(), 3);
    let (_, stats) = run(&db, "Studio", &[], false, Some((&s, ShapePolicy::Strict)))?;
    assert!(stats.shape_violations > 0);
    assert!(
        run(&db, "Ana", &[], false, Some((&s, ShapePolicy::Strict)))?
            .0
            .is_empty()
    );
    Ok(())
}
#[test]
fn unsupported_shapes_fail_closed() {
    for turtle in [
        ":S sh:targetObjectsOf :p ; sh:or ( [ sh:class :A ] [ sh:class :B ] ) .",
        ":S sh:targetNode :A ; sh:property [sh:path (:x :y) ; sh:minCount 1] .",
        ":S sh:targetNode :A ; sh:minCount 1 .",
        ":S sh:targetNode :A ; sh:path :p ; sh:maxCount -1 .",
        ":S sh:targetClass :A ; sh:datatype xsd:integer, xsd:string .",
    ] {
        assert!(shapes(turtle).is_err(), "{turtle}");
    }
}

#[test]
fn shapes_do_not_turn_an_unrelated_property_into_a_supported_one() -> Result<()> {
    let (_tmp, db) = db()?;
    let s = shapes(":S sh:targetObjectsOf :a1 ; sh:class :Firm .")?;
    let grounded = Some((&s, ShapePolicy::Grounded));
    let (plain, stats) = run(&db, "Ann", &[], false, grounded)?;
    assert_eq!(plain, [Term::from(n("One"))]);
    assert_eq!(stats.shape_queries, 0);
    let (promoted, _) = run(&db, "Ann", &[], false, Some((&s, ShapePolicy::Advisory)))?;
    assert_eq!(promoted, [Term::from(n("Two"))]);
    let named = ["a0", "a1"].map(|id| Statement {
        subject: n(id).into(),
        predicate: rdfs::LABEL.into_owned(),
        object: oxrdf::Literal::new_simple_literal("employer").into(),
    });
    assert_eq!(
        run(&db, "Ann", &named, false, None)?.0,
        [Term::from(n("One"))]
    );
    let (supported, stats) = run(&db, "Ann", &named, false, grounded)?;
    assert_eq!(supported, [Term::from(n("Two"))]);
    assert_eq!(stats.shape_pass, 1);
    Ok(())
}

#[test]
fn shape_generation_requires_independent_type_evidence() -> Result<()> {
    let (_tmp, db) = db()?;
    let decl = schema("p", rdfs::RANGE, "Firm");
    let terms = [decl.clone(), decl];
    let s = Shapes::from_ranges(&terms);
    assert_eq!(s.len(), 1);
    let policy = Some((&s, ShapePolicy::Strict));
    assert_eq!(
        run(&db, "Ana", &terms, false, policy)?.0,
        [Term::from(n("Studio"))]
    );
    let (missing, stats) = run(&db, "Tom", &terms, true, policy)?;
    assert!(missing.is_empty());
    assert_eq!(stats.shape_unknown, 1);
    Ok(())
}

#[test]
fn inverse_targets_validate_actual_subjects() -> Result<()> {
    let (_tmp, db) = db()?;
    let s = shapes(":S sh:targetSubjectsOf :p ; sh:hasValue :Ana .")?;
    let (values, stats) = run(&db, "Studio", &[], false, Some((&s, ShapePolicy::Strict)))?;
    assert_eq!(values, [Term::from(n("Ana"))]);
    assert_eq!(stats.shape_pass, 1);
    Ok(())
}

#[test]
fn strict_shapes_cannot_silently_skip_boolean_proposals() -> Result<()> {
    let (_tmp, db) = db()?;
    let snap = db.snapshot(None)?;
    let vocab = Ontology::new(&[]);
    let s = shapes(":S sh:targetObjectsOf :p ; sh:class :Firm .")?;
    let z = SemanticZipper::new(
        "Does Ana own Studio?",
        &[],
        &[],
        vec![Source::local(&snap.reader, "urn:g")?],
        Default::default(),
    )?
    .autonomous(&vocab)?;
    assert!(z.with_shapes(&s, ShapePolicy::Strict).is_err());
    Ok(())
}

#[test]
fn strict_validation_checks_known_lexical_spaces() -> Result<()> {
    let (_tmp, db) = db()?;
    db.update(
        "ill-typed",
        r#"PREFIX xsd: <http://www.w3.org/2001/XMLSchema#> INSERT DATA {
        GRAPH <urn:g> { <urn:Invalid> <urn:code> "broken"^^xsd:integer .
                        <urn:Valid> <urn:code> "007"^^xsd:integer . }
    }"#,
    )?;
    let s = shapes(":S sh:targetObjectsOf :code ; sh:datatype xsd:integer .")?;
    let policy = Some((&s, ShapePolicy::Strict));
    assert!(run(&db, "Invalid", &[], false, policy)?.0.is_empty());
    assert_eq!(run(&db, "Valid", &[], false, policy)?.0.len(), 1);
    Ok(())
}
