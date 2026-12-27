use anyhow::Result;
use s3graph::{
    query::Answer,
    tx::{
        Conflict, Database,
        projection::{Embedder, Hit, ProjectionSpec},
    },
};
use std::{
    fs,
    sync::{Arc, Barrier, Mutex},
};

const DATA: &str = include_str!("../examples/projection/people.ru");
const QUERY: &str = include_str!("../examples/projection/trips.rq");
const Q: &str = "Pera went to work";
const P: &str = "urn:trips";
const G: &str = "urn:people";
const O: &str = "urn:movement";
const MODEL: &str = "recording-v1";
const CHANGE: &str = "DELETE DATA { GRAPH <urn:people> {<urn:p0> <urn:R1> <urn:f0>}}; INSERT DATA {GRAPH <urn:people> {<urn:p0> <urn:R1> <urn:f1>}}";

fn spec() -> ProjectionSpec<'static> {
    ProjectionSpec {
        name: P,
        graph: G,
        ontology: O,
        ontology_version: 1,
        model: MODEL,
    }
}

#[derive(Default, Clone)]
struct Recording(Arc<Mutex<Vec<String>>>);
impl Embedder for Recording {
    fn model(&self) -> &str {
        MODEL
    }
    fn dimensions(&self) -> usize {
        2
    }
    fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        self.0
            .lock()
            .unwrap()
            .extend(texts.iter().map(|s| s.to_string()));
        Ok(texts
            .iter()
            .map(|&s| {
                if s == Q || s.contains(" went to ") {
                    vec![1., 0.]
                } else {
                    vec![0., 1.]
                }
            })
            .collect())
    }
}
fn rows(answer: Answer) -> Vec<Vec<Option<String>>> {
    let Answer::Select { rows, .. } = answer else {
        panic!()
    };
    rows
}
fn trip(hits: &[Hit]) -> &Hit {
    hits.iter()
        .find(|h| {
            h.context.statement.subject.to_string() == "<urn:e1>"
                && h.context.statement.predicate.as_str() == "urn:R3"
        })
        .unwrap()
}

#[test]
fn exact_input_inverse_dependencies_and_service_results() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let recorder = Recording::default();
    let db = Database::local(dir.path())?.with_embedder(recorder.clone())?;
    db.update("seed", DATA)?;
    let seed = db.snapshot(None)?;
    let preview = seed.triple_contexts(G, &seed, O)?;
    assert_eq!(preview.len(), 19);
    assert_eq!(preview, seed.triple_contexts(G, &seed, O)?);
    assert!(recorder.0.lock().unwrap().is_empty());
    let report = db.put_projection("build", spec())?;
    assert_eq!((report.embedded, report.reused), (Some(19), Some(0)));
    assert!(db.put_projection("build", spec())?.commit.replayed);
    assert!(
        db.put_projection(
            "build",
            ProjectionSpec {
                name: "urn:wrong",
                ..spec()
            }
        )
        .is_err()
    );
    let actual = std::mem::take(&mut *recorder.0.lock().unwrap());
    assert_eq!(
        actual,
        preview.iter().map(|x| x.text.clone()).collect::<Vec<_>>()
    );
    assert!(seed.search(P, Q, 10).is_err());
    let s = db.snapshot(None)?;
    let hits = s.search_vector(P, MODEL, &[1., 0.], 100)?;
    assert_eq!(hits.len(), preview.len());
    for h in &hits {
        assert!(preview.contains(&h.context));
    }
    let hit = trip(&hits);
    assert_eq!(hit.graph, G);
    assert_eq!(
        hit.context.text,
        "Pera went to Acme. Pera's employer is Acme."
    );
    assert_eq!(hit.context.dependencies.len(), 5);
    assert!(
        hit.context
            .dependencies
            .iter()
            .any(|t| t.predicate.as_str() == "urn:R2")
    );
    let employer = hit
        .context
        .dependencies
        .iter()
        .find(|t| t.predicate.as_str() == "urn:R1")
        .unwrap();
    assert!(s.dependents(P, employer)?.contains(&hit.context.statement));
    assert!(matches!(
        s.query("ASK {GRAPH <urn:people>{?s <urn:R4> ?o}}")?,
        Answer::Ask(false)
    ));
    let result = rows(db.prepare_query(None, QUERY, false)?.execute()?);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0][0].as_deref(), Some("<urn:e1>"));
    assert_eq!(result[0][2].as_deref(), Some("<urn:f0>"));
    assert_eq!(&*recorder.0.lock().unwrap(), &[Q]);
    let double=QUERY.replace("FILTER(?predicate",r#"SERVICE vec:search {?match2 vec:projection <urn:trips>; vec:query "Pera went to work"; vec:topK 1 .} FILTER(?predicate"#);
    assert_eq!(rows(s.query(&double)?), result);
    assert_eq!(&*recorder.0.lock().unwrap(), &[Q, Q]);
    for bad in [
        "topK 0",
        "topK 1 ; vec:object ?other",
        "topK 1 ; vec:unexpected ?bad",
        "topK 1 ; vec:subject ?match",
    ] {
        assert!(s.query(&QUERY.replace("topK 10", bad)).is_err());
    }
    Ok(())
}

#[test]
fn change_employer_private_read_masks_refresh_history_and_restore() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let model = Recording::default();
    let db = Database::local(dir.path())?.with_embedder(model.clone())?;
    db.update("seed", DATA)?;
    db.put_projection("build", spec())?;
    let old = db.snapshot(Some(2))?;
    let before = old.search(P, Q, 19)?;
    let mut tx = db.begin("change")?;
    tx.apply(CHANGE)?;
    assert_eq!(rows(tx.query(QUERY)?)[0][0].as_deref(), Some("<urn:e0>"));
    assert_eq!(rows(old.query(QUERY)?)[0][0].as_deref(), Some("<urn:e1>"));
    tx.commit()?;
    let live = db.snapshot(None)?;
    model.0.lock().unwrap().clear();
    let after = live.search_vector(P, MODEL, &[1., 0.], 19)?;
    assert_eq!(trip(&before).iri, trip(&after).iri);
    assert!(
        trip(&after)
            .context
            .text
            .contains("Pera's employer is Red Oak")
    );
    assert!(
        !trip(&after)
            .context
            .text
            .contains("Pera's employer is Acme")
    );
    assert_eq!(rows(live.query(QUERY)?)[0][0].as_deref(), Some("<urn:e0>"));
    let changed = model.0.lock().unwrap().len() - 1;
    assert!(changed > 0 && changed < 19);
    assert_eq!(db.snapshot(None)?.version, 3);
    let r = db.put_projection("refresh", spec())?;
    assert_eq!((r.embedded, r.reused), (Some(changed), Some(19 - changed)));
    assert_eq!(after, db.snapshot(None)?.search(P, Q, 19)?);
    db.compact_graph("compact", G)?;
    assert_eq!(db.put_projection("rebuild", spec())?.embedded, Some(0));
    assert_eq!(after, db.snapshot(None)?.search(P, Q, 19)?);
    db.update("clear", "CLEAR GRAPH <urn:people>")?;
    assert!(db.snapshot(None)?.search(P, Q, 10)?.is_empty());
    db.update("drop", "DROP GRAPH <urn:people>")?;
    assert!(db.snapshot(None)?.search(P, Q, 10)?.is_empty());
    assert_eq!(before, old.search(P, Q, 19)?);
    assert!(db.gc(1).is_err());
    drop(old);
    drop(live);
    db.restore("back", 2)?;
    db.gc(1)?;
    let fresh = Database::local(dir.path())?;
    assert_eq!(
        fresh
            .snapshot(None)?
            .search_vector(P, MODEL, &[1., 0.], 19)?,
        before
    );
    let file = dir
        .path()
        .join(&fresh.snapshot(None)?.projections()?[0].object);
    let fresh = fresh.with_embedder(Recording::default())?;
    assert_eq!(fresh.put_projection("pinned", spec())?.embedded, Some(0));
    fresh.drop_projection("remove", P)?;
    fresh.gc(1)?;
    assert!(!file.exists());
    Ok(())
}

#[test]
fn projection_root_splits_and_survives_retention_with_paged_rdf() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_embedder(Recording::default())?;
    db.update("seed", DATA)?;
    for i in 0..9 {
        db.update(
            &format!("append-{i}"),
            &format!("INSERT DATA {{ GRAPH <urn:people> {{ <urn:x{i}> <urn:R2> <urn:p1> }} }}"),
        )?;
    }
    // More than 24 entries forces a split in the projection tree.
    for i in 0..26 {
        db.put_projection(
            &format!("add-{i}"),
            ProjectionSpec {
                name: &format!("urn:view:{i:02}"),
                ..spec()
            },
        )?;
    }
    let version = db.snapshot(None)?.version;
    let before = db.snapshot(None)?.search("urn:view:25", Q, 10)?;
    assert!(!before.is_empty());
    db.drop_projection("remove", "urn:view:25")?;
    db.gc(2)?;
    let reopened = Database::local(dir.path())?.with_embedder(Recording::default())?;
    let latest = reopened.snapshot(None)?;
    assert_eq!(latest.projections()?.len(), 25);
    assert!(latest.search("urn:view:25", Q, 10).is_err());
    assert_eq!(latest.search("urn:view:00", Q, 10)?, before);
    let old = reopened.snapshot(Some(version))?;
    assert_eq!(old.projections()?.len(), 26);
    assert_eq!(old.search("urn:view:25", Q, 10)?, before);
    let q = QUERY.replace(P, "urn:view:25");
    assert_eq!(rows(old.query(&q)?)[0][0].as_deref(), Some("<urn:e1>"));
    assert!(latest.query(&q).is_err());
    Ok(())
}

#[test]
fn equal_text_multiple_owners_and_rdf_term_roundtrip() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_embedder(Recording::default())?;
    db.update(
        "seed",
        r#"PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
    INSERT DATA { GRAPH <urn:movement>{<urn:p> rdfs:label "name" .}
    GRAPH <urn:people>{
      <urn:a> rdfs:label "Duplicate" ; <urn:p> "same"@en .
      _:one <urn:p> "line\nbreak"@sr ; <urn:time> "09"^^<urn:typed> .
    }}"#,
    )?;
    db.update(
        "two",
        r#"INSERT DATA {GRAPH <urn:people>{
    <urn:b> <http://www.w3.org/2000/01/rdf-schema#label> "Duplicate" ; <urn:p> "same"@en .
    <urn:a> <urn:p> "same"@en .
    }}"#,
    )?;
    let r = db.put_projection("build", spec())?;
    assert_eq!(r.embedded, Some(4));
    let s = db.snapshot(None)?;
    let hits = s.search(P, Q, 10)?;
    assert_eq!(hits.len(), 6);
    let same: Vec<_> = hits
        .iter()
        .filter(|h| h.context.statement.object.to_string() == r#""same"@en"#)
        .collect();
    assert_eq!(same.len(), 2);
    assert_ne!(same[0].iri, same[1].iri);
    assert_eq!(same[0].context.text, same[1].context.text);
    let all = r#"PREFIX vec:<urn:s3graph:vector:>
    SELECT ?s ?p ?o WHERE {SERVICE vec:search {
      ?match vec:projection <urn:trips>; vec:query "x"; vec:topK 10; vec:graph ?g;
      vec:subject ?s; vec:predicate ?p; vec:object ?o .}
      GRAPH ?g { ?s ?p ?o }
    }"#;
    let values = rows(s.query(all)?);
    assert_eq!(values.len(), 6);
    assert!(
        values
            .iter()
            .any(|r| r[2].as_deref() == Some(r#""09"^^<urn:typed>"#))
    );
    assert_eq!(
        values
            .iter()
            .filter(|r| r[0].as_ref().unwrap().starts_with("_:"))
            .count(),
        2
    );
    Ok(())
}

#[test]
fn versioned_schema_chains_and_malformed_lists() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_embedder(Recording::default())?;
    db.update(
        "schema",
        r#"
        PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
        PREFIX owl: <http://www.w3.org/2002/07/owl#>
        INSERT DATA {GRAPH <urn:movement>{
           <urn:q> rdfs:domain <urn:Person>; rdfs:range <urn:Company> .
           <urn:Person> rdfs:label "Person"; rdfs:subClassOf <urn:Agent> .
           <urn:Agent> rdfs:label "Agent"; rdfs:subClassOf <urn:Person> .
           <urn:Company> rdfs:label "Company" .
           <urn:path> owl:propertyChainAxiom (<urn:p> <urn:q> <urn:r>); rdfs:label "derived path" .
        } GRAPH <urn:people>{
           <urn:s> <urn:p> <urn:b> . <urn:b> <urn:q> <urn:c> .
           <urn:c> <urn:r> <urn:d> . <urn:b> <urn:q> <urn:dead> .
        }}"#,
    )?;
    db.put_projection("build", spec())?;
    let snap = db.snapshot(None)?;
    let hits = snap.search(P, Q, 10)?;
    let chain = &hits
        .iter()
        .find(|h| h.context.statement.predicate.as_str() == "urn:p")
        .unwrap()
        .context;
    assert_eq!(chain.dependencies.len(), 2);
    assert!(chain.text.contains("s's derived path is d."));
    assert!(chain.text.contains("b is an agent."));
    assert!(chain.text.contains("c is a company."));
    assert!(!chain.text.contains("dead"));
    let edit=db.update("new-label",r#"INSERT DATA {GRAPH <urn:movement>{<urn:Person> <http://www.w3.org/2000/01/rdf-schema#label> "Human"}}"#)?;
    assert_eq!(db.snapshot(None)?.search(P, Q, 10)?, hits);
    db.put_projection(
        "repin",
        ProjectionSpec {
            ontology_version: edit.version,
            ..spec()
        },
    )?;
    assert_ne!(db.snapshot(None)?.search(P, Q, 10)?, hits);
    let bad = db.update(
        "cycle",
        r#"PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
    INSERT DATA {GRAPH <urn:movement>{
     <urn:b> <http://www.w3.org/2002/07/owl#propertyChainAxiom> <urn:x> .
     <urn:x> rdf:first <urn:q>; rdf:rest <urn:x> .
    }}"#,
    )?;
    assert!(
        db.put_projection(
            "bad",
            ProjectionSpec {
                ontology_version: bad.version,
                ..spec()
            }
        )
        .unwrap_err()
        .to_string()
        .contains("cyclic")
    );
    assert_eq!(db.snapshot(None)?.version, bad.version);
    Ok(())
}

#[test]
fn multiple_ranges_no_padding_and_corruption() -> Result<()> {
    struct Wide;
    impl Embedder for Wide {
        fn model(&self) -> &str {
            MODEL
        }
        fn dimensions(&self) -> usize {
            1024
        }
        fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            Ok(vec![vec![1.; 1024]; texts.len()])
        }
    }
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_embedder(Wide)?;
    let mut seed="INSERT DATA {GRAPH <urn:movement> {<urn:p> <http://www.w3.org/2000/01/rdf-schema#label> \"prop\"} GRAPH <urn:people>{".to_owned();
    for i in 0..550 {
        seed += &format!("<urn:s{i:03}> <urn:p> \"{i}\" . ");
    }
    db.update("seed", &(seed + "}}"))?;
    db.put_projection("build", spec())?;
    let s = db.snapshot(None)?;
    let p = s.projections()?.pop().unwrap();
    let path = dir.path().join(&p.object);
    let mut bytes = fs::read(&path)?;
    assert_eq!(&bytes[..8], b"R226TRP1");
    assert_eq!(p.vectors, 550);
    assert_eq!(p.bytes, bytes.len() as u64);
    db.take_io();
    let a = s.search(P, Q, 2)?;
    let io = db.take_io();
    assert_eq!((io.data_reads, io.data_read_bytes), (2, p.bytes));
    assert_eq!(a[0].context.statement.subject.to_string(), "<urn:s000>");
    assert_eq!(s.search(P, Q, 2)?, a);
    assert_eq!(db.take_io().data_reads, 0);
    assert!(s.search_vector(P, "wrong", &[1.; 1024], 1).is_err());
    assert!(s.search_vector(P, MODEL, &[0.; 1024], 1).is_err());
    assert!(s.search_vector(P, MODEL, &[f32::NAN; 1024], 1).is_err());
    assert!(s.search(P, Q, 0).is_err());
    // The final 38 vectors are followed immediately by the page digest.
    use sha2::{Digest, Sha256};
    let end = bytes.len() - 32;
    assert_eq!(
        &Sha256::digest(&bytes[end - 38 * 4096..end])[..],
        &bytes[end..]
    );
    bytes[end] ^= 1;
    fs::write(path, bytes)?;
    let restarted = Database::local(dir.path())?;
    let s = restarted.snapshot(None)?;
    assert!(s.search_vector(P, MODEL, &[1.; 1024], 2).is_err());
    assert!(matches!(
        s.query("ASK { GRAPH <urn:people>{?s ?p ?o} }")?,
        Answer::Ask(true)
    ));
    Ok(())
}

#[test]
fn a_concurrent_change_prevents_stale_publication() -> Result<()> {
    struct Blocking(Arc<Barrier>);
    impl Embedder for Blocking {
        fn model(&self) -> &str {
            MODEL
        }
        fn dimensions(&self) -> usize {
            2
        }
        fn embed(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
            self.0.wait();
            self.0.wait();
            Ok(vec![vec![1., 0.]; texts.len()])
        }
    }
    let dir = tempfile::tempdir()?;
    let barrier = Arc::new(Barrier::new(2));
    let db = Database::local(dir.path())?.with_embedder(Blocking(barrier.clone()))?;
    db.update("seed", DATA)?;
    let builder = db.clone();
    let job = std::thread::spawn(move || builder.put_projection("race", spec()));
    barrier.wait();
    db.update("changed", CHANGE)?;
    barrier.wait();
    assert!(job.join().unwrap().unwrap_err().is::<Conflict>());
    assert!(db.snapshot(None)?.projections()?.is_empty());
    db.gc(1)?;
    Ok(())
}

#[test]
fn optional_templates_are_pinned_and_sibling_bindings_follow_rdf() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_embedder(Recording::default())?;
    db.update("seed", DATA)?;
    db.put_projection("automatic", spec())?;
    let added = db.update(
        "templates",
        include_str!("../examples/projection/templates.ru"),
    )?;
    let old = db.snapshot(None)?;
    let original = old.search(P, Q, 19)?;
    assert_eq!(
        trip(&original).context.text,
        "Pera went to Acme. Pera's employer is Acme."
    );
    let config = ProjectionSpec {
        ontology_version: added.version,
        ..spec()
    };
    db.put_projection("rebuild", config)?;
    let s = db.snapshot(None)?;
    let hits = s.search(P, Q, 19)?;
    let hit = trip(&hits);
    assert_eq!(hit.iri, trip(&original).iri);
    assert_eq!(hit.context.text, "Pera went to Acme. Pera works for Acme.");
    let role = hit
        .context
        .dependencies
        .iter()
        .find(|t| t.predicate.as_str() == "urn:R2")
        .unwrap();
    assert!(s.dependents(P, role)?.contains(&hit.context.statement));
    assert_eq!(old.search(P, Q, 19)?, original);
    db.update(
        "two",
        "INSERT DATA {GRAPH <urn:people>{<urn:e1> <urn:R2> <urn:p1>}}",
    )?;
    let two = db.snapshot(None)?.search(P, Q, 19)?;
    assert!(!trip(&two).context.text.contains("went to Acme"));
    db.update(
        "none",
        "DELETE WHERE {GRAPH <urn:people>{<urn:e1> <urn:R2> ?p}}",
    )?;
    let none = db.snapshot(None)?.search(P, Q, 19)?;
    assert!(!trip(&none).context.text.contains("went to Acme"));
    assert_eq!(s.search(P, Q, 19)?, hits);
    Ok(())
}

#[test]
fn class_annotations_need_unambiguous_schema_and_data_roles() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let fixture = r#"
    PREFIX rdfs:<http://www.w3.org/2000/01/rdf-schema#>
    INSERT DATA {GRAPH <urn:movement>{
        <urn:event> rdfs:comment "An artist painted a picture."@en .
        <urn:person> rdfs:label "Artist" .
        <urn:by> rdfs:domain <urn:event>; rdfs:range <urn:person> .
        <urn:of> rdfs:domain <urn:event>; rdfs:label "Picture" .
    } GRAPH <urn:people>{
        <urn:k> a <urn:event>; <urn:by> <urn:n>; <urn:of> <urn:w> .
        <urn:n> rdfs:label "Sam" . <urn:w> rdfs:label "Sunrise" .
    }}"#;
    db.update("seed", fixture)?;
    let check = || -> Result<String> {
        let s = db.snapshot(None)?;
        Ok(s.triple_contexts(G, &s, O)?
            .into_iter()
            .find(|c| c.statement.predicate.as_str() == "urn:of")
            .unwrap()
            .text)
    };
    assert_eq!(check()?, "Sam painted Sunrise.");
    db.update("ambiguous",r#"PREFIX rdfs:<http://www.w3.org/2000/01/rdf-schema#>
        INSERT DATA {GRAPH <urn:movement>{<urn:other> rdfs:domain <urn:event>; rdfs:range <urn:person>}}"#)?;
    assert!(!check()?.contains("Sam painted Sunrise"));
    for (i, phrase) in [
        "An artist may paint a picture.",
        "An artist did not paint a picture.",
        "Artist and picture",
    ]
    .iter()
    .enumerate()
    {
        let update = fixture
            .replace("INSERT DATA", "CLEAR GRAPH <urn:movement>; INSERT DATA")
            .replace("An artist painted a picture.", phrase);
        db.update(&format!("change-{i}"), &update)?;
        assert!(!check()?.starts_with("Sam "));
    }
    Ok(())
}

#[test]
fn literal_slots_are_not_reparsed_and_iri_fallback_preserves_terms() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "seed",
        r#"
    PREFIX rdfs:<http://www.w3.org/2000/01/rdf-schema#>
    PREFIX vec:<urn:s3graph:vector:>
    INSERT DATA { GRAPH <urn:movement> {
        <urn:p> vec:template "{object} belongs to {subject}" .
        <urn:worksFor> rdfs:label "is employed by" .
    } GRAPH <urn:people>{
        <urn:a> rdfs:label "Dana"; <urn:p> "{subject}" ;
           <https://example.org/?x=1#hasHTTP_status-code> "OK" ;
           <urn:hasEmploymentRelationship> <urn:b> ;
           <urn:worksFor> <urn:b> ; <urn:uses%20software> "Some App" .
        <urn:b> rdfs:label "ACME" .
        <urn:hasEmploymentRelationship> vec:template "wrong {subject} {object}" .
    }}"#,
    )?;
    let s = db.snapshot(None)?;
    let contexts = s.triple_contexts(G, &s, O)?;
    let text = |p: &str| {
        contexts
            .iter()
            .find(|c| c.statement.predicate.as_str() == p)
            .unwrap()
            .text
            .as_str()
    };
    assert_eq!(text("urn:p"), "{subject} belongs to Dana.");
    assert_eq!(text("urn:worksFor"), "Dana is employed by ACME.");
    assert_eq!(
        text("urn:hasEmploymentRelationship"),
        "Dana has employment relationship ACME."
    );
    assert_eq!(
        text("https://example.org/?x=1#hasHTTP_status-code"),
        "Dana has HTTP status code OK."
    );
    assert!(text("urn:uses%20software").contains("uses software"));
    Ok(())
}

#[test]
fn invalid_templates_never_publish() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_embedder(Recording::default())?;
    db.update("seed", DATA)?;
    for (i, template) in [
        r#""{oops} {object}""#,
        r#""{subject} {object""#,
        r#""{object}""#,
        r#""{subject} {object}"@en"#,
        r#""{subject} {object}", "{object} {subject}""#,
        "<urn:invalid>",
    ]
    .iter()
    .enumerate()
    {
        let update = format!(
            "CLEAR GRAPH <urn:movement>; INSERT DATA {{
            GRAPH <urn:movement> {{ <urn:R1> <urn:s3graph:vector:template> {template} }}
        }}"
        );
        let edited = db.update(&format!("edit-{i}"), &update)?;
        let error = db
            .put_projection(
                &format!("bad-{i}"),
                ProjectionSpec {
                    ontology_version: edited.version,
                    ..spec()
                },
            )
            .unwrap_err();
        assert!(error.to_string().contains("template"), "{error}");
        assert_eq!(db.snapshot(None)?.version, edited.version);
    }
    Ok(())
}

#[test]
fn quantization_without_provider_replay_refresh_and_history() -> Result<()> {
    use s3graph::tx::projection::VectorEncoding::*;
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_embedder(Recording::default())?;
    db.update("seed", DATA)?;
    db.put_projection("build", spec())?;
    assert!(
        db.put_projection_with_encoding("build", spec(), Int8)
            .is_err()
    );
    let version = {
        let reader = Database::local(dir.path())?;
        let old = reader.snapshot(None)?;
        let r = reader.quantize_projection("convert", P)?;
        assert_eq!((r.embedded, r.reused), (Some(0), Some(19)));
        assert!(reader.quantize_projection("convert", P)?.commit.replayed);
        assert!(reader.quantize_projection("duplicate", P).is_err());
        let new = reader.snapshot(None)?;
        let before = &old.projections()?[0];
        let after = &new.projections()?[0];
        assert_eq!(before.encoding, F32);
        assert_eq!(after.encoding, Int8);
        assert_eq!(before.bytes - after.bytes, 3 * 19 * 2);
        assert_eq!(
            old.search_vector(P, MODEL, &[1., 0.], 19)?,
            new.search_vector(P, MODEL, &[1., 0.], 19)?
        );
        r.commit.version
    };
    db.update("change", CHANGE)?;
    let transient = db.snapshot(None)?.search(P, Q, 19)?;
    let r = db.put_projection_with_encoding("refresh", spec(), Int8)?;
    assert!(matches!(r.embedded, Some(1..=18)));
    assert_eq!(db.snapshot(None)?.search(P, Q, 19)?, transient);
    // Original precision must never be synthesized from a quantized row.
    assert_eq!(db.put_projection("back-to-f32", spec())?.embedded, Some(19));
    assert_eq!(
        db.put_projection_with_encoding("from-f32", spec(), Int8)?
            .embedded,
        Some(0)
    );
    db.restore("restore", version)?;
    db.gc(1)?;
    let fresh = Database::local(dir.path())?.with_embedder(Recording::default())?;
    assert_eq!(fresh.snapshot(None)?.projections()?[0].encoding, Int8);
    assert_eq!(
        rows(fresh.snapshot(None)?.query(QUERY)?)[0][0].as_deref(),
        Some("<urn:e1>")
    );
    Ok(())
}

#[test]
fn filtering_before_top_k_and_service_cache_isolation() -> Result<()> {
    use oxrdf::vocab::rdfs;
    use s3graph::tx::projection::{Candidates::*, VectorEncoding};
    let dir = tempfile::tempdir()?;
    let model = Recording::default();
    let db = Database::local(dir.path())?.with_embedder(model.clone())?;
    db.update("seed", DATA)?;
    db.put_projection_with_encoding("build", spec(), VectorEncoding::Int8)?;
    let s = db.snapshot(None)?;
    let labels = s.search_with_candidates(P, "Kako se zove kompanija?", 100, Labels)?;
    assert_eq!(labels.len(), 4);
    assert!(
        labels
            .iter()
            .all(|h| h.context.statement.predicate == rdfs::LABEL)
    );
    let rel = s.search_with_candidates(P, "Where did Pera go?", 100, Relations)?;
    assert_eq!(rel.len(), 15);
    assert!(
        rel.iter()
            .all(|h| h.context.statement.predicate != rdfs::LABEL)
    );
    assert_eq!(
        s.search_with_candidates(P, Q, 99, All)?,
        s.search(P, Q, 99)?
    );
    let first_label = s.search_with_candidates(P, Q, 1, Labels)?;
    assert_eq!(first_label.len(), 1);
    assert_eq!(first_label[0].iri, labels[0].iri);
    assert_eq!(first_label[0].score, 0.);
    model.0.lock().unwrap().clear();
    let q = r#"PREFIX vec: <urn:s3graph:vector:>
      SELECT ?a ?b WHERE {
        SERVICE vec:search { ?x vec:projection <urn:trips>; vec:query "Where did Pera go?"; vec:candidates vec:relations; vec:topK 1; vec:predicate ?a }
        SERVICE vec:search { ?y vec:projection <urn:trips>; vec:query "Where did Pera go?"; vec:candidates vec:labels; vec:topK 1; vec:predicate ?b }
      }"#;
    let result = rows(s.query(q)?);
    let label = rdfs::LABEL.to_string();
    assert_eq!(result.len(), 1);
    assert_ne!(result[0][0].as_ref(), Some(&label));
    assert_eq!(result[0][1].as_ref(), Some(&label));
    assert_eq!(model.0.lock().unwrap().len(), 1);
    assert!(s.query(&q.replace("vec:relations", "vec:other")).is_err());
    db.update(
        "remove-labels",
        "DELETE WHERE {GRAPH <urn:people> {?s <http://www.w3.org/2000/01/rdf-schema#label> ?o}}",
    )?;
    let fresh = db.snapshot(None)?;
    assert!(fresh.search_with_candidates(P, Q, 1, Labels)?.is_empty());
    assert_eq!(
        fresh
            .search_with_candidates(P, "What is the label for this?", 99, All)?
            .len(),
        15
    );
    assert_eq!(s.search_with_candidates(P, Q, 99, Relations)?.len(), 15);
    Ok(())
}

#[test]
fn stale_conversion_and_corrupt_int8_page_are_rejected() -> Result<()> {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_embedder(Recording::default())?;
    db.update("seed", DATA)?;
    db.put_projection("build", spec())?;
    db.update("change", CHANGE)?;
    assert!(db.quantize_projection("stale", P).is_err());
    assert_eq!(db.snapshot(None)?.version, 3);
    db.put_projection("refresh", spec())?;
    db.quantize_projection("compress", P)?;
    let p = &db.snapshot(None)?.projections()?[0];
    let path = dir.path().join(&p.object);
    let mut bytes = fs::read(&path)?;
    assert_eq!(&bytes[..8], b"R226TRQ1");
    let end = bytes.len() - 32;
    let start = end - p.vectors * p.dimensions;
    assert_eq!(&Sha256::digest(&bytes[start..end])[..], &bytes[end..]);
    bytes[start..start + 2].swap(0, 1);
    fs::write(&path, bytes)?;
    let fresh = Database::local(dir.path())?;
    let error = fresh
        .snapshot(None)?
        .search_vector(P, MODEL, &[1., 0.], 2)
        .unwrap_err();
    assert!(error.to_string().contains("page digest mismatch"));
    Ok(())
}

#[test]
fn candidate_filter_selects_owners_of_a_shared_vector() -> Result<()> {
    use oxrdf::vocab::rdfs;
    use s3graph::tx::projection::{Candidates::*, VectorEncoding};
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?.with_embedder(Recording::default())?;
    db.update(
        "seed",
        r#"PREFIX rdfs:<http://www.w3.org/2000/01/rdf-schema#>
        INSERT DATA {
          GRAPH <urn:movement> { <urn:p> <urn:s3graph:vector:template> "{subject} is {object}" . rdfs:label <urn:s3graph:vector:template> "{subject} is {object}" }
          GRAPH <urn:people> { <urn:a> rdfs:label "Ada" ; <urn:p> "Ada" }
        }"#,
    )?;
    let report = db.put_projection_with_encoding("shared", spec(), VectorEncoding::Int8)?;
    assert_eq!(report.embedded, Some(1));
    let s = db.snapshot(None)?;
    assert_eq!(s.search(P, Q, 2)?.len(), 2);
    for (scope, predicate) in [(Labels, rdfs::LABEL.as_str()), (Relations, "urn:p")] {
        let hits = s.search_with_candidates(P, Q, 2, scope)?;
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].context.statement.predicate.as_str(), predicate);
    }
    Ok(())
}

const COHORT: &str = r#"PREFIX rdfs:<http://www.w3.org/2000/01/rdf-schema#>
INSERT DATA {
 GRAPH <urn:movement> {<urn:employer> rdfs:label "employer" .}
 GRAPH <urn:people> {
    <urn:a> rdfs:label "Ada" ; <urn:employer> <urn:x> ; <urn:age> 17 .
    <urn:b> rdfs:label "Bela" ; <urn:employer> <urn:y> ; <urn:age> 28 ; <urn:friend> <urn:x>, <urn:z> .
    <urn:c> rdfs:label "Cid" ; <urn:employer> <urn:x> ; <urn:age> 31 ; <urn:friend> <urn:y> .
    <urn:y> <urn:country> <urn:RS> .
 }
 GRAPH <urn:foreign> { <urn:a> <urn:employer> <urn:y> }
}"#;

fn scoped(condition: &str, tail: &str, k: usize) -> String {
    let exists = if condition.is_empty() {
        String::new()
    } else {
        format!("FILTER EXISTS {{ {condition} }}")
    };
    format!(
        r#"PREFIX vec: <urn:s3graph:vector:>
    SELECT ?s ?p ?o ?score WHERE {{
      SERVICE vec:search {{
        ?hit vec:projection <urn:trips>; vec:query "people"; vec:topK {k};
            vec:subject ?s; vec:predicate ?p; vec:object ?o; vec:graph ?g; vec:score ?score .
        {exists}
      }}
      {tail}
    }} ORDER BY DESC(?score) ?s ?p ?o"#
    )
}

#[test]
fn local_vector_scope_is_before_top_k_and_outer_join_is_after() -> Result<()> {
    use s3graph::planner::Planner;
    let dir = tempfile::tempdir()?;
    let model = Recording::default();
    let db = Database::local(dir.path())?.with_embedder(model.clone())?;
    db.update("seed", COHORT)?;
    db.put_projection("project", spec())?;
    let condition = "GRAPH ?g { ?s <urn:employer> ?company . ?company <urn:country> <urn:RS> }";
    let after = "GRAPH ?g { ?s ?p ?o . ?s <urn:friend> ?other }";
    let mut s = db.snapshot(None)?;
    let q = scoped(condition, after, 1);
    s.reader.set_planner(Planner::Stock)?;
    let expected = s.query(&q)?;
    assert_eq!(s.reader.metrics().vector.unwrap().cosines, 13);
    let mut planned = db.snapshot(None)?;
    let got = planned.query(&q)?;
    assert_eq!(got, expected);
    let answer = rows(got);
    assert_eq!(answer.len(), 2, "two outer friends preserve multiplicity");
    assert_eq!(answer[0][0].as_deref(), Some("<urn:b>"));
    let m = planned.reader.metrics().vector.unwrap();
    #[cfg(feature = "lateral")]
    assert_eq!((m.cosines, m.probes, m.rdf_keys), (5, 1, 1));
    assert_eq!(m.eligible, 5);
    assert!(rows(planned.query(&scoped("", condition, 1))?).is_empty());
    assert_eq!(rows(db.prepare_query(None, &q, false)?.execute()?), answer);
    planned.reader.replay();
    model.0.lock().unwrap().clear();
    let empty = scoped("GRAPH ?g { ?s <urn:unknown> ?v }", "", 3);
    assert!(rows(planned.query(&empty)?).is_empty());
    #[cfg(feature = "lateral")]
    assert!(model.0.lock().unwrap().is_empty());
    assert!(
        rows(planned.query(&scoped(
            "GRAPH <urn:foreign> { ?s <urn:employer> ?v }",
            "",
            1
        ))?)
        .is_empty()
    );
    Ok(())
}

#[test]
fn vector_scopes_match_tuples_filter_duplicates_and_use_snapshot_terms() -> Result<()> {
    use s3graph::tx::projection::VectorEncoding;
    let dir = tempfile::tempdir()?;
    let model = Recording::default();
    let db = Database::local(dir.path())?.with_embedder(model.clone())?;
    db.update("seed", COHORT)?;
    db.put_projection_with_encoding("project", spec(), VectorEncoding::Int8)?;
    let s = db.snapshot(None)?;
    let q = scoped(
        "GRAPH ?g { ?s <urn:employer> ?o . ?s <urn:age> ?age FILTER(?age > 18) }",
        "",
        10,
    );
    let answer = rows(s.query(&q)?);
    assert_eq!(answer.len(), 2);
    assert!(
        answer
            .iter()
            .all(|r| r[1].as_deref() == Some("<urn:employer>"))
    );
    let by_p = scoped("GRAPH <urn:people> { <urn:y> ?p ?value }", "", 10);
    assert_eq!(rows(s.query(&by_p)?).len(), 1);
    let by_o = scoped("GRAPH ?g { ?o <urn:country> <urn:RS> }", "", 10);
    assert_eq!(rows(s.query(&by_o)?).len(), 2);
    let many = scoped("GRAPH ?g { ?s <urn:friend> ?person }", "", 20);
    assert_eq!(rows(s.query(&many)?).len(), 9);
    let mut tx = db.begin("change")?;
    tx.apply("DELETE DATA { GRAPH <urn:people> {<urn:b> <urn:age> 28} }")?;
    assert_eq!(rows(tx.query(&q)?).len(), 1);
    assert_eq!(
        rows(tx.query(&scoped(
            "GRAPH <urn:foreign> { ?s <urn:employer> ?v }",
            "",
            1
        ))?)
        .len(),
        0
    );
    tx.commit()?;
    assert_eq!(rows(db.snapshot(None)?.query(&q)?).len(), 1);
    assert_eq!(rows(s.query(&q)?), answer);
    assert_eq!(
        rows(db.prepare_query(Some(2), &q, false)?.execute()?),
        answer
    );
    db.restore("restore", 2)?;
    assert_eq!(rows(db.snapshot(None)?.query(&q)?), answer);
    for bad in [
        "GRAPH ?g { ?x ?y ?z }",
        "GRAPH ?g { ?s <urn:p> ?score }",
        "GRAPH ?g { ?s ?x ?y OPTIONAL { ?s ?p ?o } }",
        "SERVICE <urn:remote> { ?s ?p ?o }",
        "GRAPH ?wrong { ?s ?p ?o }",
    ] {
        assert!(s.query(&scoped(bad, "", 1)).is_err(), "{bad}");
    }
    Ok(())
}

#[test]
fn query_local_scope_memo_and_snapshot_reader_reuse() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let model = Recording::default();
    let db = Database::local(dir.path())?.with_embedder(model.clone())?;
    db.update("seed", COHORT)?;
    db.put_projection("project", spec())?;
    let mut s = db.snapshot(None)?;
    let query = scoped("GRAPH ?g { ?s <urn:age> 28 }", "GRAPH ?g { ?s ?p ?o }", 2);
    let expected = s.query(&query)?;
    s.reader.replay();
    db.take_io();
    assert_eq!(s.query(&query)?, expected);
    assert_eq!(db.take_io().data_reads, 0);
    let v = s.reader.metrics().vector.unwrap();
    assert_eq!((v.rdf_keys, v.rdf_reads), (1, 0));
    model.0.lock().unwrap().clear();
    let combo = r#"PREFIX vec: <urn:s3graph:vector:>
      SELECT ?a ?b WHERE {
        SERVICE vec:search {
          ?m vec:projection <urn:trips>; vec:subject ?a; vec:query "people"; vec:topK 1 .
          FILTER EXISTS { GRAPH <urn:people> { ?a <urn:age> 28 } }
        }
        SERVICE vec:search {
          ?n vec:projection <urn:trips>; vec:subject ?b; vec:query "people"; vec:topK 1 .
          FILTER EXISTS { GRAPH <urn:people> { ?b <urn:age> 31 } }
        }
      }"#;
    assert_eq!(
        rows(s.query(combo)?),
        vec![vec![Some("<urn:b>".into()), Some("<urn:c>".into())]]
    );
    assert_eq!(&*model.0.lock().unwrap(), &["people"]);
    let q = scoped("GRAPH ?g { ?s <urn:age> 28 }", "GRAPH ?g { ?s ?p ?o }", 17);
    s.reader.replay();
    assert_eq!(rows(s.query(&q)?).len(), 5);
    assert_eq!(s.reader.metrics().vector.unwrap().probes, 0);
    Ok(())
}
