use anyhow::Result;
use s3graph::{
    compact::compact,
    format::{Catalog, Segment, object},
    prepare,
    query::Answer,
    reader::{
        Policy, Reader,
        persistent::{OBJECT, reindex},
    },
    store::Local,
    tx::Database,
    writer::{self, Anchor, Sizes, Writer},
};
use std::{
    fs::{self, File},
    path::Path,
};

fn open(dir: &Path) -> Result<Reader> {
    let anchor: Anchor = serde_json::from_reader(File::open(dir.join("pin.json"))?)?;
    Reader::open(Box::new(Local(dir.to_owned())), &anchor, Policy::default())
}

fn rows(rd: &mut Reader, s: &str) -> Result<Vec<Vec<Option<String>>>> {
    rd.replay();
    let Answer::Select { mut rows, .. } = rd.query(s)? else {
        panic!("expected SELECT")
    };
    rows.sort();
    Ok(rows)
}
const FIXED: &str = "SELECT * WHERE {<urn:s4> ?p ?o}";

#[test]
fn old_snapshot_backfill_and_packing_preserve_every_role() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let old = tmp.path().join("old");
    fs::create_dir(&old)?;
    let mut sizes = Sizes::default();
    let opts = writer::Options::default();
    let mut catalog = Catalog::new(opts.codec, false);
    // Partial final lane group, multiple sections per object, and duplicates.
    for i in 0..35 {
        let mut w = Writer::new(File::create_new(old.join(object(i)))?, opts);
        let mut sections = vec![];
        for id in [2 * i, 2 * i + 1] {
            let terms = vec![
                format!("<urn:o{id}>"),
                "<urn:p>".to_string(),
                format!("<urn:s{id}>"),
            ];
            sections.push(w.memory("", &terms, &mut [[2, 1, 0]])?);
        }
        let info = w.finish()?;
        sizes.add(&info);
        catalog.segments.push(Segment {
            placement: None,
            graph_id: None,
            bytes: info.objects_bytes,
            sections,
        });
    }
    writer::save(&old, &catalog, sizes)?;
    let mut legacy = open(&old)?;
    for _ in 0..2 {
        assert_eq!(rows(&mut legacy, FIXED)?.len(), 1);
    }
    assert_eq!(legacy.metrics().ibf_builds, 1);
    legacy.set_adaptive_ibf(false);
    let indexed = tmp.path().join("indexed");
    let len = reindex(&old, &indexed)?;
    assert_eq!(len, fs::metadata(indexed.join(OBJECT))?.len());
    assert!(!old.join(OBJECT).exists());
    let packed = tmp.path().join("packed");
    compact(&indexed, &packed, 16384)?;
    let mut rd = open(&packed)?;
    assert_eq!(rd.metrics().reads, 1);
    for id in 0..71 {
        for pattern in [
            format!("<urn:s{id}> ?p ?o"),
            format!("?s ?p <urn:o{id}>"),
            format!("<urn:s{id}> ?p <urn:o{id}>"),
            format!("<urn:o{id}> ?p ?o"),
        ] {
            let q = format!("SELECT * WHERE {{ {pattern} }}");
            assert_eq!(rows(&mut rd, &q)?, rows(&mut legacy, &q)?);
            assert_eq!(rd.metrics().ibf_probes, 1);
            if id > 0 {
                assert_eq!(rd.metrics().ibf_page_reads, 0);
            }
        }
    }
    let mut b = fs::read(packed.join(OBJECT))?;
    b[0] ^= 1;
    fs::write(packed.join(OBJECT), b)?;
    let mut corrupt = open(&packed)?;
    assert!(
        rows(&mut corrupt, FIXED)
            .unwrap_err()
            .to_string()
            .contains("IBF page digest")
    );
    corrupt.set_adaptive_ibf(false);
    assert_eq!(rows(&mut corrupt, FIXED)?.len(), 1);
    Ok(())
}

#[test]
fn offline_writer_has_the_same_directory_and_bytes_as_backfill() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut inputs = vec![];
    for id in 0..10 {
        let source = tmp.path().join(format!("{id}.nt"));
        fs::write(
            &source,
            format!("<urn:s{id}> <urn:p> \"hi\"@en .\n<urn:s4> <urn:p> <urn:o> ."),
        )?;
        let dir = tmp.path().join(format!("p{id}"));
        prepare::prepare(&source, &dir, &format!("d{id}"))?;
        inputs.push(dir);
    }
    let built = tmp.path().join("built");
    let sizes = writer::from_prepared(
        inputs.iter().map(|p| (p.as_path(), "")),
        &built,
        Default::default(),
    )?;
    assert!(sizes.ibf_bytes > 0);
    let copied = tmp.path().join("copy");
    reindex(&built, &copied)?;
    for name in [OBJECT, "catalog.z", "pin.json"] {
        assert_eq!(fs::read(built.join(name))?, fs::read(copied.join(name))?);
    }
    let mut reader = open(&built)?;
    reader.set_read_limits(s3graph::reader::ReadLimits {
        bytes: 1,
        ..Default::default()
    });
    assert!(
        rows(&mut reader, FIXED)
            .unwrap_err()
            .to_string()
            .contains("query I/O budget exhausted")
    );
    let m = reader.metrics();
    assert_eq!((m.reads, m.ibf_page_reads, m.ibf_page_bytes), (0, 0, 0));
    reader.set_read_limits(Default::default());
    assert_eq!(rows(&mut reader, FIXED)?.len(), 2);
    assert_eq!(reader.metrics().ibf_page_reads, 1);
    assert_eq!(
        rows(&mut reader, "SELECT * WHERE {?s ?p \"hi\"@en}")?.len(),
        10
    );
    assert_eq!(
        rows(&mut reader, "SELECT * WHERE {?s <urn:p> ?o}")?.len(),
        11
    );
    assert_eq!(reader.metrics().ibf_probes, 0);
    Ok(())
}

#[test]
fn range_backed_transaction_survives_masks_restart_compaction_restore_and_gc() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let graph = (0..8)
        .map(|i| format!("GRAPH <urn:g{i}> {{ <urn:x{i}> <urn:p> <urn:y> }}"))
        .collect::<Vec<_>>()
        .join(" ");
    let many = (0..3000)
        .map(|i| format!("<urn:s{i}> <urn:p> <urn:o{i}> ."))
        .collect::<String>();
    let db = Database::local(tmp.path())?;
    let first = db.update(
        "initial",
        &format!("INSERT DATA {{ {graph} GRAPH <urn:large> {{ {many} }} }}"),
    )?;
    drop(db);
    let db = Database::local(tmp.path())?;
    let q = "SELECT * WHERE {GRAPH ?g {<urn:s4> ?p ?o}}";
    let mut old = db.snapshot(None)?;
    let expected = rows(&mut old.reader, q)?;
    assert_eq!(expected.len(), 1);
    assert_eq!(old.reader.metrics().ibf_page_reads, 1);
    db.update(
        "remove",
        "DELETE DATA { GRAPH <urn:large> { <urn:s4> <urn:p> <urn:o4> } }",
    )?;
    assert!(rows(&mut db.snapshot(None)?.reader, q)?.is_empty());
    db.compact_graph("compact", "urn:large")?;
    assert!(rows(&mut db.snapshot(None)?.reader, q)?.is_empty());
    assert_eq!(rows(&mut old.reader, q)?, expected);
    drop(old);
    db.restore("restore", first.version)?;
    db.gc(1)?;
    assert_eq!(rows(&mut db.snapshot(None)?.reader, q)?, expected);
    Ok(())
}

#[test]
fn rdf_larger_than_32_mib_routes_on_first_query_with_a_small_cache() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let source = tmp.path().join("large");
    fs::create_dir(&source)?;
    let opts = writer::Options {
        flags: 0,
        ..Default::default()
    };
    let mut catalog = Catalog::new(opts.codec, false);
    let mut sizes = Sizes::default();
    // Uncompressed terms make the input span the old learning threshold
    // without requiring a large fixture or a multi-million-row sort.
    let mut terms: Vec<_> = (0..70)
        .map(|i| format!("\"{i:02}{}\"", "a".repeat(61_000)))
        .collect();
    terms.push("<urn:p>".into());
    terms.push(String::new());
    for i in 0..8 {
        terms[71] = format!("<urn:s{i}>");
        let mut rows: Vec<_> = (0..70).map(|j| [71, 70, j]).collect();
        let mut writer = Writer::new(File::create_new(source.join(object(i)))?, opts);
        let section = writer.memory("", &terms, &mut rows)?;
        let info = writer.finish()?;
        sizes.add(&info);
        catalog.segments.push(Segment {
            graph_id: None,
            placement: None,
            bytes: info.objects_bytes,
            sections: vec![section],
        });
    }
    assert!(sizes.objects_bytes > 32 << 20);
    writer::save(&source, &catalog, sizes)?;
    let indexed = tmp.path().join("indexed");
    let bytes = reindex(&source, &indexed)?;
    let mut rd = open(&indexed)?;
    rd.set_cache_mib(1)?;
    let select = "SELECT (COUNT(*) AS ?n) WHERE {<urn:s4> ?p ?o}";
    let counts = rows(&mut rd, select)?;
    let stats = rd.metrics();
    assert_eq!((stats.ibf_page_reads, stats.ibf_builds), (1, 0));
    assert!(stats.ibf_page_bytes < bytes);
    assert!(stats.segment_checks < 8 && stats.cache_bytes <= 1 << 20);
    rd.set_adaptive_ibf(false);
    assert_eq!(counts, rows(&mut rd, select)?);
    assert!(counts[0][0].as_ref().unwrap().contains("70"));
    Ok(())
}
