//! Execute every optimization both alone and with the others against unmodified evaluation.
use anyhow::Result;
use s3graph::{
    prepare,
    query::Answer,
    reader::{
        Policy, ReadOptimizations as Opt, Reader,
        persistent::{OBJECT, reindex_with_target},
    },
    store::Local,
    tx::Database,
    writer,
};
use std::{fs, path::Path};

fn open(dir: &Path, union: bool) -> Result<Reader> {
    let anchor = serde_json::from_slice(&fs::read(dir.join("pin.json"))?)?;
    Reader::open(
        Box::new(Local(dir.to_owned())),
        &anchor,
        Policy {
            union,
            ..Default::default()
        },
    )
}

fn fixture(base: &Path) -> Result<()> {
    let mut sources = Vec::new();
    for i in 0..16 {
        let nt = base.join(format!("part{i}.nt"));
        let rows=(0..32).map(|k|format!("<urn:s{i}-{k}> <urn:score> \"{k}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n<urn:s{i}-{k}> <urn:type> <urn:person> .\n")).collect::<String>();
        fs::write(&nt, rows + "<urn:dup> <urn:type> <urn:person> .\n")?;
        let out = base.join(format!("input{i}"));
        prepare::prepare(&nt, &out, &format!("s{i}"))?;
        sources.push(out);
    }
    let old = base.join("old");
    writer::from_prepared(
        sources.iter().map(|s| (s.as_path(), "")),
        &old,
        Default::default(),
    )?;
    let new = base.join("new");
    assert!(reindex_with_target(&old, &new, 0).is_err());
    reindex_with_target(&old, &new, 20)?;
    Ok(())
}

fn answer(rd: &mut Reader, text: &str) -> Result<Answer> {
    rd.replay();
    let mut a = rd.query(text)?;
    if let Answer::Select { rows, .. } = &mut a {
        rows.sort();
    }
    Ok(a)
}

#[test]
fn fresh_reader_enables_all_strategies_and_accepts_an_explicit_baseline() -> Result<()> {
    assert_eq!(Opt::default(), Opt::ALL);
    let tmp = tempfile::tempdir()?;
    fixture(tmp.path())?;
    let mut rd = open(&tmp.path().join("new"), true)?;
    let query = "SELECT (MAX(?v) AS ?n) WHERE { ?s <urn:score> ?v }";
    let result = answer(&mut rd, query)?;
    assert!(rd.metrics().indexed_aggregates > 0);
    rd.set_optimizations(Opt::NONE);
    assert_eq!(answer(&mut rd, query)?, result);
    assert_eq!(rd.metrics().indexed_aggregates, 0);
    Ok(())
}

#[test]
fn partitions_keep_exact_answers_and_detect_corrupt_ranges() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    fixture(tmp.path())?;
    let new = tmp.path().join("new");
    let mut before = open(&tmp.path().join("old"), true)?;
    before.set_optimizations(Opt::NONE);
    let mut after = open(&new, true)?;
    after.set_optimizations(Opt {
        partition_probes: true,
        ..Opt::NONE
    });
    let q = "SELECT ?s ?v WHERE {?s <urn:type> <urn:person> . ?s <urn:score> ?v} ORDER BY ?s";
    assert_eq!(answer(&mut before, q)?, answer(&mut after, q)?);
    #[cfg(feature = "lateral")]
    assert!(after.metrics().ibf_batches > 0, "{:?}", after.metrics());
    for q in [
        "ASK { <urn:s1-1> <urn:type> <urn:person> }",
        "ASK { <urn:s1-1> <urn:type> <urn:missing> }",
        "SELECT ?v WHERE { <urn:s2-9> <urn:score> ?v }",
    ] {
        assert_eq!(answer(&mut before, q)?, answer(&mut after, q)?);
    }
    let file = new.join(OBJECT);
    fs::write(&file, vec![0; fs::metadata(&file)?.len() as usize])?;
    let mut bad = open(&new, true)?;
    bad.set_optimizations(Opt::ALL);
    assert!(answer(&mut bad, "SELECT * WHERE { <urn:s2-9> ?p ?o }").is_err());
    Ok(())
}

#[test]
fn aggregates_masks_duplicates_and_pinned_graphs() -> Result<()> {
    let root = tempfile::tempdir()?;
    let db = Database::local(root.path())?;
    let first = db.update(
        "base",
        r#"INSERT DATA {
        GRAPH <urn:g> {<urn:a> <urn:p> 2, 10; <urn:q> "a" . <urn:b> <urn:p> -20 . }
        <urn:def> <urn:p> 2
    }"#,
    )?;
    db.update(
        "more",
        "INSERT DATA {GRAPH <urn:g> {<urn:a> <urn:p> 2, 11 . <urn:b> <urn:q> 14}}",
    )?;
    db.update(
        "mask",
        "DELETE DATA {GRAPH <urn:g> {<urn:a> <urn:p> 2 . <urn:b> <urn:p> -20}}",
    )?;
    for version in [Some(first.version), None] {
        let mut r = db.snapshot(version)?.reader;
        for q in [
            "SELECT (COUNT(?s) AS ?n) WHERE {GRAPH <urn:g> {?s ?p ?o}}",
            "SELECT (COUNT(?p) AS ?n) WHERE {GRAPH <urn:g> {?s ?p ?o}}",
            "SELECT (COUNT(?o) AS ?n) WHERE {GRAPH <urn:g> {?s ?p ?o}}",
            "SELECT (COUNT(?s) AS ?n) WHERE {?s ?p ?o}",
            "SELECT (COUNT(?s) AS ?n) WHERE {GRAPH <urn:missing> {?s ?p ?o}}",
            "SELECT (COUNT(DISTINCT ?s) AS ?n) WHERE {GRAPH <urn:g> {?s ?p ?o}}",
            "SELECT (COUNT(?x) AS ?n) WHERE {GRAPH <urn:g> {?s ?p ?o OPTIONAL {?s <urn:none> ?x}}}",
            "SELECT (COUNT(?s) AS ?n) WHERE {GRAPH <urn:g> {?s ?p ?s}}",
            "SELECT (COUNT(?s) AS ?n) WHERE {GRAPH <urn:g> {?s <urn:p> ?o}}",
            "SELECT ?p (COUNT(?o) AS ?n) WHERE {GRAPH <urn:g> {?s ?p ?o}} GROUP BY ?p",
            "SELECT (COUNT(*) AS ?n) ?p WHERE {GRAPH <urn:g> {?s ?p ?o}} GROUP BY ?p",
            "SELECT (MIN(?o) AS ?n) WHERE {GRAPH <urn:g> {?s <urn:p> ?o}}",
            "SELECT (MAX(?o) AS ?n) WHERE {GRAPH <urn:g> {?s <urn:p> ?o}}",
            "SELECT (MIN(?o) AS ?n) WHERE {GRAPH <urn:missing> {?s ?p ?o}}",
            "SELECT (MAX(?p) AS ?v) WHERE {GRAPH <urn:g> {?s ?p ?o}}",
            "ASK {GRAPH <urn:g> {?s ?p ?o}}",
            "ASK {GRAPH <urn:g> {<urn:a> <urn:p> 2}}",
        ] {
            r.set_optimizations(Opt::NONE);
            let expected = answer(&mut r, q)?;
            r.set_optimizations(Opt::ALL);
            assert_eq!(answer(&mut r, q)?, expected, "{version:?}: {q}");
            if q.contains("MIN(")
                || q.contains("MAX(")
                || q.starts_with("ASK")
                || (version.is_some() && q.contains("GROUP BY"))
            {
                assert!(r.metrics().indexed_aggregates > 0, "{q}");
            }
            if q.starts_with("SELECT (COUNT(?s) AS ?n) WHERE {GRAPH <urn:g> {?s ?p ?o}}") {
                assert_eq!(r.metrics().calls, 0);
            }
        }
    }
    Ok(())
}

#[cfg(feature = "lateral")]
#[test]
fn complex_union_joins_keep_bags_and_switch_at_runtime() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    fixture(tmp.path())?;
    let mut rd = open(&tmp.path().join("new"), true)?;
    let mut switches = 0;
    for q in [
        "SELECT ?s WHERE { ?s <urn:type> <urn:person> . ?s <urn:score> ?v } ORDER BY ?v",
        "SELECT ?s WHERE { ?s <urn:type> <urn:person> . ?s <urn:type> <urn:person> } ORDER BY ?s",
        "SELECT (COUNT(*) AS ?n) WHERE { ?s <urn:type> <urn:person> . ?s <urn:score> ?v FILTER(?v > 1) }",
        "SELECT DISTINCT ?s WHERE {{ ?s <urn:score> 1 . ?s <urn:type> <urn:person> } UNION { ?s <urn:score> 4 . ?s <urn:type> <urn:person> }}",
        "SELECT ?s ?v WHERE { ?s <urn:type> <urn:person> OPTIONAL { ?s <urn:score> ?v }}",
        "SELECT ?s WHERE { ?s <urn:type> <urn:person> . ?s <urn:score> ?v . ?s <urn:type> <urn:person> } ORDER BY ?s LIMIT 5",
    ] {
        rd.set_optimizations(Opt::NONE);
        let expected = answer(&mut rd, q)?;
        for opt in [
            Opt {
                cost_joins: true,
                ..Opt::NONE
            },
            Opt::ALL,
        ] {
            rd.set_optimizations(opt);
            assert_eq!(answer(&mut rd, q)?, expected, "{q}");
            switches += rd.metrics().cost_switches;
        }
    }
    assert!(switches > 0);
    Ok(())
}

#[cfg(feature = "lateral")]
#[test]
fn repeated_probes_preserve_empty_and_multivalued_bags() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    fixture(tmp.path())?;
    let mut rd = open(&tmp.path().join("new"), true)?;
    let mut hits = 0;
    for branch in [
        "<urn:s1-1> <urn:score> ?v",
        "?s <urn:score> 1",
        "<urn:s1-1> <urn:score> 1",
        "<urn:missing> <urn:score> 1",
        "<urn:s1-1> <urn:score> 99",
    ] {
        let branches = vec![format!("{{ {branch} }}"); 5].join(" UNION ");
        let q = format!("SELECT * WHERE {{ {branches} }}");
        rd.set_optimizations(Opt::NONE);
        let expected = answer(&mut rd, &q)?;
        rd.set_optimizations(Opt::ALL);
        let optimized = answer(&mut rd, &q)?;
        assert_eq!(optimized, expected, "{q}");
        hits += rd.metrics().memo_hits;
        assert_eq!(answer(&mut rd, &q)?, expected);
        // A query must never reuse results scoped to a prior evaluation.
        assert!(rd.metrics().calls > 0);
    }
    assert!(hits > 0);
    Ok(())
}

#[test]
fn extrema_keep_lexical_ties_and_overlap_falls_back() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "one",
        r#"INSERT DATA { <urn:z> <urn:p> 1.0 . <urn:a> <urn:p> 1 . }"#,
    )?;
    db.update(
        "two",
        r#"INSERT DATA { <urn:a> <urn:p> 1 . <urn:b> <urn:p> 1 }"#,
    )?;
    let mut r = db.snapshot(None)?.reader;
    for q in [
        "SELECT (MIN(?o) AS ?v) WHERE {?s ?p ?o}",
        "SELECT (MAX(?o) AS ?v) WHERE {?s ?p ?o}",
        "SELECT ?p (COUNT(*) AS ?n) WHERE {?s ?p ?o} GROUP BY ?p",
        "SELECT (COUNT(?missing) AS ?n) WHERE {?s ?p ?o}",
        "SELECT (COUNT(?s) AS ?n) WHERE {?s ?p ?o FILTER(false)}",
        "SELECT (COUNT(?s) AS ?n) WHERE {?s <urn:p> 1}",
        "ASK { ?s <urn:p> ?s }",
    ] {
        r.set_optimizations(Opt::NONE);
        let expected = answer(&mut r, q)?;
        r.set_optimizations(Opt::ALL);
        assert_eq!(answer(&mut r, q)?, expected, "{q}");
    }
    Ok(())
}

#[cfg(feature = "lateral")]
#[test]
fn correlated_union_and_early_reduction_do_not_drop_order_keys_or_bag_rows() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    db.update(
        "make",
        r#"INSERT DATA { GRAPH <urn:one> {
        <urn:a> <urn:in> <urn:group> ; <urn:links> <urn:item> .
        <urn:b> <urn:in> <urn:group> ; <urn:links> <urn:item> .
        <urn:c> <urn:in> <urn:group> ; <urn:links> <urn:other> .
        <urn:item> <urn:score> 10, 20 ; <urn:parent> <urn:group> .
        <urn:other> <urn:score> 20 ; <urn:parent> <urn:group> .
    }}"#,
    )?;
    let mut rd = db.snapshot(None)?.reader;
    rd.policy.union = true;
    let pattern = "?s <urn:in> <urn:group> . ?s <urn:links> ?x . ?x <urn:score> ?n";
    let mut reduced = 0;
    for q in [
        format!("SELECT DISTINCT ?x WHERE {{ {pattern} }} ORDER BY DESC(?n)"),
        format!("SELECT DISTINCT ?x WHERE {{ {pattern} }} ORDER BY DESC(?n) LIMIT 1"),
        format!("SELECT DISTINCT ?x WHERE {{ {pattern} }} ORDER BY DESC(?n) OFFSET 1"),
        format!("SELECT DISTINCT ?x WHERE {{ {pattern} }} ORDER BY ?s LIMIT 1"),
        format!("SELECT ?x WHERE {{ {pattern} }}"),
        format!("SELECT (COUNT(*) AS ?nrows) WHERE {{ {pattern} }}"),
        "SELECT ?s WHERE { ?s <urn:in> <urn:group> . { ?s <urn:links> ?x . ?x <urn:parent> <urn:group> } UNION { ?s <urn:links> <urn:other> } }".into(),
        "SELECT DISTINCT ?s WHERE { ?s <urn:in> <urn:group> . { ?s <urn:links> ?x . ?x <urn:parent> <urn:group> } UNION { ?s <urn:links> <urn:other> } }".into(),
    ] {
        rd.set_optimizations(Opt::NONE);
        let expected=answer(&mut rd,&q)?;
        rd.set_optimizations(Opt::ALL);
        assert_eq!(answer(&mut rd,&q)?,expected,"{q}");
        if q.contains("LIMIT") || q.contains("OFFSET") {
            assert_eq!(rd.metrics().cost_switches + rd.metrics().cost_joins,0);
            assert_eq!(rd.metrics().reduced_joins,0);
        }
        if !q.starts_with("SELECT DISTINCT") || q.contains("ORDER BY ?s") {
            assert_eq!(rd.metrics().reduced_joins,0);
        }
        reduced+=rd.metrics().reduced_joins;
    }
    assert!(reduced > 0);
    Ok(())
}

#[cfg(feature = "lateral")]
#[test]
fn missing_histograms_do_not_reverse_a_selective_subject_lookup() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut parts = vec![];
    for i in 0..6 {
        // The rare endpoint's predicate occurs in every section. The common
        // object occurs many times, all in one section.
        let mut text = format!("<urn:child{i}> <urn:parent> <urn:p{i}> .\n");
        if i == 0 {
            for j in 0..256 {
                text.push_str(&format!("<urn:p{j}> <urn:kind> <urn:common> .\n"));
            }
        }
        let input = tmp.path().join(format!("{i}.nt"));
        fs::write(&input, text)?;
        let dir = tmp.path().join(format!("part{i}"));
        prepare::prepare(&input, &dir, "s")?;
        parts.push(dir);
    }
    let db = tmp.path().join("source");
    let sizes = writer::from_prepared_with_index(
        parts.iter().map(|p| (p.as_path(), "")),
        &db,
        Default::default(),
        s3graph::predicates::PredicateMode::Local,
    )?;
    let mut catalog = open(&db, true)?.catalog.into_owned();
    let posts = catalog.predicate_index.as_mut().unwrap();
    posts.frequencies.clear();
    posts.values.clear();
    let old = tmp.path().join("without-histograms");
    fs::create_dir(&old)?;
    for i in 0..parts.len() {
        let name = s3graph::format::object(i);
        fs::hard_link(db.join(&name), old.join(name))?;
    }
    writer::save(&old, &catalog, sizes)?;
    let mut rd = open(&old, true)?;
    rd.set_optimizations(Opt::NONE);
    let q =
        "SELECT DISTINCT ?p WHERE { <urn:child0> <urn:parent> ?p . ?p <urn:kind> <urn:common> }";
    let expected = answer(&mut rd, q)?;
    assert!(matches!(&expected, Answer::Select {rows,..} if rows.len()==1));
    rd.set_optimizations(Opt::ALL);
    assert_eq!(answer(&mut rd, q)?, expected);
    assert!(rd.metrics().cost_joins > 0);
    assert_eq!(rd.metrics().calls, 2);
    Ok(())
}

#[cfg(feature = "lateral")]
#[test]
fn physical_join_preserves_bags_and_dictionary_scope_in_both_directions() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut inputs = vec![];
    for i in 0..8 {
        let nt = tmp.path().join(format!("part{i}.nt"));
        let mut text = String::new();
        for k in 0..160 {
            // Some witnesses occur in every section with different local IDs.
            text.push_str(&format!(
                "<urn:s{k}> <urn:p> <urn:yes> .\n<urn:yes> <urn:q> <urn:s{k}> .\n"
            ));
        }
        // Most matches live in unrelated dictionary blocks. No object
        // from this range can satisfy the source side of the join.
        for k in 0..2048u32 {
            // Avoid whole-section prefetch. Exercise both index and dictionary reads.
            use sha2::{Digest, Sha256};
            let suffix = hex::encode(Sha256::digest(k.to_le_bytes()));
            text.push_str(&format!("<urn:filler-{i}-{suffix}> <urn:p> <urn:yes> .\n<urn:yes> <urn:q> <urn:filler-{i}-{suffix}> .\n"));
        }
        if i == 0 {
            for k in 0..200 {
                text.push_str(&format!("<urn:s{k}> <urn:source> <urn:start> .\n"));
            }
        }
        for j in 0..i {
            text.push_str(&format!("<urn:aa{j}> <urn:other> <urn:z> .\n"));
        }
        let part = tmp.path().join(format!("words{i}"));
        fs::write(&nt, text)?;
        prepare::prepare(&nt, &part, &format!("part{i}"))?;
        inputs.push(part);
    }
    let dir = tmp.path().join("db");
    writer::from_prepared(
        inputs.iter().map(|p| (p.as_path(), "")),
        &dir,
        Default::default(),
    )?;
    let fine = tmp.path().join("fine");
    reindex_with_target(&dir, &fine, 128)?;
    let coarse = tmp.path().join("coarse");
    reindex_with_target(&dir, &coarse, 1_000_000)?;
    let mut rd = open(&fine, true)?;
    let values = (0..200)
        .chain(0..25)
        .map(|i| format!("<urn:s{i}> "))
        .collect::<String>();
    for pat in ["?x <urn:p> <urn:yes>", "<urn:yes> <urn:q> ?x"] {
        let q = format!("SELECT ?x WHERE {{ VALUES ?x {{ {values} }} . {pat} }}");
        rd.set_optimizations(Opt::NONE);
        let expected = answer(&mut rd, &q)?;
        assert!(matches!(&expected, Answer::Select{rows,..} if rows.len()==185));
        rd.set_optimizations(Opt::ALL);
        assert_eq!(answer(&mut rd, &q)?, expected);
        let branch = format!("{{ ?x <urn:source> <urn:start> . {pat} }}");
        let q = format!("SELECT ?x WHERE {{ {branch} UNION {branch} }}");
        rd.set_optimizations(Opt::NONE);
        let expected = answer(&mut rd, &q)?;
        assert!(matches!(&expected, Answer::Select{rows,..} if rows.len()==320));
        rd = open(&fine, true)?;
        rd.set_optimizations(Opt::ALL);
        assert_eq!(answer(&mut rd, &q)?, expected);
        assert!(rd.metrics().io_semijoins > 0, "{:?}", rd.metrics());
        assert_eq!(rd.metrics().io_keys, 400);
        assert!(rd.metrics().io_skipped_pages > 0);

        // One external partition per role makes the routing-only price
        // tiny. The same keys still need RDF checks across many sections.
        let mut grouped = open(&coarse, true)?;
        assert_eq!(answer(&mut grouped, &q)?, expected);
        let cold = grouped.metrics();
        // A predicted route that the operator did not use stays cold.
        let extra = u64::from(pat.starts_with("?x"));
        assert_eq!(cold.ibf_page_reads, 2 - extra);
        assert_eq!(cold.io_estimated_routing_reads, 2 * extra);
        assert!(cold.io_estimated_rdf_reads > 0, "{cold:?}");
        assert!(cold.io_rdf_switches > 0, "{cold:?}");
        assert_eq!(answer(&mut grouped, &q)?, expected);
        let hot = grouped.metrics();
        assert_eq!(hot.io_estimated_routing_reads, 2 * extra);
        assert_eq!(hot.reads, 0);

        // Neither a sliced subplan nor a restricted dataset may accidentally
        // apply the unrestricted membership filter.
        for query in [
            format!(
                "SELECT ?x WHERE {{ {pat} . ?x <urn:source> <urn:start> }} ORDER BY ?x LIMIT 12"
            ),
            format!("SELECT ?x FROM <urn:missing> WHERE {{ {branch} UNION {branch} }}"),
        ] {
            rd.set_optimizations(Opt::NONE);
            let control = answer(&mut rd, &query)?;
            rd.set_optimizations(Opt::ALL);
            assert_eq!(answer(&mut rd, &query)?, control);
            assert_eq!(rd.metrics().io_keys, 0);
        }

        let mut bounded = open(&fine, true)?;
        bounded.set_read_limits(s3graph::reader::ReadLimits {
            bytes: 1,
            ..Default::default()
        });
        assert!(answer(&mut bounded, &q).is_err());
    }
    Ok(())
}
