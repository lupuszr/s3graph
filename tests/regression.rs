use anyhow::{Result, ensure};
use s3graph::{
    dict,
    format::*,
    pack,
    planner::Planner,
    prepare,
    query::Answer,
    reader::{Kind, Policy, Reader},
    store::{Local, validate},
    writer::{self, Options},
};
use std::fs;
use tempfile::TempDir;

fn dataset(docs: &[(&str, &str)], options: Options) -> Result<TempDir> {
    let tmp = tempfile::tempdir()?;
    let mut dirs = vec![];
    for (i, (g, text)) in docs.iter().enumerate() {
        let path = tmp.path().join(format!("{i}.nt"));
        fs::write(&path, text)?;
        let p = tmp.path().join(i.to_string());
        prepare::prepare(&path, &p, &format!("d{i}"))?;
        dirs.push((p, *g));
    }
    writer::from_prepared(
        dirs.iter().map(|(p, g)| (p.as_path(), *g)),
        &tmp.path().join("store"),
        options,
    )?;
    Ok(tmp)
}
fn open(d: &TempDir, policy: Policy) -> Result<Reader> {
    let path = d.path().join("store");
    let anchor = serde_json::from_slice(&fs::read(path.join("pin.json"))?)?;
    Reader::open(Box::new(Local(path)), &anchor, policy)
}
fn rows(r: &Reader, q: &str) -> Result<Vec<Vec<Option<String>>>> {
    let Answer::Select { mut rows, .. } = r.query(q)? else {
        anyhow::bail!("expected SELECT")
    };
    rows.sort();
    Ok(rows)
}
#[test]
fn optional_keeps_unmatched_rows_when_the_scan_is_exhausted() -> Result<()> {
    let data = "<urn:a> <urn:p> <urn:x> .\n<urn:b> <urn:p> <urn:x> .\n<urn:b> <urn:q> <urn:y> .";
    let tmp = dataset(&[("urn:g", data)], Options::default())?;
    let r = open(&tmp, Policy::default())?;
    let q = "SELECT ?s ?y ?z WHERE { GRAPH <urn:g> {
        ?s <urn:p> <urn:x> .
        OPTIONAL { ?s <urn:q> ?y }
        OPTIONAL { ?s <urn:missing> ?z }
    }}";
    assert_eq!(
        rows(&r, q)?,
        vec![
            vec![Some("<urn:a>".into()), None, None],
            vec![Some("<urn:b>".into()), Some("<urn:y>".into()), None],
        ]
    );
    Ok(())
}
#[test]
fn graph_values_limit_scans_without_changing_join_multiplicity() -> Result<()> {
    let t = "<urn:s> <urn:p> <urn:o> .";
    let tmp = dataset(
        &[("urn:a", t), ("urn:b", t), ("urn:c", t), ("urn:empty", "")],
        Options::default(),
    )?;
    let r = open(&tmp, Policy::default())?;
    let q = "SELECT ?g ?s ?y WHERE {
        VALUES (?label ?g) { (1 <urn:a>) (2 <urn:a>) (3 <urn:b>) (4 <urn:absent>) }
        GRAPH ?g {
            { ?s <urn:p> <urn:o> } UNION { ?s <urn:q> <urn:o> }
            OPTIONAL { ?s <urn:missing> ?y }
        }
    } ORDER BY ?g ?s LIMIT 10";
    let a = vec![Some("<urn:a>".into()), Some("<urn:s>".into()), None];
    let b = vec![Some("<urn:b>".into()), Some("<urn:s>".into()), None];
    assert_eq!(rows(&r, q)?, vec![a.clone(), a, b]);
    assert_eq!(r.metrics().touched, 2);
    assert!(!r.catalog.is_materialized());
    s3graph::inspect::inspect(&r, 0)?;
    assert!(!r.catalog.is_materialized());
    assert_eq!(
        rows(
            &r,
            "SELECT ?g WHERE { GRAPH ?g {} VALUES ?g { <urn:empty> <urn:absent> } }"
        )?,
        vec![vec![Some("<urn:empty>".into())]]
    );
    Ok(())
}
#[test]
fn from_named_prefetches_independent_objects_concurrently() -> Result<()> {
    use s3graph::store::Store;
    use std::{
        sync::{Condvar, Mutex},
        time::Duration,
    };

    struct PairedReads {
        files: Local,
        started: Mutex<usize>,
        ready: Condvar,
    }
    impl Store for PairedReads {
        fn remote(&self) -> bool {
            true
        }
        fn get(&self, name: &str, offset: u64, n: usize, total: u64) -> Result<bytes::Bytes> {
            if name != "catalog.z" {
                ensure!(
                    name == object(0) || name == object(1),
                    "read outside dataset"
                );
                // The first range cannot complete until the second starts.
                // Bound the wait so a serial regression fails without hanging.
                let mut started = self.started.lock().unwrap();
                *started += 1;
                self.ready.notify_all();
                let (count, _) = self
                    .ready
                    .wait_timeout_while(started, Duration::from_secs(5), |n| *n < 2)
                    .unwrap();
                ensure!(*count == 2, "expected two concurrent range reads");
            }
            self.files.get(name, offset, n, total)
        }
    }

    let t = "<urn:s> <urn:p> <urn:o> .";
    let tmp = dataset(
        &[("urn:a", t), ("urn:b", t), ("urn:c", t)],
        Options::default(),
    )?;
    let path = tmp.path().join("store");
    let anchor = serde_json::from_slice(&fs::read(path.join("pin.json"))?)?;
    let source = PairedReads {
        files: Local(path),
        started: Mutex::default(),
        ready: Condvar::new(),
    };
    let reader = Reader::open(Box::new(source), &anchor, Policy::default())?;
    let q = "SELECT ?g FROM NAMED <urn:a> FROM NAMED <urn:b>
             WHERE { GRAPH ?g { ?s <urn:p> ?o } }";
    assert_eq!(rows(&reader, q)?.len(), 2);
    Ok(())
}

#[test]
fn from_named_batches_only_allowed_graphs_and_keeps_quad_identity() -> Result<()> {
    let t = "<urn:s> <urn:p> <urn:o> .";
    let tmp = dataset(
        &[
            ("urn:a", t),
            ("urn:b", t),
            ("urn:a", t),
            ("urn:excluded", t),
            ("", t),
            ("urn:empty", ""),
        ],
        Options::default(),
    )?;
    let packed = tmp.path().join("packed");
    s3graph::compact::compact(&tmp.path().join("store"), &packed, u64::MAX)?;
    let scope = "FROM <urn:excluded> FROM NAMED <urn:a> FROM NAMED <urn:b>
                 FROM NAMED <urn:a> FROM NAMED <urn:empty> FROM NAMED <urn:missing>";
    for graph_index in [false, true] {
        let mut r = open_snapshot(
            &packed,
            Policy {
                graph_index,
                union: true,
                ..Policy::default()
            },
        )?;
        r.replay(); // Exclude the catalog read from the range count.
        let q = format!("SELECT ?g {scope} WHERE {{ GRAPH ?g {{ ?s <urn:p> ?o }} }}");
        let a = vec![Some("<urn:a>".into())];
        let b = vec![Some("<urn:b>".into())];
        assert_eq!(rows(&r, &q)?, [a.clone(), b.clone()]);
        let m = r.metrics();
        assert_eq!(m.calls, 1, "one scan for the named set");
        assert_eq!(m.segments_touched, 3, "skip excluded and default segments");
        assert_eq!(m.reads, 1, "coalesce adjacent sections across graphs");
        let q = format!(
            "SELECT ?g {scope} WHERE {{
            VALUES ?g {{ <urn:a> <urn:a> <urn:excluded> <urn:b> }}
            GRAPH ?g {{ ?s <urn:p> ?o }}
        }}"
        );
        assert_eq!(rows(&r, &q)?, [a.clone(), a.clone(), b.clone()]);
        let q = format!(
            "SELECT ?g {scope} WHERE {{
            VALUES ?g {{ <urn:a> UNDEF <urn:a> }}
            GRAPH ?g {{ ?s <urn:p> ?o FILTER(isIRI(?s)) }}
        }}"
        );
        assert_eq!(rows(&r, &q)?, [a.clone(), a.clone(), a.clone(), b.clone()]);
        let q = format!("SELECT ?g {scope} WHERE {{ GRAPH ?g {{}} }}");
        assert_eq!(rows(&r, &q)?, [a, b, vec![Some("<urn:empty>".into())]]);
        for body in ["", "?s ?p ?o", "<urn:s> <urn:p>+ ?o"] {
            let q = format!("SELECT * {scope} WHERE {{ GRAPH <urn:excluded> {{ {body} }} }}");
            assert!(rows(&r, &q)?.is_empty(), "{q}");
        }
    }
    Ok(())
}

#[test]
fn graph_values_fall_back_for_undef_and_other_graph_scopes() -> Result<()> {
    let tmp = dataset(
        &[
            ("urn:a", "<urn:a> <urn:p> <urn:o> ."),
            ("urn:b", "<urn:b> <urn:q> <urn:o> ."),
        ],
        Options::default(),
    )?;
    let r = open(&tmp, Policy::default())?;
    let q = "SELECT ?g WHERE { VALUES ?g { UNDEF <urn:a> } GRAPH ?g { ?s ?p ?o } }";
    assert_eq!(rows(&r, q)?.len(), 3);
    let q = "SELECT ?g WHERE {
        VALUES ?g { <urn:a> }
        GRAPH ?g { ?s <urn:p> ?o . GRAPH <urn:b> { ?other <urn:q> ?o } }
    }";
    assert_eq!(rows(&r, q)?, vec![vec![Some("<urn:a>".into())]]);
    let q = "SELECT ?g WHERE {
        VALUES ?g { <urn:a> }
        GRAPH ?g { ?s <urn:p> ?o FILTER EXISTS { GRAPH <urn:b> { ?other <urn:q> ?o } } }
    }";
    assert_eq!(rows(&r, q)?, vec![vec![Some("<urn:a>".into())]]);
    Ok(())
}

#[test]
fn optional_graph_probes_keep_bags_and_unmatched_bindings() -> Result<()> {
    let tmp = dataset(
        &[
            ("urn:a", "<urn:s> <urn:p> \"A\"@en ."),
            ("urn:a", "<urn:s> <urn:p> \"A\"@en .\n_:b <urn:q>  \"B\" ."),
            ("urn:empty", ""),
            ("urn:unrelated", "<urn:other> <urn:p> <urn:z> ."),
        ],
        Options::default(),
    )?;
    let mut rd = open(&tmp, Policy::default())?;
    let reference = open(
        &tmp,
        Policy {
            adaptive_joins: false,
            ..Policy::default()
        },
    )?;
    let q = "SELECT * WHERE {
        VALUES ?target { <urn:a> <urn:a> <urn:empty> <urn:missing> }
        OPTIONAL { GRAPH ?target { ?s ?p ?o } }
    }";
    let got = rows(&rd, q)?;
    assert_eq!(got, rows(&reference, q)?);
    assert_eq!(got.len(), 6);
    assert_eq!(
        got.iter().filter(|r| r.iter().any(Option::is_none)).count(),
        2
    );
    assert_eq!(
        rd.metrics().graph_lateral_joins,
        u64::from(cfg!(feature = "lateral"))
    );
    assert_eq!(reference.metrics().graph_lateral_joins, 0);
    if cfg!(feature = "lateral") {
        assert_eq!(rd.metrics().segments_touched, 2);
    }
    rd.replay();
    assert_eq!(rows(&rd, q)?, got);
    assert_eq!(rd.metrics().reads, 0);
    Ok(())
}

#[test]
fn optional_graph_planner_preserves_unbound_scopes_and_complex_patterns() -> Result<()> {
    let tmp = dataset(
        &[
            ("urn:a", "<urn:s> <urn:p> <urn:o> ."),
            ("urn:b", "<urn:x> <urn:p> <urn:o> ."),
        ],
        Options::default(),
    )?;
    let mut rd = open(&tmp, Policy::default())?;
    let reference = open(
        &tmp,
        Policy {
            adaptive_joins: false,
            ..Policy::default()
        },
    )?;
    for q in [
        "SELECT * WHERE { VALUES ?g { UNDEF <urn:a> } OPTIONAL { GRAPH ?g { ?s ?p ?o } } }",
        "SELECT * WHERE { { VALUES ?g { <urn:a> } } UNION { VALUES ?x { 1 } } OPTIONAL { GRAPH ?g { ?s ?p ?o } } }",
        "SELECT * WHERE { VALUES ?x { 1 } OPTIONAL { ?x <urn:points> ?g } OPTIONAL { GRAPH ?g { ?s ?p ?o } } }",
        "SELECT * WHERE { VALUES ?g { <urn:a> } OPTIONAL { GRAPH ?g { ?s ?p ?o } FILTER(?o = <urn:x>) } }",
        "SELECT * WHERE { VALUES ?g { <urn:a> } OPTIONAL { GRAPH ?g { ?s <urn:p> ?o } } }",
        "SELECT * WHERE { VALUES (?g ?s) { (<urn:a> <urn:x>) } OPTIONAL { GRAPH ?g { ?s ?p ?o } } }",
        "SELECT * WHERE { VALUES ?g { <urn:a> } OPTIONAL { GRAPH ?g { ?s ?p ?s } } }",
        "SELECT * WHERE { VALUES ?g { <urn:a> } OPTIONAL { GRAPH ?g { ?s ?p ?o . ?s ?q ?o } } }",
        "SELECT * FROM NAMED <urn:a> FROM NAMED <urn:b> WHERE { VALUES ?g { <urn:a> } OPTIONAL { GRAPH ?g { ?s ?p ?o } } }",
    ] {
        rd.replay();
        assert_eq!(rows(&rd, q)?, rows(&reference, q)?, "{q}");
        assert_eq!(rd.metrics().graph_lateral_joins, 0, "{q}");
    }
    Ok(())
}

#[test]
fn graphs_scope_collisions_join_and_empty_graph() -> Result<()> {
    let t = "<urn:x> <urn:p> <urn:y> .\n";
    let tmp = dataset(
        &[
            ("urn:a", t),
            ("urn:b", t),
            ("", t),
            ("urn:empty", ""),
            ("urn:a", t),
            ("urn:b", "<urn:x> <urn:q> <urn:z> ."),
        ],
        Options::default(),
    )?;
    let mut r = open(&tmp, Policy::default())?;
    assert_eq!(rows(&r, "SELECT ?g WHERE {GRAPH ?g {}}")?.len(), 3);
    assert_eq!(r.metrics().touched, 0);
    assert_eq!(
        rows(&r, "SELECT ?g WHERE {GRAPH ?g {?s <urn:p> ?o}}")?.len(),
        2
    );
    assert_eq!(
        rows(&r, "SELECT ?g WHERE {GRAPH ?g {?s <urn:p> ?o; <urn:q> ?x}}")?,
        vec![vec![Some("<urn:b>".into())]]
    );
    assert!(rows(&r, "SELECT ?s WHERE {GRAPH <urn:absent> {?s ?p ?o}}")?.is_empty());
    assert!(
        rows(
            &r,
            "SELECT ?s WHERE {GRAPH <urn:a> {?s <urn:p> ?o; <urn:q> ?x}}"
        )?
        .is_empty()
    );
    assert_eq!(
        rows(
            &r,
            "SELECT ?s WHERE {GRAPH <urn:a> {?s <urn:p> ?o} GRAPH <urn:b> {?s <urn:q> ?x}}"
        )?
        .len(),
        1
    );
    assert_eq!(rows(&r, "SELECT * WHERE {?s ?p ?o}")?.len(), 1);
    r.policy.union = true;
    assert_eq!(rows(&r, "SELECT * WHERE {?s ?p ?o}")?.len(), 2);
    assert_eq!(
        rows(&r, "SELECT * WHERE {?s <urn:p> ?o; <urn:q> ?x}")?.len(),
        1
    );
    assert_eq!(rows(&r, "SELECT * FROM <urn:a> WHERE {?s ?p ?o}")?.len(), 1);
    assert_eq!(
        rows(
            &r,
            "SELECT * FROM <urn:a> FROM <urn:b> FROM <urn:b> WHERE {?s ?p ?o}"
        )?
        .len(),
        2
    );
    assert_eq!(
        rows(
            &r,
            "SELECT ?s FROM <urn:a> FROM <urn:b> WHERE {?s <urn:p> ?o VALUES ?n {1 2}}"
        )?
        .len(),
        2
    );
    assert!(rows(&r, "SELECT * FROM NAMED <urn:a> WHERE {?s ?p ?o}")?.is_empty());
    assert!(rows(&r, "SELECT * FROM <urn:a> WHERE {GRAPH ?g {?s ?p ?o}}")?.is_empty());
    assert!(rows(&r, "SELECT * FROM <urn:missing> WHERE {?s ?p ?o}")?.is_empty());
    assert_eq!(
        rows(
            &r,
            "SELECT ?g FROM NAMED <urn:empty> FROM NAMED <urn:empty> FROM NAMED <urn:missing> WHERE {GRAPH ?g {}}"
        )?,
        vec![vec![Some("<urn:empty>".into())]]
    );
    assert!(
        rows(
            &r,
            "SELECT ?g FROM NAMED <urn:a> WHERE {VALUES ?g {<urn:b>} GRAPH ?g {?s ?p ?o}}"
        )?
        .is_empty()
    );
    Ok(())
}
#[test]
fn graph_dedup_only_tracks_overlapping_output_graphs() -> Result<()> {
    let triple = "<urn:s> <urn:p> <urn:o> .";
    let tmp = dataset(
        &[
            ("urn:a", triple),
            ("urn:b", triple),
            ("urn:a", triple),
            ("", triple),
        ],
        Options::default(),
    )?;
    let query = "SELECT ?s WHERE { GRAPH ?g { ?s ?p ?o } }";
    for graph_index in [false, true] {
        let mut r = open(
            &tmp,
            Policy {
                graph_index,
                ..Default::default()
            },
        )?;
        let expected = vec![vec![Some("<urn:s>".into())]; 2];
        assert_eq!(rows(&r, query)?, expected);
        // Two checks for urn:a. urn:b is a separate quad even after projection.
        assert_eq!(r.metrics().dedup_checks, 2);
        r.replay();
        assert_eq!(
            rows(&r, "SELECT ?s WHERE { GRAPH <urn:a> { ?s ?p ?o } }")?.len(),
            1
        );
        assert_eq!(r.metrics().dedup_checks, 2);
        r.replay();
        assert_eq!(rows(&r, "SELECT ?s WHERE { ?s ?p ?o }")?.len(), 1);
        assert_eq!(r.metrics().dedup_checks, 0);
        r.policy.union = true;
        r.replay();
        assert_eq!(rows(&r, "SELECT ?s WHERE { ?s ?p ?o }")?.len(), 1);
        assert_eq!(r.metrics().dedup_checks, 4);
        r.policy.graph_dedup = false;
        r.replay();
        assert_eq!(rows(&r, query)?, expected);
        assert_eq!(r.metrics().dedup_checks, 3);
    }
    Ok(())
}

#[test]
fn shared_terms_keep_dictionary_and_graph_identity() -> Result<()> {
    // The extra low-sorting term shifts local IDs in the second dictionary.
    let a = r#"<urn:s> <urn:p> "value"@fr .
               <urn:s> <urn:p> "value"^^<urn:type> ."#;
    let b = format!("{a}\n<urn:s> <urn:p> \"a\" .\n<urn:s> <urn:p> \"value\"@en .");
    let tmp = dataset(&[("urn:a", a), ("urn:b", &b)], Options::default())?;
    let q = "SELECT ?g ?s ?p ?o WHERE { GRAPH ?g { ?s ?p ?o } }";
    let baseline = open(
        &tmp,
        Policy {
            share_terms: false,
            graph_dedup: false,
            ..Default::default()
        },
    )?;
    let expected = rows(&baseline, q)?;
    assert_eq!(expected.len(), 6);
    assert_eq!(baseline.metrics().term_cache_bytes, 0);
    let mut r = open(&tmp, Policy::default())?;
    assert_eq!(rows(&r, q)?, expected);
    let m = r.metrics();
    assert_eq!((m.dedup_checks, m.term_hits, m.term_misses), (0, 4, 6));
    r.replay();
    assert_eq!(rows(&r, q)?, expected);
    let m = r.metrics();
    assert_eq!((m.reads, m.term_hits, m.term_misses), (0, 10, 0));
    Ok(())
}

#[test]
fn rdf_identity_and_blank_scope() -> Result<()> {
    let nt = r#"_:x <urn:p> "same"@en .
_:x <urn:p> "same"@fr .
_:x <urn:p> "01"^^<http://www.w3.org/2001/XMLSchema#integer> .
_:x <urn:p> "1"^^<http://www.w3.org/2001/XMLSchema#integer> .
_:x <urn:p> "same"@fr .
_:x <urn:q> <urn:значење> .
"#;
    let tmp = dataset(&[("urn:a", nt), ("urn:a", nt)], Options::default())?;
    let r = open(&tmp, Policy::default())?;
    let a = rows(
        &r,
        "SELECT ?s ?o WHERE {GRAPH <urn:a> {?s <urn:p> ?o; <urn:q> <urn:значење>}}",
    )?;
    assert_eq!(a.len(), 8);
    assert_ne!(a[0][0], a[7][0]);
    assert_eq!(
        rows(&r, "SELECT DISTINCT ?o WHERE {GRAPH ?g {?s <urn:p> ?o}}")?.len(),
        4
    );
    assert_eq!(
        rows(&r, "SELECT ?s WHERE {GRAPH ?g {?s <urn:p> \"same\"@en}}")?.len(),
        2
    );
    Ok(())
}
#[test]
fn masks_and_cross_page_boundaries() -> Result<()> {
    let mut text = String::new();
    for i in 0..5500 {
        use std::fmt::Write;
        writeln!(text, "<urn:s{i:04}> <urn:p> <urn:o> .")?
    }
    let tmp = dataset(&[("", &text)], Options::default())?;
    let mut r = open(&tmp, Policy::default())?;
    for mask in 0..8 {
        let mut pattern = ["?s", "?p", "?o"];
        for j in 0..3 {
            if mask & (1 << j) != 0 {
                pattern[j] = ["<urn:s2730>", "<urn:p>", "<urn:o>"][j]
            }
        }
        let v = rows(
            &r,
            &format!("SELECT (COUNT(*) AS ?n) WHERE {{ {} }}", pattern.join(" ")),
        )?;
        ensure!(v[0][0].as_ref().unwrap().starts_with(if mask & 1 == 0 {
            "\"5500\""
        } else {
            "\"1\""
        }));
    }
    let q = "SELECT ?s WHERE {?s <urn:p> <urn:o>}";
    r.replay();
    let warm = rows(&r, q)?;
    assert_eq!(r.metrics().reads, 0);
    let single = open(
        &tmp,
        Policy {
            single: true,
            ..Default::default()
        },
    )?;
    assert_eq!(rows(&single, q)?, warm);
    let grouped = open(&tmp, Policy::default())?;
    assert_eq!(rows(&grouped, q)?, warm);
    assert!(single.metrics().reads > grouped.metrics().reads);
    Ok(())
}
#[test]
fn dictionary_restarts_all_encodings() -> Result<()> {
    let mut words: Vec<_> = (0..1030)
        .map(|i| format!("<https://example.org/item/{i:05}>"))
        .collect();
    words.extend([
        "\"same\"@en".into(),
        "\"same\"@fr".into(),
        format!("\"{}\"", "X".repeat(4285)),
        "_:db1".into(),
        "<urn:значење>".into(),
    ]);
    words.sort();
    for flags in 0..8 {
        let mut table = vec![];
        if flags & PREFIX != 0 {
            table.push(b"<https://example.org/item/".to_vec())
        }
        let mut root = dict::header(flags, words.len() as u32, "urn:g", &table)?;
        let mut bytes = vec![];
        for a in words.chunks(512) {
            let raw = dict::encode(a, flags, &table)?;
            let data = if flags & ZSTD != 0 {
                zstd::bulk::compress(&raw, 3)?
            } else {
                raw.clone()
            };
            put_cell(&mut root, a[0].as_bytes())?;
            Pin::new(bytes.len() as u64, &data, raw.len())?.write(&mut root)?;
            bytes.extend(data);
        }
        let d = dict::Dict::parse(&root, "urn:g", 0, bytes.len() as u64)?;
        assert!(dict::Dict::parse(&root, "urn:other", 0, bytes.len() as u64).is_err());
        for (j, p) in d.pages.iter().enumerate() {
            let b = &bytes[p.0 as usize..p.end()? as usize];
            p.verify(b)?;
            let raw = if flags & ZSTD != 0 {
                zstd::bulk::decompress(b, p.2 as usize)?
            } else {
                b.to_vec()
            };
            let page = d.page(j, &raw)?;
            for k in 0..page.count {
                let key = words[j * TERMS + k].as_bytes();
                assert_eq!(page.word(k)?.as_ref(), key);
                assert_eq!(d.candidate(key), Some(j));
                assert_eq!(page.find(key)?, Some(k))
            }
            assert_eq!(page.find(b"<urn:missing>")?, None);
        }
    }
    Ok(())
}
#[test]
fn namespace_budget() {
    let mut ns = dict::Names::default();
    for i in 0..7000 {
        ns.add(format!("<http://{i}/x>").as_bytes(), i)
    }
    for i in 7000..8000 {
        ns.add(format!("<http://z/item/{i}>").as_bytes(), i);
        ns.add(format!("<urn:{}:z>", "x".repeat(1100)).as_bytes(), i)
    }
    assert_eq!(ns.table(), vec![b"<http://z/item/".to_vec()]);
}
#[test]
fn corrupted_pages_pins_and_ranges_fail_closed() -> Result<()> {
    let tmp = dataset(&[("", "<urn:x> <urn:p> <urn:y> .")], Options::default())?;
    let r = open(&tmp, Policy::default())?;
    let sec = &r.catalog.segments[0].sections[0];
    let view = r.section(0, sec);
    let d = view.dict()?;
    let root = &sec.indexes[0];
    let dir = s3graph::reader::entries(&view.page(root, Kind::Directory)?, 0, root.0)?;
    let leaf = view.leaves(0, [0; 3], [u32::MAX; 3])?;
    let path = tmp.path().join("store/00000.bin");
    let original = fs::read(&path)?;
    for pin in [&sec.root, &d.pages[0], root, &dir[0].pin, &leaf[0].pin] {
        let mut b = original.clone();
        b[pin.0 as usize] ^= 1;
        fs::write(&path, b)?;
        assert!(
            open(&tmp, Policy::default())?
                .query("SELECT * WHERE {?s ?p ?o}")
                .is_err()
        )
    }
    fs::write(tmp.path().join("store/catalog.z"), b"wrong")?;
    assert!(open(&tmp, Policy::default()).is_err());
    for (off, n, total) in [(5, 1, 5), (4, 2, 5), (0, 0, 10), (u64::MAX, 2, u64::MAX)] {
        assert!(validate(off, n, total).is_err())
    }
    assert!(Pin(u64::MAX, 1, 1, [0xaa; 32]).end().is_err());
    Ok(())
}
#[test]
fn adaptive_columns_and_fallback() -> Result<()> {
    let mut used = [false; 4];
    for codec in [Codec::AdaptiveV1, Codec::PackedV1, Codec::Raw] {
        for n in [1, 2, 15, 16, 17, 512, 2730] {
            for f in 0..3 {
                let rows: Vec<_> = (0..n)
                    .map(|i: u32| match f {
                        0 => [1, 2, i],
                        1 => [i, i % 13, if i.is_multiple_of(2) { i } else { i - 1 }],
                        _ => [i, u32::MAX - i * 13, i.wrapping_mul(415137)],
                    })
                    .collect();
                let page = pack::encode(&rows, codec);
                let raw = pack::raw(&rows);
                if page.data.len() == raw.len() {
                    assert_eq!(raw, page.data)
                } else {
                    for &m in &page.data[2..5] {
                        used[m as usize] = true
                    }
                    assert_eq!(pack::decode(&page.data, raw.len(), codec)?, raw);
                    assert!(pack::decode(&page.data[1..], raw.len(), codec).is_err());
                }
            }
        }
    }
    assert_eq!(used, [true; 4]);
    Ok(())
}

#[test]
fn aligned_raw_borrow_and_last_page() -> Result<()> {
    let data = (0..513)
        .map(|i| format!("<urn:s{i:03}> <urn:p> \"{i}\" .\n"))
        .collect::<String>();
    for aligned in [false, true] {
        let tmp = dataset(
            &[("urn:g", &data)],
            Options {
                codec: Codec::Raw,
                flags: 0,
                aligned,
            },
        )?;
        let rd = open(&tmp, Policy::default())?;
        let s = &rd.catalog.segments[0].sections[0];
        let v = rd.section(0, s);
        let d = v.dict()?;
        let p = d.pages.last().unwrap();
        if aligned {
            assert!(p.0.is_multiple_of(8) && s.root.0.is_multiple_of(8))
        }
        let b = v.page(p, Kind::Dictionary(false))?;
        let page = d.page(d.pages.len() - 1, &b)?;
        assert_eq!(page.count, 3);
        assert!(matches!(page.word(2)?, std::borrow::Cow::Borrowed(_)));
        assert_eq!(
            rows(&rd, "SELECT ?s WHERE { GRAPH ?g { ?s <urn:p> ?o }}")?.len(),
            513
        )
    }
    Ok(())
}

#[test]
fn long_literals_keep_v1_page_ids_and_graph() -> Result<()> {
    use std::fmt::Write;
    let mut nt = String::new();
    let mut expected = vec![];
    for i in 0..TERMS + 1 {
        let value = format!(
            "\"{i:04}{}\"@en",
            "q".repeat(if i == 0 { 58000 } else { 12400 })
        );
        writeln!(nt, "<urn:s{i:04}> <urn:p> {value} .")?;
        expected.push(vec![Some(value)]);
    }
    for flags in [0, PREFIX | FRONT | ZSTD] {
        let tmp = dataset(
            &[("urn:testnet", &nt)],
            Options {
                flags,
                ..Default::default()
            },
        )?;
        let rd = open(&tmp, Policy::default())?;
        let sec = &rd.catalog.segments[0].sections[0];
        let view = rd.section(0, sec);
        let dict = view.dict()?;
        assert_eq!(dict.pages.len(), 3);
        assert!(dict.pages[0].2 > 4 << 20);
        let q = "SELECT ?o WHERE { GRAPH <urn:testnet> { ?s <urn:p> ?o } }";
        ensure!(rows(&rd, q)? == expected, "literal round trip failed");
        for i in [0, 15, 16, 511, 512] {
            let value = expected[i][0].as_ref().unwrap();
            assert_eq!(view.lookup(&dict, value.as_bytes())?, Some(i as u32));
            let q = format!("SELECT ?s WHERE {{ GRAPH <urn:testnet> {{ ?s <urn:p> {value} }} }}");
            assert_eq!(rows(&rd, &q)?, vec![vec![Some(format!("<urn:s{i:04}>"))]]);
        }
        assert!(rows(&rd, "SELECT * WHERE { ?s ?p ?o }")?.is_empty());
    }
    Ok(())
}

#[test]
fn dictionary_bounds_depend_on_actual_page_count() -> Result<()> {
    for (stored, decoded) in [(10, 100_000), (u32::MAX, 8), (9, u32::MAX), (1, 5)] {
        let mut root = dict::header(ZSTD, 1, "", &[])?;
        put_cell(&mut root, b"<urn:key>")?;
        Pin(0, stored, decoded, [0; 32]).write(&mut root)?;
        assert!(dict::Dict::parse(&root, "", 0, u64::MAX).is_err());
    }
    assert!(dict::encode(&vec!["a".to_string(); TERMS + 1], 0, &[]).is_err());
    Ok(())
}

fn open_snapshot(path: &std::path::Path, policy: Policy) -> Result<Reader> {
    let anchor = serde_json::from_slice(&fs::read(path.join("pin.json"))?)?;
    Reader::open(Box::new(Local(path.into())), &anchor, policy)
}

#[test]
fn compact_preserves_bytes_scopes_and_local_ids() -> Result<()> {
    use s3graph::compact::compact;
    let docs = [
        ("urn:a", "<urn:s> <urn:p> \"x\"@en ."),
        ("urn:b", "<urn:s> <urn:p> \"y\"@fr ."),
        ("urn:a", "<urn:s> <urn:q> <urn:o> ."),
        ("", "<urn:s> <urn:p> \"z\" ."),
        ("urn:empty", ""),
    ];
    for aligned in [false, true] {
        let tmp = dataset(
            &docs,
            Options {
                aligned,
                ..Default::default()
            },
        )?;
        let src = tmp.path().join("store");
        let dst = tmp.path().join("packed");
        let again = tmp.path().join("again");
        let orig = open(&tmp, Policy::default())?;
        let summary = compact(&src, &dst, u64::MAX)?;
        assert_eq!(
            (
                summary.segments,
                summary.objects,
                summary.added_padding_bytes
            ),
            (4, 1, 0)
        );
        let input = (0..4)
            .map(|i| fs::read(src.join(object(i))))
            .collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(fs::read(dst.join(object(0)))?, input.concat());
        assert_eq!(
            summary.objects_bytes,
            input.iter().map(|b| b.len() as u64).sum::<u64>()
        );
        let packed = open_snapshot(&dst, Policy::default())?;
        assert_eq!(packed.catalog.format, PACKED_CATALOG);
        assert_eq!(packed.catalog.graphs, orig.catalog.graphs);
        assert_eq!(packed.catalog.segments[0].graph_id, Some(0));
        assert_eq!(packed.catalog.segments[3].graph_id, None);
        let mut expected_offset = 0;
        for (i, b) in input.iter().enumerate() {
            let s = &packed.catalog.segments[i];
            assert_eq!(
                s.placement,
                Some(Placement {
                    object_id: 0,
                    offset: expected_offset
                })
            );
            assert_eq!(
                s.sections[0].root,
                orig.catalog.segments[i].sections[0].root
            );
            assert!(packed.catalog.range(i, s.bytes - 1, 2).is_err());
            expected_offset += b.len() as u64;
        }
        let split = compact(&dst, &again, 1)?;
        assert_eq!(split.objects, 4);
        for (i, b) in input.iter().enumerate() {
            assert_eq!(fs::read(again.join(object(i)))?, *b);
        }
        assert!(compact(&src, &dst, 1).is_err());
        assert!(compact(&src, &tmp.path().join("bad"), 0).is_err());
        let split = open_snapshot(&again, Policy::default())?;
        let direct = open_snapshot(
            &dst,
            Policy {
                single: true,
                ..Default::default()
            },
        )?;
        for q in [
            "SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }",
            "SELECT * WHERE { GRAPH ?g {} }",
            "SELECT * WHERE { GRAPH <urn:a> { ?s <urn:p> ?v ; <urn:q> ?o } }",
            "SELECT * WHERE { ?s ?p ?o }",
        ] {
            let expected = rows(&orig, q)?;
            assert!(!expected.is_empty());
            for r in [&packed, &direct, &split] {
                assert_eq!(rows(r, q)?, expected);
            }
        }
        let union = Policy {
            union: true,
            ..Default::default()
        };
        let q = "SELECT * WHERE { ?s ?p ?o }";
        assert_eq!(
            rows(&open(&tmp, union)?, q)?,
            rows(&open_snapshot(&dst, union)?, q)?
        );
    }
    Ok(())
}

#[test]
fn coalesced_response_is_shared_and_charged_once() -> Result<()> {
    use bytes::Bytes;
    use s3graph::store::Store;
    struct Memory {
        catalog: Bytes,
        payload: Bytes,
    }
    impl Store for Memory {
        fn get(&self, name: &str, off: u64, n: usize, total: u64) -> Result<Bytes> {
            let data = match name {
                "catalog.z" => &self.catalog,
                "00000.bin" => &self.payload,
                _ => anyhow::bail!("unexpected key"),
            };
            ensure!(total == data.len() as u64);
            validate(off, n, total)?;
            Ok(data.slice(off as usize..off as usize + n))
        }
        fn remote(&self) -> bool {
            true
        }
    }
    let docs = [("urn:g", "<urn:x> <urn:p> <urn:o> ."); 20];
    let tmp = dataset(
        &docs,
        Options {
            flags: 0,
            codec: Codec::Raw,
            aligned: false,
        },
    )?;
    let dst = tmp.path().join("packed");
    s3graph::compact::compact(&tmp.path().join("store"), &dst, u64::MAX)?;
    let payload = Bytes::from(fs::read(dst.join(object(0)))?);
    let anchor = serde_json::from_slice(&fs::read(dst.join("pin.json"))?)?;
    let source = Memory {
        catalog: fs::read(dst.join("catalog.z"))?.into(),
        payload: payload.clone(),
    };
    let mut rd = Reader::open(Box::new(source), &anchor, Policy::default())?;
    let q = "SELECT * WHERE { GRAPH ?g { ?s ?p ?o } }";
    assert_eq!(rows(&rd, q)?.len(), 1);
    let m = rd.metrics();
    assert_eq!(
        (m.gets, m.touched, m.segments_touched, m.copied, m.gap_bytes),
        (2, 1, 20, 0, 0)
    );
    assert_eq!(m.cache_bytes, payload.len());
    for (i, seg) in rd.catalog.segments.iter().enumerate() {
        let sec = &seg.sections[0];
        let view = rd.section(i, sec);
        let d = view.dict()?;
        let p = &d.pages[0];
        let b = view.page(p, Kind::Dictionary(false))?;
        let off = seg.placement.unwrap().offset + p.0;
        assert_eq!(b.as_ptr(), payload[off as usize..].as_ptr());
    }
    rd.replay();
    assert_eq!(rows(&rd, q)?.len(), 1);
    assert_eq!(rd.metrics().gets, 0);
    Ok(())
}

#[test]
fn compact_gap_and_range_limits_and_page_verification() -> Result<()> {
    let tmp = dataset(
        &[
            ("urn:x", "<urn:a> <urn:p> <urn:b> ."),
            ("urn:y", "<urn:a> <urn:p> <urn:c> ."),
            ("urn:x", "<urn:a> <urn:p> <urn:d> ."),
        ],
        Options::default(),
    )?;
    let dst = tmp.path().join("packed");
    let summary = s3graph::compact::compact(&tmp.path().join("store"), &dst, u64::MAX)?;
    let orig = open(&tmp, Policy::default())?;
    let gap = orig.catalog.segments[1].bytes;
    let size = summary.objects_bytes;
    let q = "SELECT * WHERE { GRAPH <urn:x> { ?s ?p ?o } }";
    let expected = rows(&orig, q)?;
    assert_eq!(expected.len(), 2);
    for (max_gap_bytes, max_range_bytes, n) in [
        (gap, size, 1),
        (gap - 1, size, 2),
        (gap, size - 1, 2),
        (gap, 0, 2),
    ] {
        let rd = open_snapshot(
            &dst,
            Policy {
                max_gap_bytes,
                max_range_bytes,
                ..Default::default()
            },
        )?;
        assert_eq!(rows(&rd, q)?, expected);
        let m = rd.metrics();
        assert_eq!(m.reads, 1 + n);
        assert_eq!(m.gap_bytes, if n == 1 { gap } else { 0 });
        assert_eq!(m.bytes, summary.catalog_bytes + size - gap + m.gap_bytes);
        assert_eq!((m.touched, m.segments_touched), (1, 2));
    }
    let path = dst.join(object(0));
    let mut b = fs::read(&path)?;
    b[(size - orig.catalog.segments[2].bytes + orig.catalog.segments[2].sections[0].root.0)
        as usize] ^= 1;
    fs::write(path, b)?;
    assert!(open_snapshot(&dst, Policy::default())?.query(q).is_err());
    Ok(())
}

#[test]
fn invalid_physical_placements_are_rejected() -> Result<()> {
    use flate2::{Compression, write::ZlibEncoder};
    use sha2::{Digest, Sha256};
    let tmp = dataset(
        &[("urn:a", "<urn:x> <urn:p> <urn:o> ."); 2],
        Options::default(),
    )?;
    let dst = tmp.path().join("multi");
    s3graph::compact::compact(&tmp.path().join("store"), &dst, u64::MAX)?;
    let rd = open_snapshot(&dst, Policy::default())?;
    for case in 0..8 {
        let mut cat = rd.catalog.clone();
        let second = cat.segments[1].placement.as_mut().unwrap();
        match case {
            0 => second.offset -= 1,
            1 => second.offset += 1,
            2 => second.offset = u64::MAX,
            3 => second.object_id = 1,
            4 => cat.objects[0] += 1,
            5 => cat.segments[0].placement = None,
            6 => cat.format = CATALOG.into(),
            _ => cat.objects.push(0),
        };
        let mut enc = ZlibEncoder::new(vec![], Compression::fast());
        serde_json::to_writer(&mut enc, &cat)?;
        let b = enc.finish()?;
        let anchor = writer::Anchor {
            bytes: b.len() as u64,
            sha256: hex::encode(Sha256::digest(&b)),
        };
        assert!(
            writer::load_catalog(&b, &anchor).is_err(),
            "accepted malformed layout {case}"
        );
    }
    Ok(())
}

#[test]
fn large_section_ranges_use_the_segment_base_and_skip_missing_pages() -> Result<()> {
    let nt = (0..3000)
        .map(|i| format!("<urn:item:{i:04}> <urn:p> \"object-{i:04}\" .\n"))
        .collect::<String>();
    let tmp = dataset(
        &[("urn:a", "<urn:a> <urn:p> <urn:b> ."), ("urn:b", &nt)],
        Options {
            codec: Codec::Raw,
            flags: 0,
            aligned: true,
        },
    )?;
    let dst = tmp.path().join("multi");
    s3graph::compact::compact(&tmp.path().join("store"), &dst, u64::MAX)?;
    let rd = open_snapshot(&dst, Policy::default())?;
    let seg = &rd.catalog.segments[1];
    assert!(seg.placement.unwrap().offset > 0 && seg.bytes > 64 << 10);
    let d = rd.section(1, &seg.sections[0]).dict()?;
    let (a, b) = (&d.pages[0], &d.pages[2]);
    let gap = b.0 - a.end()?;
    let size = b.end()? - a.0;
    for (max_gap_bytes, merged) in [(gap, true), (gap - 1, false)] {
        let rd = open_snapshot(
            &dst,
            Policy {
                max_gap_bytes,
                max_range_bytes: size,
                ..Default::default()
            },
        )?;
        let view = rd.section(1, &rd.catalog.segments[1].sections[0]);
        let kind = Kind::Dictionary(false);
        view.gather(&[a, b], kind)?;
        let first = view.page(a, kind)?;
        let last = view.page(b, kind)?;
        let m = rd.metrics();
        assert_eq!(m.reads, if merged { 2 } else { 3 });
        assert_eq!(m.gap_bytes, if merged { gap } else { 0 });
        assert_eq!(
            m.cache_bytes,
            if merged {
                size as usize
            } else {
                (a.1 + b.1) as usize
            }
        );
        if merged {
            assert_eq!(
                first.as_ptr().wrapping_add((b.0 - a.0) as usize),
                last.as_ptr()
            );
        }
        assert_eq!(&*d.page(0, &first)?.word(0)?, d.keys[0]);
        assert_eq!(&*d.page(2, &last)?.word(0)?, d.keys[2]);
        let q = "SELECT ?o WHERE { GRAPH <urn:b> { <urn:item:2943> <urn:p> ?o } }";
        assert_eq!(
            rows(&rd, q)?,
            vec![vec![Some("\"object-2943\"".to_string())]]
        );
    }
    Ok(())
}

#[test]
fn independent_frames_preserve_lookup_scope_and_page_integrity() -> Result<()> {
    use std::fmt::Write;
    let mut nt = String::new();
    for i in 0..519 {
        writeln!(nt, "<urn:s{i:03}> <urn:p> \"ime-{i:03} čć\"@sr .")?;
    }
    let docs = [
        ("urn:one", nt.as_str()),
        ("urn:two", "<urn:x> <urn:p> <urn:s381> ."),
    ];
    let original = dataset(&docs, Options::default().with_frame_terms(512)?)?;
    let old = open(&original, Policy::default())?;
    let q = "SELECT ?g ?s ?o WHERE { GRAPH ?g { ?s <urn:p> ?o } }";
    let expected = rows(&old, q)?;
    assert_eq!(expected.len(), 520);
    for width in [16, 32, 64, 128] {
        let opts = Options::default().with_frame_terms(width)?;
        let tmp = dataset(&docs, opts)?;
        let dir = tmp.path().join("store");
        let packed = tmp.path().join("packed");
        let summary = s3graph::compact::compact(&dir, &packed, u64::MAX)?;
        assert_eq!((summary.objects, summary.added_padding_bytes), (1, 0));
        for path in [&dir, &packed] {
            let rd = open_snapshot(path, Policy::default())?;
            let v = rd.section(0, &rd.catalog.segments[0].sections[0]);
            let d = v.dict()?;
            assert_eq!(d.frame_terms, width);
            let b = v.dictionary_block(&d, 381)?;
            let word = d.block(0, 381 / width, &b)?.word(381 % width)?;
            assert_eq!(word.as_ref(), "\"ime-381 čć\"@sr".as_bytes());
            assert_eq!(rd.metrics().dictionary_frames, 1);
            assert!(rd.metrics().dictionary_decoded < u64::from(d.pages[0].2));
            assert_eq!(v.dictionary_block(&d, 381)?, b);
            assert_eq!(rd.metrics().dictionary_frames, 1);
            for i in [0, 15, 16, 31, 32, 63, 64, 127, 128, 381, 511, 512, 518] {
                let text = format!("\"ime-{i:03} čć\"@sr");
                assert_eq!(v.lookup(&d, text.as_bytes())?, Some(i));
            }
            assert_eq!(v.lookup(&d, b"<urn:z>")?, None);
            assert_eq!(rows(&rd, q)?, expected);
            assert_eq!(
                rows(
                    &rd,
                    "SELECT ?s WHERE { GRAPH <urn:two> { ?s <urn:p> ?x } GRAPH <urn:one> { ?x <urn:p> ?v } }"
                )?,
                vec![vec![Some("<urn:x>".into())]]
            );
            assert_eq!(rd.metrics().copied, 0);
        }
        // Corrupt a different frame from the one requested.
        let rd = open_snapshot(&dir, Policy::default())?;
        let v = rd.section(0, &rd.catalog.segments[0].sections[0]);
        let d = v.dict()?;
        let file = dir.join(object(0));
        let mut bytes = fs::read(&file)?;
        bytes[d.pages[0].end()? as usize - 1] ^= 1;
        fs::write(file, bytes)?;
        assert!(v.dictionary_block(&d, 0).is_err());
    }
    Ok(())
}

#[test]
fn defaults_use_independent_frames_and_a_lazy_reader_cache() -> Result<()> {
    let tmp = dataset(
        &[("urn:g", "<urn:s> <urn:p> \"literal\" .")],
        Options::default(),
    )?;
    let mut rd = open(&tmp, Policy::default())?;
    assert_eq!(rd.metrics().cache_bytes, 0);
    assert_eq!(rd.metrics().cache_limit_bytes, 64 << 20);
    let dict = rd.section(0, &rd.catalog.segments[0].sections[0]).dict()?;
    assert_eq!(dict.frame_terms, 64);
    assert_eq!(dict.flags, 31);
    assert_eq!(TERMS, 512);
    let q = "SELECT ?g ?s ?o WHERE {GRAPH ?g {?s <urn:p> ?o}}";
    let answer = rows(&rd, q)?;
    let bytes = rd.metrics().cache_bytes;
    rd.set_cache_mib(34)?;
    assert_eq!(rd.metrics().cache_bytes, bytes);
    assert_eq!(rd.metrics().cache_limit_bytes, 34 << 20);
    assert!(rd.set_cache_mib(0).is_err());
    assert!(rd.set_cache_mib(usize::MAX).is_err());
    assert_eq!(rd.metrics().cache_limit_bytes, 34 << 20);
    rd.replay();
    assert_eq!(rows(&rd, q)?, answer);
    assert_eq!(rd.metrics().reads, 0);
    assert_eq!(rd.metrics().dictionary_frames, 0);
    assert_eq!(rd.metrics().yielded, 1);
    Ok(())
}

#[test]
fn cli_frame_default_preserves_raw_and_legacy_builds() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let nt = tmp.path().join("sample.nt");
    fs::write(&nt, "<urn:s> <urn:p> <urn:o> .")?;
    for (args, expected) in [
        (vec![], 31),
        (vec!["--flags", "0"], 0),
        (vec!["--flags", "3"], 3),
        (vec!["--flags", "4"], 28),
        (vec!["--frame-terms", "512"], 7),
        (vec!["--frame-terms", "16"], 15),
    ] {
        let dir = tmp.path().join(expected.to_string());
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_s3graph"))
            .arg("build")
            .arg(&dir)
            .arg(&nt)
            .args(args)
            .output()?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let rd = open_snapshot(&dir, Policy::default())?;
        let d = rd.section(0, &rd.catalog.segments[0].sections[0]).dict()?;
        assert_eq!(d.flags, expected);
        assert_eq!(rows(&rd, "SELECT * WHERE { ?s ?p ?o }")?.len(), 1);
    }
    Ok(())
}

#[test]
fn subject_ranges_are_scoped_and_never_cache_a_partial_leaf() -> Result<()> {
    let data =
        "<urn:s> <urn:a> <urn:one> .\n<urn:s> <urn:b> <urn:two> .\n<urn:s> <urn:b> <urn:three> .";
    let t = dataset(
        &[
            ("urn:g", data),
            (
                "urn:g",
                "<urn:a> <urn:x> <urn:a> .\n<urn:s> <urn:b> <urn:four> .",
            ),
            ("urn:h", "<urn:s> <urn:b> <urn:five> ."),
        ],
        Options::default(),
    )?;
    let policy = Policy::default();
    let rd = open(&t, policy)?;
    let query = "SELECT ?v WHERE { GRAPH <urn:g> { <urn:s> <urn:b> ?v } }";
    let expected = rows(&rd, query)?;
    assert_eq!(expected.len(), 3);
    rd.query("SELECT ?v WHERE { GRAPH <urn:h> { <urn:s> <urn:b> ?v } }")?;
    assert_eq!(rows(&rd, query)?, expected);
    assert!(rd.metrics().subject_hits >= 2);
    assert_eq!(rd.metrics().copied, 0);
    let large = (0..ROWS + 20)
        .map(|i| format!("<urn:s> <urn:b> <urn:z{i:05}> .\n"))
        .collect::<String>();
    let t = dataset(&[("urn:g", large.as_str())], Options::default())?;
    let rd = open(&t, policy)?;
    for _ in 0..2 {
        assert_eq!(rows(&rd, query)?.len(), ROWS + 20);
    }
    assert_eq!(rd.metrics().subject_hits, 0);
    assert_eq!(rd.metrics().subject_ranges, 0);
    Ok(())
}

#[test]
fn graph_directory_matches_scan_for_split_and_interleaved_graphs() -> Result<()> {
    let nt = "<urn:s> <urn:p> <urn:o> .";
    let tmp = dataset(
        &[
            ("urn:z", nt),
            ("", nt),
            ("urn:a", nt),
            ("urn:z", "<urn:s> <urn:q> <urn:x> ."),
            ("urn:b", nt),
            ("urn:empty", ""),
            ("urn:z", nt),
        ],
        Options::default(),
    )?;
    let packed = tmp.path().join("packed");
    s3graph::compact::compact(&tmp.path().join("store"), &packed, u64::MAX)?;
    for path in [tmp.path().join("store"), packed] {
        let mut base = open_snapshot(
            &path,
            Policy {
                graph_index: false,
                subject_cache: false,
                prune_optional: false,
                ..Policy::default()
            },
        )?;
        let mut rd = open_snapshot(&path, Policy::default())?;
        let fixed = "SELECT ?p WHERE { GRAPH <urn:z> { <urn:s> ?p ?o } }";
        assert_eq!(rows(&rd, fixed)?, rows(&base, fixed)?);
        assert_eq!(rd.metrics().segment_checks, 3);
        assert_eq!(base.metrics().segment_checks, 6);
        for query in [
            "SELECT ?g WHERE { GRAPH ?g {} }",
            "SELECT ?g ?v WHERE { GRAPH ?g { ?s <urn:p> ?o OPTIONAL { ?s <urn:q> ?v } } }",
            "SELECT ?g ?v WHERE { VALUES ?g { <urn:z> <urn:absent> <urn:z> <urn:a> } GRAPH ?g { ?s <urn:p> ?o OPTIONAL { ?s <urn:q> ?v } } }",
            "SELECT * WHERE { GRAPH <urn:absent> { ?s ?p ?o } }",
            "SELECT * WHERE { ?s ?p ?o }",
        ] {
            assert_eq!(rows(&rd, query)?, rows(&base, query)?, "{query}");
        }
        rd.policy.union = true;
        base.policy.union = true;
        let q = "SELECT ?s ?v WHERE { ?s <urn:p> ?o OPTIONAL { ?s <urn:q> ?v } }";
        assert_eq!(rows(&rd, q)?, rows(&base, q)?);
    }
    Ok(())
}

#[test]
fn cli_defaults_use_bloom_graph_routing_subject_ranges_and_pruning() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let input = tmp.path().join("data.nt");
    fs::write(
        &input,
        "<urn:s> <urn:a> <urn:x> .\n<urn:s> <urn:b> <urn:y> .\n",
    )?;
    let dir = tmp.path().join("store");
    let cli = || std::process::Command::new(env!("CARGO_BIN_EXE_s3graph"));
    let build = cli()
        .arg("build")
        .arg(&dir)
        .arg(format!("urn:g={}", input.display()))
        .arg(format!("urn:h={}", input.display()))
        .output()?;
    ensure!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let rd = open_snapshot(&dir, Policy::default())?;
    let index = rd.catalog.predicate_index.as_ref().unwrap();
    assert_eq!(index.mode, s3graph::predicates::PredicateMode::BloomV1);
    assert!(index.rare.is_some());

    let file = tmp.path().join("query.rq");
    fs::write(
        &file,
        "SELECT ?x ?y ?z WHERE { GRAPH <urn:g> {
        <urn:s> <urn:a> ?x . <urn:s> <urn:b> ?y .
        OPTIONAL { <urn:s> <urn:missing> ?z }
    } }",
    )?;
    let query = cli().arg("query").arg(&dir).arg(file).output()?;
    ensure!(
        query.status.success(),
        "{}",
        String::from_utf8_lossy(&query.stderr)
    );
    let answer: serde_json::Value = serde_json::from_slice(&query.stdout)?;
    assert_eq!(
        answer["Select"]["rows"],
        serde_json::json!([["<urn:x>", "<urn:y>", null]])
    );
    let io: serde_json::Value = serde_json::from_slice(&query.stderr)?;
    assert_eq!(io["calls"], 2);
    assert_eq!(io["segment_checks"], 2);
    assert_eq!(io["optionals_removed"], 1);
    assert_eq!(io["subject_hits"], 1);
    assert_eq!(io["copied"], 0);
    Ok(())
}

#[test]
fn predicate_frequencies_count_distinct_terms_across_boundaries() -> Result<()> {
    // The same (s,p) spans two SPO pages. The shared object also crosses POS pages.
    let mut nt = String::new();
    for i in 0..ROWS + 7 {
        nt.push_str(&format!(
            "<urn:a> <urn:p> <urn:id{i}> .\n<urn:id{i}> <urn:p> <urn:z> .\n"
        ));
    }
    let tmp = dataset(&[("", &nt)], Options::default())?;
    let rd = open(&tmp, Policy::default())?;
    let freq = &rd.catalog.predicate_index.as_ref().unwrap().frequencies["<urn:p>"];
    assert_eq!(freq.len(), 1);
    let s3graph::predicates::Frequency(section, n, subjects, objects, bytes) = freq[0];
    assert_eq!(section, 0);
    assert_eq!(n as usize, 2 * (ROWS + 7));
    assert_eq!((subjects as usize, objects as usize), (ROWS + 8, ROWS + 8));
    let s = &rd.catalog.segments[0].sections[0];
    let view = rd.section(0, s);
    let pos = view.leaves(1, [0; 3], [u32::MAX; 3])?;
    assert_eq!(
        bytes,
        pos.iter().map(|leaf| u64::from(leaf.pin.1)).sum::<u64>()
    );
    let mut bad = rd.catalog.clone();
    bad.predicate_index
        .as_mut()
        .unwrap()
        .frequencies
        .get_mut("<urn:p>")
        .unwrap()[0]
        .2 = 0;
    assert!(writer::save(tmp.path(), &bad, Default::default()).is_err());
    Ok(())
}

#[cfg(feature = "lateral")]
#[test]
fn adaptive_joins_keep_bags_keys_graphs_and_fallbacks() -> Result<()> {
    let mut nt = String::new();
    for i in 0..3200 {
        nt.push_str(&format!("<urn:v{i}> <urn:large> \"{i}\"@en .\n"));
    }
    for i in 0..64 {
        nt.push_str(&format!("<urn:s{i}> <urn:class> <urn:t> .\n<urn:s{i}> <urn:p> <urn:v{i}> .\n<urn:s{i}> <urn:p> <urn:v{}> .\n<urn:s{i}> <urn:q> <urn:v{i}> .\n",i+1));
    }
    let extra = "<urn:s0> <urn:p> <urn:v1> .\n<urn:s1> <urn:q> <urn:v2> .\n<urn:s2> <urn:q> _:d .";
    let tmp = dataset(
        &[
            ("urn:g", &nt),
            ("urn:g", extra),
            ("urn:h", "<urn:s0> <urn:p> <urn:v9> ."),
        ],
        Options::default(),
    )?;
    let mut rd = open(&tmp, Policy::default())?;
    let mut reference = open(
        &tmp,
        Policy {
            adaptive_joins: false,
            ..Default::default()
        },
    )?;
    rd.set_planner(Planner::Adaptive)?;
    reference.set_planner(Planner::Stock)?;
    let body = "?s <urn:class> <urn:t> . ?s <urn:p> ?v . ?v <urn:large> ?label";
    let mixed = format!("SELECT ?s ?missing WHERE {{ GRAPH <urn:g> {{ {body} }} }}");
    let got = rows(&rd, &mixed)?;
    assert_eq!(got, rows(&reference, &mixed)?);
    assert_eq!(got.len(), 128);
    rd.policy.max_select_rows = 127;
    assert!(
        rd.query(&mixed)
            .unwrap_err()
            .to_string()
            .contains("answer budget")
    );
    rd.policy.max_select_rows = 128;
    rd.replay();
    assert_eq!(rows(&rd, &mixed)?, got);
    rd.policy.max_select_rows = Policy::default().max_select_rows;
    assert_eq!(got[0], got[1]);
    assert_eq!(got[0][1], None);
    let metrics = rd.metrics();
    assert_eq!(
        metrics.joins.iter().map(|j| j.strategy).collect::<Vec<_>>(),
        ["hash", "lateral"]
    );
    assert_eq!(metrics.joins[0].left_rows, 64);
    assert_eq!(metrics.joins[1].left_rows, 128);
    for q in [
        "SELECT ?s ?v WHERE { GRAPH <urn:g> { ?s <urn:p> ?v . ?s <urn:q> ?v } }",
        "SELECT ?s ?v WHERE { GRAPH <urn:g> { ?s <urn:p> ?t . ?s <urn:q> ?v } }",
        "SELECT ?s WHERE { GRAPH <urn:g> { ?s <urn:class> <urn:t> . ?s <urn:absent> ?v } }",
    ] {
        rd.replay();
        assert_eq!(rows(&rd, q)?, rows(&reference, q)?);
        assert!(!rd.metrics().joins.is_empty());
    }
    for q in [
        "SELECT ?s WHERE { GRAPH ?g { ?s <urn:p> ?v . ?s <urn:q> ?v } }",
        "SELECT ?s WHERE { GRAPH <urn:g> { ?s <urn:p> ?v . ?s <urn:q> ?s } }",
        "SELECT ?s WHERE { GRAPH <urn:g> { ?s <urn:p> ?v OPTIONAL { ?s <urn:q> ?v } } }",
        "SELECT ?s WHERE { GRAPH <urn:g> { ?s <urn:p> ?v . ?s <urn:q> ?v } } LIMIT 1",
    ] {
        rd.replay();
        assert_eq!(rows(&rd, q)?, rows(&reference, q)?);
        assert!(rd.metrics().joins.is_empty());
    }
    let union = format!("SELECT ?s ?v ?label WHERE {{ {body} }}");
    assert!(rows(&rd, &union)?.is_empty());
    rd.set_planner(Planner::default())?;
    rd.policy.union = true;
    reference.policy.union = true;
    let expected = rows(&reference, &union)?;
    assert_eq!(expected.len(), 129);
    assert_eq!(rows(&rd, &union)?, expected);
    let planning = rd.metrics().planning;
    assert_eq!(planning.planner_requested, "hypergraph");
    assert_eq!(planning.fallback_reason, Some("scope"));
    assert_eq!(planning.planner_used, "adaptive");
    rd.catalog
        .predicate_index
        .as_mut()
        .unwrap()
        .frequencies
        .remove("<urn:p>");
    assert_eq!(rows(&rd, &union)?, expected);
    rd.catalog
        .predicate_index
        .as_mut()
        .unwrap()
        .frequencies
        .clear();
    rd.replay();
    assert_eq!(rows(&rd, &union)?, expected);
    assert!(rd.metrics().joins.is_empty());
    Ok(())
}

#[test]
fn subject_descriptors_keep_several_subjects_in_one_section() -> Result<()> {
    let tmp = dataset(
        &[("", "<urn:a> <urn:p> <urn:x> .\n<urn:b> <urn:p> <urn:y> .")],
        Options::default(),
    )?;
    let mut rd = open(&tmp, Policy::default())?;
    let query = |s| format!("SELECT ?x WHERE {{ <urn:{s}> <urn:p> ?x }}");
    let a = rows(&rd, &query("a"))?;
    let b = rows(&rd, &query("b"))?;
    rd.replay();
    assert_ne!(a, b);
    assert_eq!(rows(&rd, &query("a"))?, a);
    assert_eq!(rows(&rd, &query("b"))?, b);
    assert_eq!(rd.metrics().subject_hits, 2);
    Ok(())
}

#[test]
fn select_budget_is_per_answer_and_never_truncates() -> Result<()> {
    let tmp = dataset(
        &[("", "<urn:a> <urn:p> <urn:x> .\n<urn:b> <urn:p> <urn:y> .")],
        Options::default(),
    )?;
    let mut reader = open(&tmp, Policy::default())?;
    assert_eq!(reader.policy.max_select_rows, usize::MAX);
    let q = "SELECT ?s WHERE { ?s <urn:p> ?v }";
    reader.policy.max_select_rows = 1;
    assert!(
        reader
            .query(q)
            .unwrap_err()
            .to_string()
            .contains("answer budget")
    );
    reader.policy.max_select_rows = 2;
    for _ in 0..2 {
        assert_eq!(rows(&reader, q)?.len(), 2);
    }
    Ok(())
}

#[test]
fn streaming_select_crosses_both_former_limits_on_each_executor() -> Result<()> {
    use s3graph::query::QueryStream;
    const N: usize = 257;
    let mut nt = String::new();
    // The writer emits the planner's frequency statistics only for
    // multi-page sections. Keep the extra predicate out of the join.
    for i in 0..ROWS {
        nt.push_str(&format!("<urn:other{i}> <urn:other> <urn:value> .\n"));
    }
    let padding = "x".repeat(260);
    for i in 0..N {
        nt.push_str(&format!(
            "<urn:hub> <urn:left> <urn:l{i}> .\n<urn:hub> <urn:right> \"{i}-{padding}\"@en .\n"
        ));
    }
    let tmp = dataset(&[("", &nt)], Options::default())?;
    let q = "SELECT ?l ?r ?unused WHERE { ?s <urn:left> ?l . ?s <urn:right> ?r }";
    for planner in [Planner::Stock, Planner::Adaptive, Planner::Hypergraph] {
        if !cfg!(feature = "lateral") && planner != Planner::Stock {
            continue;
        }
        let mut rd = open(&tmp, Policy::default())?;
        rd.set_planner(planner)?;
        let QueryStream::Select { vars, rows } = rd.query_stream(q)? else {
            panic!()
        };
        assert_eq!(vars, ["l", "r", "unused"]);
        let mut seen = vec![false; N * N];
        let mut bytes = 0;
        for row in rows {
            let row = row?;
            let left = row[0].as_deref().unwrap();
            let right = row[1].as_deref().unwrap();
            assert_eq!(row[2], None);
            assert!(right.ends_with("\"@en"));
            let i: usize = left[6..left.len() - 1].parse()?;
            let j: usize = right[1..].split_once('-').unwrap().0.parse()?;
            assert!(!std::mem::replace(&mut seen[i * N + j], true));
            bytes += left.len() + right.len();
        }
        assert!(seen.iter().all(|x| *x) && bytes > 16 << 20);
        assert_eq!(rd.metrics().planning.planner_used, planner.name());
        assert_eq!(!rd.metrics().joins.is_empty(), planner == Planner::Adaptive);
    }
    Ok(())
}

#[test]
fn stream_cancellation_and_output_errors_stop_scanning() -> Result<()> {
    use s3graph::query::QueryStream;
    use std::io;
    let nt: String = (0..500)
        .map(|i| format!("<urn:s{i}> <urn:p> <urn:o> .\n"))
        .collect();
    let tmp = dataset(&[("", &nt)], Options::default())?;
    let mut reader = open(&tmp, Policy::default())?;
    let q = "SELECT ?s WHERE { ?s <urn:p> ?o }";
    let QueryStream::Select { mut rows, .. } = reader.query_stream(q)? else {
        panic!()
    };
    assert!(rows.next().transpose()?.is_some());
    drop(rows);
    assert_eq!(reader.metrics().yielded, 1);
    reader.replay();
    // Filling this small destination forces a real write error mid-answer.
    let mut dst = [0u8; 90];
    let err = reader
        .query_stream(q)?
        .write_json(&mut dst[..])
        .unwrap_err();
    assert!(
        err.downcast_ref::<io::Error>().is_some()
            || err.downcast_ref::<serde_json::Error>().is_some()
    );
    assert!((1..500).contains(&reader.metrics().yielded));
    reader.policy.max_select_rows = 1;
    let QueryStream::Select { mut rows, .. } = reader.query_stream(q)? else {
        panic!()
    };
    assert!(rows.next().transpose()?.is_some());
    assert!(
        rows.next()
            .unwrap()
            .unwrap_err()
            .to_string()
            .contains("max_select_rows")
    );
    assert!(rows.next().is_none());
    drop(rows);
    assert_eq!(
        self::rows(&reader, &format!("{q} LIMIT 1 OFFSET 2"))?.len(),
        1
    );
    reader.policy.max_select_rows = 0;
    assert_eq!(self::rows(&reader, &format!("{q} LIMIT 0"))?.len(), 0);
    assert!(reader.query(q).is_err());
    Ok(())
}

#[test]
fn frame_pins_authenticate_only_requested_ranges_and_full_scans_verify_everything() -> Result<()> {
    use rand::{RngCore, SeedableRng, rngs::StdRng};
    use std::fmt::Write;
    let mut rng = StdRng::seed_from_u64(0x226);
    let mut nt = String::new();
    let mut target = String::new();
    for i in 0..245 {
        let mut noise = [0u8; 5000];
        rng.fill_bytes(&mut noise);
        let term = format!("\"{i:03}-{}\"", hex::encode(noise));
        writeln!(nt, "<urn:s{i:03}> <urn:p> {term} .")?;
        if i == 170 {
            target = term;
        }
    }
    let tmp = dataset(&[("urn:g", &nt)], Options::default())?;
    let rd = open(&tmp, Policy::default())?;
    let view = rd.section(0, &rd.catalog.segments[0].sections[0]);
    let d = view.dict()?;
    assert_eq!(d.pages.len(), 1);
    assert_ne!(d.flags & FRAME_PINS, 0);
    assert!(d.pages[0].1 > 1 << 20);
    let before = rd.metrics();
    assert_eq!(view.lookup(&d, target.as_bytes())?, Some(170));
    let stats = rd.metrics();
    assert_eq!(stats.reads - before.reads, 1);
    assert_eq!(stats.dictionary_frames, 1);
    assert!(stats.bytes - before.bytes < u64::from(d.pages[0].1) / 2);
    assert_eq!(view.lookup(&d, target.as_bytes())?, Some(170));
    assert_eq!(rd.metrics().reads, stats.reads);
    assert_eq!(view.lookup(&d, b"<urn:s244>")?, Some(490));
    assert_eq!(
        rd.metrics().reads,
        stats.reads,
        "tail already arrived with root"
    );
    let direct = open(
        &tmp,
        Policy {
            max_gap_bytes: 0,
            ..Default::default()
        },
    )?;
    let single = direct.section(0, &direct.catalog.segments[0].sections[0]);
    let dict = single.dict()?;
    let reads = direct.metrics().reads;
    assert_eq!(single.lookup(&dict, b"<urn:s244>")?, Some(490));
    assert_eq!(direct.metrics().reads, reads + 1);

    let mut full = open(&tmp, Policy::default())?;
    full.replay(); // Exclude the initial catalog fetch.
    let scan = full.section(0, &full.catalog.segments[0].sections[0]);
    let mut count = 0;
    scan.scan_terms(|_| {
        count += 1;
        Ok(())
    })?;
    assert_eq!(count, d.n);
    assert_eq!(full.metrics().reads, 2, "one root and one page");

    // A corrupt final frame is present in the coalesced tail. A different
    // frame remains usable. Consuming the bad frame or whole page must fail.
    let file = tmp.path().join("store").join(object(0));
    let mut bytes = fs::read(&file)?;
    bytes[d.pages[0].end()? as usize - 1] ^= 1;
    fs::write(&file, bytes)?;
    let bad = open(&tmp, Policy::default())?;
    let v = bad.section(0, &bad.catalog.segments[0].sections[0]);
    let dict = v.dict()?;
    assert_eq!(v.lookup(&dict, target.as_bytes())?, Some(170));
    assert!(v.dictionary_block(&dict, 490).is_err());
    assert!(v.scan_terms(|_| Ok(())).is_err());
    Ok(())
}
