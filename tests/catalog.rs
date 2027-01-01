use anyhow::Result;
use bytes::Bytes;
use s3graph::{
    catalog::{self, CatalogView},
    format::{Catalog, Codec, PACKED_CATALOG, Pin, Placement, Section, Segment},
    predicates::{Frequency, PredicateIndex, PredicateMode},
    writer::Anchor,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

fn pin(b: &[u8]) -> Anchor {
    Anchor {
        bytes: b.len() as u64,
        sha256: hex::encode(Sha256::digest(b)),
    }
}
fn parse(b: Bytes) -> Result<CatalogView> {
    let a = pin(&b);
    CatalogView::open(b, &a)
}
fn fixture() -> Catalog {
    let mut c = Catalog::new(Codec::AdaptiveV1, false);
    c.graphs.push("urn:g".to_owned());
    c.segments.push(Segment {
        placement: None,
        graph_id: Some(0),
        bytes: 4,
        sections: vec![Section {
            ibf: vec![],
            start: 0,
            triples: 1,
            root: Pin(3, 1, 1, [0xdd; 32]),
            indexes: [
                Pin(0, 1, 1, [0xaa; 32]),
                Pin(1, 1, 1, [0xbb; 32]),
                Pin(2, 1, 1, [0xcc; 32]),
            ],
            predicates: vec![],
            objects: vec![],
            subjects: None,
        }],
    });
    c
}

#[test]
fn exact_bytes_and_unaligned_views() -> Result<()> {
    let c = fixture();
    let b = catalog::encode(&c)?;
    // Build an independent wire fixture. Every byte has a defined meaning.
    let mut want = b"R226CAT1".to_vec();
    want.extend([0, 2, 1, 0]);
    want.extend([1, 0, 0, 0, 5, 0, 0, 0]);
    want.extend(b"urn:g");
    want.extend([0; 4]); // no physical layout
    want.extend([1, 0, 0, 0, 213, 0, 0, 0]);
    want.extend([0; 4]); // graph zero
    want.extend(4u64.to_le_bytes());
    want.extend([1, 0, 0, 0, 193, 0, 0, 0]);
    want.extend(0u64.to_le_bytes());
    want.extend(1u64.to_le_bytes());
    for (i, hash) in [0xaa, 0xbb, 0xcc, 0xdd].into_iter().enumerate() {
        want.extend((i as u64).to_le_bytes());
        want.extend(1u32.to_le_bytes());
        want.extend([hash; 32]);
    }
    want.push(0);
    assert_eq!(b.len(), 250);
    assert_eq!(b, want);
    for skew in 0..8 {
        let mut buf = vec![0; skew];
        buf.extend(&b);
        let data = Bytes::from(buf).slice(skew..);
        let view = parse(data.clone())?;
        assert_eq!(view.graph_name(0).as_ptr(), data[20..].as_ptr());
        let sec = view.sections(0).next().unwrap();
        assert_eq!(sec.root(), c.segments[0].sections[0].root);
        assert_eq!(view.range(0, 1, 2)?.end, 3);
        assert_eq!(sec.index(1).3, [0xbb; 32]);
        assert!(!view.is_materialized());
        assert_eq!(
            serde_json::to_vec(&view.into_owned())?,
            serde_json::to_vec(&c)?
        );
    }
    Ok(())
}

#[test]
fn malformed_tables_fail_even_with_valid_outer_digest() -> Result<()> {
    let mut c = fixture();
    let b = catalog::encode_raw(&c)?;
    for n in 0..b.len() {
        assert!(
            parse(Bytes::copy_from_slice(&b[..n])).is_err(),
            "accepted prefix {n}"
        );
    }
    for i in [
        0, 8, 9, 10, 11, 12, 16, 20, 25, 29, 33, 37, 45, 49, 53, 57, 117, 249,
    ] {
        let mut bad = b.clone();
        bad[i] = 0xff;
        assert!(parse(bad.into()).is_err(), "accepted offset {i}");
    }
    let mut bad = b.clone();
    bad.push(0);
    assert!(parse(bad.into()).is_err());
    let mut wrong = pin(&b);
    wrong.sha256 = "0".repeat(64);
    assert!(CatalogView::open(b.into(), &wrong).is_err());
    c.graphs.push("urn:second".to_owned());
    let mut bad = catalog::encode_raw(&c)?;
    bad[16..20].copy_from_slice(&16u32.to_le_bytes());
    assert!(parse(bad.into()).is_err()); // first end beyond the last
    let mut bad = catalog::encode_raw(&c)?;
    bad[29..39].copy_from_slice(b"urn:g     ");
    assert!(parse(bad.into()).is_err());
    Ok(())
}

#[test]
fn packed_optional_summaries_frequencies_and_zstd_limits() -> Result<()> {
    let mut c = fixture();
    c.format = PACKED_CATALOG.to_owned();
    c.alignment = 8;
    c.segments[0].placement = Some(Placement {
        object_id: 0,
        offset: 0,
    });
    c.objects.push(4);
    let sec = &mut c.segments[0].sections[0];
    sec.predicates = vec!["<urn:p>".into(), "<urn:q>".into()];
    sec.objects = vec!["\"voće\"@sr".into()];
    sec.subjects = Some(["<urn:a>".into(), "<urn:z>".into()]);
    c.predicate_index = Some(PredicateIndex {
        mode: PredicateMode::Local,
        entries: vec![("<urn:p>".into(), vec![0, 2])],
        rare: None,
        values: vec![(0, 0x123456789, 1)],
        frequencies: BTreeMap::from([("<urn:p>".to_owned(), vec![Frequency(0, 1, 1, 1, 23)])]),
    });
    for i in 1..40 {
        let mut extra = c.segments[0].clone();
        extra.graph_id = None;
        extra.placement.as_mut().unwrap().offset = i * 4;
        c.segments.push(extra);
    }
    c.objects[0] = 160;
    let z = catalog::encode(&c)?;
    assert!(z.starts_with(b"R226ZST1"));
    let mut bad = z.clone();
    bad[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(parse(bad.into()).is_err());
    let mut bad = z.clone();
    bad.extend(&z[12..]);
    assert!(parse(bad.into()).is_err());
    assert!(parse(Bytes::copy_from_slice(&z[..z.len() - 1])).is_err());
    let raw = catalog::encode_raw(&c)?;
    let mut bad = raw.clone();
    let compact = cfg!(any(feature = "compact-path-stats", feature = "bench-paths"));
    assert_eq!(raw[11], if compact { 0xa2 } else { 0x82 });
    // Construct a compact record independently of the active writer. A
    // default build must also read catalogs created by opt-in writers.
    let mut small = raw.clone();
    let end = small.len() - 20;
    let start = end - if compact { 12 } else { 36 };
    let dir = start - (4 + "<urn:p>".len()) - 4;
    small[11] |= 0x20;
    small[dir..dir + 4].copy_from_slice(&23u32.to_le_bytes());
    small.splice(start..end, [0, 0, 0, 0, 1, 0, 1, 0, 1, 0, 23, 0]);
    if compact {
        assert_eq!(small, raw);
    }
    let view = parse(Bytes::from(small))?;
    assert!(!view.is_materialized());
    assert_eq!(
        serde_json::to_vec(&view.into_owned())?,
        serde_json::to_vec(&c)?
    );
    let mut malformed = raw.clone();
    malformed[11] ^= 0x20;
    assert!(parse(malformed.into()).is_err());
    let mut wide = c.clone();
    wide.predicate_index
        .as_mut()
        .unwrap()
        .frequencies
        .get_mut("<urn:p>")
        .unwrap()[0]
        .4 = 65_536;
    let bytes = catalog::encode_raw(&wide)?;
    assert_eq!(bytes[11], 0x80 | 2);
    assert_eq!(bytes.len(), raw.len() + if compact { 24 } else { 0 });
    assert_eq!(
        serde_json::to_vec(&parse(bytes.into())?.into_owned())?,
        serde_json::to_vec(&wide)?
    );
    assert_eq!(&raw[raw.len() - 20..raw.len() - 16], &16u32.to_le_bytes());
    for (offset, value) in [(20, 15), (16, 40), (4, 0)] {
        let mut invalid = raw.clone();
        let pos = raw.len() - offset;
        invalid[pos..pos + 4].copy_from_slice(&u32::to_le_bytes(value));
        assert!(parse(invalid.into()).is_err());
    }
    let mut invalid = raw.clone();
    invalid[11] &= 127;
    assert!(parse(invalid.into()).is_err());
    let mut invalid = raw.clone();
    invalid.extend_from_slice(&raw[raw.len() - 16..]);
    invalid[raw.len() - 20..raw.len() - 16].copy_from_slice(&32u32.to_le_bytes());
    assert!(parse(invalid.into()).is_err());
    // Header, graph table, object sizes, segment directory, graph, length and object ID.
    let first_offset = 12 + 13 + 12 + (4 + 4 * c.segments.len()) + 16;
    assert_eq!(&bad[first_offset..first_offset + 8], &[0; 8]);
    bad[first_offset..first_offset + 8].copy_from_slice(&2u64.to_le_bytes());
    assert!(parse(bad.into()).is_err());
    for bytes in [z, raw] {
        let view = parse(bytes.into())?;
        assert_eq!(view.range(39, 0, 4)?.start, 156);
        assert_eq!(view.segment_graph(39), None);
        assert_eq!(view.predicate_summary(), Some((PredicateMode::Local, 1)));
        assert!(!view.is_materialized());
        assert_eq!(
            serde_json::to_vec(&view.into_owned())?,
            serde_json::to_vec(&c)?
        );
    }
    Ok(())
}
