use anyhow::Result;
use s3graph::{
    compact::compact,
    format::{Catalog, Segment, object},
    predicates::{PredicateBuilder, PredicateMode},
    prepare,
    query::Answer,
    reader::{Policy, Reader},
    store::Local,
    writer::{self, Options, Writer},
};
use std::{
    fs::{self, File},
    path::Path,
};
use tempfile::TempDir;

fn open(path: &Path, single: bool) -> Result<Reader> {
    let pin = serde_json::from_slice(&fs::read(path.join("pin.json"))?)?;
    Reader::open(
        Box::new(Local(path.to_owned())),
        &pin,
        Policy {
            single,
            ..Default::default()
        },
    )
}

fn rows(rd: &Reader, q: &str) -> Result<Vec<Vec<Option<String>>>> {
    let Answer::Select { mut rows, .. } = rd.query(q)? else {
        anyhow::bail!("expected SELECT")
    };
    rows.sort();
    Ok(rows)
}

fn build(mode: PredicateMode) -> Result<TempDir> {
    let tmp = tempfile::tempdir()?;
    let mut inputs = vec![];
    for (i, (g, nt)) in [
        ("urn:g0", "<urn:x> <urn:p> \"name\"@en ."),
        (
            "urn:g1",
            "<urn:a> <urn:p> <urn:c> .\n<urn:b> <urn:q> <urn:x> .",
        ),
        ("urn:g1", "<urn:c> <urn:q> <urn:p> ."), // p is only an object here
        ("urn:g2", "<urn:d> <urn:p> <urn:p> ."),
        (
            "urn:g1",
            "<urn:c> <urn:p> \"01\"^^<http://www.w3.org/2001/XMLSchema#integer> .",
        ),
        ("", "<urn:p> <urn:p> <urn:z> ."),
        ("urn:empty", ""),
    ]
    .into_iter()
    .enumerate()
    {
        let path = tmp.path().join(format!("{i}.nt"));
        fs::write(&path, nt)?;
        let dir = tmp.path().join(i.to_string());
        prepare::prepare(&path, &dir, &format!("d{i}"))?;
        inputs.push((dir, g));
    }
    writer::from_prepared_with_index(
        inputs.iter().map(|(p, g)| (p.as_path(), *g)),
        &tmp.path().join("store"),
        Options::default(),
        mode,
    )?;
    Ok(tmp)
}

#[test]
fn answers_across_local_ids_graphs_and_partial_indexes() -> Result<()> {
    let old = build(PredicateMode::Off)?;
    let original = open(&old.path().join("store"), false)?;
    assert!(original.catalog.predicate_index.is_none());
    let bound = "SELECT ?g ?s ?v WHERE { GRAPH ?g { ?s <urn:p> ?v } }";
    assert_eq!(rows(&original, bound)?.len(), 4);
    for mode in [
        PredicateMode::Presence,
        PredicateMode::Local,
        PredicateMode::Frequent,
        PredicateMode::BloomV1,
    ] {
        let tmp = build(mode)?;
        let src = tmp.path().join("store");
        let dst = tmp.path().join("compact");
        compact(&src, &dst, u64::MAX)?;
        for dir in [src, dst] {
            let mut rd = open(&dir, false)?;
            let index = rd.catalog.predicate_index.as_ref().unwrap();
            assert_eq!(index.mode, mode);
            let expected = rows(&original, bound)?;
            assert_eq!(rows(&rd, bound)?, expected);
            let metrics = rd.metrics();
            assert_eq!(metrics.segments_touched, 4);
            assert_eq!(metrics.predicate_skips, 1);
            assert_eq!(
                metrics.predicate_lookups,
                if mode == PredicateMode::Presence {
                    4
                } else {
                    0
                }
            );
            assert_eq!(
                metrics.predicate_id_hits,
                if mode == PredicateMode::Presence {
                    0
                } else {
                    4
                }
            );
            for q in [
                "SELECT * WHERE { GRAPH <urn:g1> { ?s <urn:p> ?v } }",
                "SELECT * WHERE { GRAPH ?g { ?s <urn:q> ?o } }",
                "SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }",
                "SELECT * WHERE { GRAPH ?g { ?s <urn:p> ?o . ?o <urn:q> ?x } }",
                "SELECT * WHERE { GRAPH ?g { ?s <urn:p> <urn:p> } }",
                "SELECT * WHERE { GRAPH ?g { <urn:c> <urn:p> ?v } }",
                "SELECT * WHERE { GRAPH ?g { <urn:x> <urn:p> \"name\"@en } }",
                "SELECT * WHERE { ?s <urn:p> ?v }",
            ] {
                assert_eq!(rows(&rd, q)?, rows(&original, q)?, "{mode:?} {q}")
            }
            rd.policy.union = true;
            assert_eq!(rows(&rd, "SELECT * WHERE { ?s <urn:p> ?v }")?.len(), 5);
            let missing = open(&dir, false)?;
            assert!(rows(&missing, "SELECT * WHERE { GRAPH ?g { ?s <urn:none> ?o } }")?.is_empty());
            if mode != PredicateMode::Frequent {
                assert_eq!(missing.metrics().reads, 1);
            } else {
                assert_eq!(missing.metrics().predicate_lookups, 5);
            }
        }
    }
    Ok(())
}

#[test]
fn multi_section_pos_can_skip_predicate_only_page() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let q = "SELECT ?s ?v WHERE { GRAPH <urn:g> { ?s <urn:z> ?v } }";
    for mode in [PredicateMode::Presence, PredicateMode::Local] {
        let path = tmp.path().join(format!("{mode:?}"));
        fs::create_dir(&path)?;
        let opts = Options::default().with_frame_terms(512)?;
        let mut c = Catalog::new(opts.codec, opts.aligned);
        c.graphs.push("urn:g".into());
        let mut builder = PredicateBuilder::new(mode);
        let mut w = Writer::new(File::create_new(path.join(object(0)))?, opts)
            .with_predicates(&mut builder);
        let a = w.memory(
            "urn:g",
            &["<urn:a>".into(), "<urn:b>".into(), "<urn:z>".into()],
            &mut [[0, 1, 2]],
        )?;
        let mut words: Vec<_> = (0..512).map(|i| format!("<urn:t{i:03}>")).collect();
        words.push("<urn:z>".into());
        let mut triples: Vec<_> = (0..512).map(|i| [i, 512, (i + 1) % 512]).collect();
        let b = w.memory("urn:g", &words, &mut triples)?;
        let sizes = w.finish()?;
        c.segments.push(Segment {
            placement: None,
            graph_id: Some(0),
            bytes: sizes.objects_bytes,
            sections: vec![a, b],
        });
        builder.finish(&mut c)?;
        writer::save(&path, &c, sizes)?;
        let rd = open(&path, true)?;
        let view = rd.section(0, &rd.catalog.segments[0].sections[1]);
        let dict = view.dict()?;
        assert_eq!(dict.pages.len(), 2);
        assert_eq!(rows(&rd, q)?.len(), 512);
        let stats = rd.metrics();
        assert_eq!(stats.predicate_skips, 1);
        assert_eq!(stats.dedup_checks, 0);
        let expected = if mode == PredicateMode::Local {
            dict.pages[0].2
        } else {
            dict.pages[0].2 + dict.pages[1].2
        };
        assert_eq!(stats.dictionary_decoded, u64::from(expected));
    }
    Ok(())
}

#[test]
fn invalid_postings_and_out_of_range_predicate_ids_fail() -> Result<()> {
    let tmp = build(PredicateMode::Local)?;
    let src = tmp.path().join("store");
    let mut rd = open(&src, false)?;
    for case in 0..4 {
        let mut c = rd.catalog.clone();
        let entry = &mut c.predicate_index.as_mut().unwrap().entries[0];
        match case {
            0 => entry.1[0] = u32::MAX,
            1 => entry.1[2] = entry.1[0],
            2 => {
                entry.1.pop();
            }
            _ => entry.0 = "invalid".into(),
        }
        let out = tmp.path().join(format!("bad{case}"));
        fs::create_dir(&out)?;
        assert!(writer::save(&out, &c, Default::default()).is_err());
    }
    rd.catalog.predicate_index.as_mut().unwrap().entries[0].1[1] = u32::MAX;
    assert!(
        rd.query("SELECT * WHERE { GRAPH ?g { ?s <urn:p> ?o } }")
            .is_err()
    );
    Ok(())
}

#[test]
fn pruning_is_scoped_and_preserves_unbound_columns() -> Result<()> {
    let baseline = build(PredicateMode::Off)?;
    let mut original = open(&baseline.path().join("store"), false)?;
    original.policy.subject_cache = false;
    original.policy.prune_optional = false;
    for mode in [
        PredicateMode::Off,
        PredicateMode::Frequent,
        PredicateMode::BloomV1,
        PredicateMode::Presence,
        PredicateMode::Local,
    ] {
        let tmp = build(mode)?;
        let path = tmp.path().join("store");
        let compacted = tmp.path().join("packed");
        compact(&path, &compacted, u64::MAX)?;
        let mut rd = open(&compacted, false)?;
        original.policy.union = false;
        for q in [
            "SELECT * WHERE { VALUES ?g { <urn:g0> <urn:g0> } GRAPH ?g { ?s <urn:p> ?v OPTIONAL { ?s <urn:q> ?x } } }",
            "SELECT ?s ?x WHERE { GRAPH <urn:g1> { ?s <urn:p> ?v OPTIONAL { ?s <urn:missing> ?x } } } ORDER BY ?s",
            "SELECT ?x WHERE { GRAPH <urn:g0> { ?s <urn:p> ?v OPTIONAL { ?s <urn:q> ?x } OPTIONAL { ?s <urn:p> ?x } } }",
        ] {
            rd.replay();
            assert_eq!(rd.query(q)?, original.query(q)?, "{mode:?} {q}");
            assert_eq!(rd.metrics().optionals_removed, 1, "{mode:?} {q}");
        }
        for q in [
            "SELECT ?g ?x WHERE { GRAPH ?g { ?s <urn:p> ?o OPTIONAL { ?s <urn:q> ?x } } } ORDER BY ?g ?s",
            "SELECT ?s ?x WHERE { GRAPH <urn:g1> { ?s <urn:p> ?o OPTIONAL { ?s <urn:q> ?x } } } ORDER BY ?s",
            "SELECT * WHERE { GRAPH <urn:g0> { ?s <urn:p> ?o OPTIONAL { ?s ?p ?x } } }",
            "SELECT ?s ?x WHERE { GRAPH <urn:g0> { ?s <urn:p> ?o OPTIONAL { ?s <urn:missing> ?x . ?s <urn:p> ?z } } }",
        ] {
            rd.replay();
            assert_eq!(rd.query(q)?, original.query(q)?, "{mode:?} {q}");
            assert_eq!(rd.metrics().optionals_removed, 0);
        }
        let q = "SELECT ?s ?v ?x WHERE { ?s <urn:p> ?v OPTIONAL { ?s <urn:q> ?x } } ORDER BY ?s ?v";
        for union in [false, true] {
            rd.replay();
            original.policy.union = union;
            rd.policy.union = union;
            assert_eq!(rd.query(q)?, original.query(q)?);
            if union {
                assert_eq!(rd.metrics().optionals_removed, 0);
            }
        }
    }
    Ok(())
}

#[test]
fn bloom_only_catalog_and_malformed_filter() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let src = tmp.path().join("test.nt");
    fs::write(&src, "<urn:x> <urn:p> <urn:y> .")?;
    let dir = tmp.path().join("prepared");
    prepare::prepare(&src, &dir, "d")?;
    let path = tmp.path().join("store");
    writer::from_prepared([(dir.as_path(), "urn:g")], &path, Options::default())?;
    let rd = open(&path, false)?;
    let index = rd.catalog.predicate_index.as_ref().unwrap();
    assert_eq!(index.mode, PredicateMode::BloomV1);
    assert!(index.entries.is_empty());
    assert!(index.may_contain("<urn:p>", 0));
    let mut json = serde_json::to_value(index)?;
    for value in ["", "ab", "not-hexadecimal!"] {
        json["rare"] = value.into();
        assert!(
            serde_json::from_value::<s3graph::predicates::PredicateIndex>(json.clone()).is_err()
        );
    }
    let mut cat = rd.catalog.clone();
    cat.predicate_index.as_mut().unwrap().rare = None;
    assert!(writer::save(tmp.path(), &cat, Default::default()).is_err());
    Ok(())
}
