use anyhow::Result;
use s3graph::query::QueryStream;
use s3graph::{planner::Planner, tx::Database};

#[test]
fn feature_gate_does_not_silently_change_the_requested_mode() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = Database::local(dir.path())?;
    let mut r = db.snapshot(None)?;
    let expected = if cfg!(feature = "lateral") {
        Planner::Hypergraph
    } else {
        Planner::Stock
    };
    assert_eq!(Planner::default(), expected);
    assert_eq!(
        r.reader.set_planner(Planner::Hypergraph).is_ok(),
        cfg!(feature = "lateral")
    );
    r.reader.set_planner(Planner::Stock)?;
    Ok(())
}

#[cfg(feature = "lateral")]
mod enabled {
    use super::*;
    use rand::{Rng, SeedableRng, rngs::StdRng};
    use s3graph::{query::Answer, reader::Reader};

    fn rows(r: &Reader, query: &str) -> Result<Vec<Vec<Option<String>>>> {
        let Answer::Select { mut rows, .. } = r.query(query)? else {
            panic!()
        };
        rows.sort();
        Ok(rows)
    }

    #[test]
    fn skewed_values_and_runtime_choices_preserve_the_bag() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let mut data = String::from("INSERT DATA { GRAPH <urn:g> {");
        for i in 0..3600 {
            let popular = if i < 600 {
                "hot".to_owned()
            } else {
                format!("v{i}")
            };
            let rare = if i < 4 { "rare" } else { "common" };
            data.push_str(&format!("<urn:s{i}> <urn:p> <urn:{popular}> ; <urn:r> <urn:{rare}> ; <urn:q> <urn:result> . "));
        }
        db.update("base", &(data + "}}"))?;
        let mut reader = db.snapshot(None)?.reader;
        for (p, o, count) in [("p", "hot", 600), ("r", "rare", 4), ("r", "common", 3596)] {
            let query = format!(
                "SELECT ?value WHERE {{ GRAPH <urn:g> {{ ?s <urn:{p}> <urn:{o}> . ?s <urn:q> ?value }} }}"
            );
            reader.set_planner(Planner::Stock)?;
            reader.replay();
            let expected = rows(&reader, &query)?;
            assert_eq!(expected.len(), count);
            for mode in [
                Planner::HypergraphBase,
                Planner::HypergraphStats,
                Planner::HypergraphSwitch,
                Planner::Hypergraph,
            ] {
                reader.set_planner(mode)?;
                reader.replay();
                assert_eq!(rows(&reader, &query)?, expected);
                let m = reader.metrics().planning;
                assert_eq!(m.planner_used, mode.name());
                let stats = matches!(mode, Planner::HypergraphStats | Planner::Hypergraph);
                let feedback = matches!(mode, Planner::HypergraphSwitch | Planner::Hypergraph);
                assert_eq!(m.value_hits, u32::from(stats && count >= 8));
                assert_eq!(m.join_checks, u32::from(feedback));
                if stats && count >= 8 {
                    assert_eq!(m.est_rows, count as u64);
                }
                if mode == Planner::HypergraphSwitch {
                    assert_eq!(m.probe_to_hash, u32::from(count == 600), "{m:?}");
                    assert_eq!(m.hash_to_probe, u32::from(count == 4), "{m:?}");
                }
            }
        }
        db.update("next", "DELETE DATA { GRAPH <urn:g> { <urn:s0> <urn:p> <urn:hot> } }; INSERT DATA { GRAPH <urn:g> { <urn:new> <urn:p> <urn:hot> ; <urn:q> <urn:other> } }")?;
        let query =
            "SELECT ?value WHERE { GRAPH <urn:g> { ?s <urn:p> <urn:hot> . ?s <urn:q> ?value } }";
        let mut next = db.snapshot(None)?.reader;
        next.set_planner(Planner::Stock)?;
        let expected = rows(&next, query)?;
        next.set_planner(Planner::Hypergraph)?;
        next.replay();
        assert_eq!(rows(&next, query)?, expected);
        let m = next.metrics().planning;
        assert!(m.translated_ids && m.value_hits == 1, "{m:?}");
        Ok(())
    }

    #[test]
    fn compare_every_order_with_an_independent_cycle_enumerator() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        let mut rng = StdRng::seed_from_u64(7301);
        let mut edges = [[[false; 6]; 6]; 3];
        let mut data = String::from("INSERT DATA {");
        for (p, rel) in edges.iter_mut().enumerate() {
            for (s, objects) in rel.iter_mut().enumerate() {
                for (o, hit) in objects.iter_mut().enumerate() {
                    *hit = rng.random_bool(0.5);
                    if *hit {
                        data.push_str(&format!("<urn:{s}> <urn:p{p}> <urn:{o}> . "));
                    }
                }
            }
        }
        // The legacy adaptive control requires a multi-page section.
        for i in 0..s3graph::format::ROWS {
            data.push_str(&format!("<urn:padding{i}> <urn:unrelated> <urn:a> . "));
        }
        db.update("seed", &(data + "}"))?;
        let mut rd = db.snapshot(None)?.reader;
        let mut want = vec![];
        for x in 0..6 {
            for y in 0..6 {
                for z in 0..6 {
                    if edges[0][x][y] && edges[1][y][z] && edges[2][x][z] {
                        want.push(vec![Some(format!("<urn:{x}>")), None]);
                    }
                }
            }
        }
        assert!(want.len() > 6);
        let parts = ["?x <urn:p0> ?y .", "?y <urn:p1> ?z .", "?x <urn:p2> ?z ."];
        for [a, b, c] in [
            [0, 1, 2],
            [0, 2, 1],
            [1, 0, 2],
            [1, 2, 0],
            [2, 0, 1],
            [2, 1, 0],
        ] {
            let query = format!(
                "SELECT ?x ?unbound WHERE {{ {} {} {} }}",
                parts[a], parts[b], parts[c]
            );
            for mode in [
                Planner::Stock,
                Planner::Adaptive,
                Planner::Fixed,
                Planner::Greedy,
                Planner::LeftDp,
                Planner::Hypergraph,
                Planner::AdaptiveReordered,
            ] {
                rd.set_planner(mode)?;
                rd.replay();
                assert_eq!(rows(&rd, &query)?, want, "{query} {mode:?}");
                let m = rd.metrics().planning;
                assert_eq!(m.planner_used, mode.name(), "{query} {m:?}");
                assert!(m.fallback_reason.is_none());
                assert!(!m.plan_id.contains("urn:"));
            }
        }
        Ok(())
    }

    #[test]
    fn graph_scope_overlap_masks_and_streams() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        db.update(
            "first",
            r#"INSERT DATA {
        GRAPH <urn:g> { <urn:s> <urn:p> <urn:o> . <urn:s> <urn:q> "en"@en . }
        GRAPH <urn:h> { <urn:s> <urn:p> <urn:o> . <urn:s> <urn:q> 3 . }
        <urn:s> <urn:p> <urn:o> . <urn:s> <urn:q> 4 .
    }"#,
        )?;
        db.update(
            "second",
            r#"INSERT DATA {GRAPH <urn:g> {
        <urn:s> <urn:p> <urn:o> . <urn:s> <urn:q> "01"^^<http://www.w3.org/2001/XMLSchema#integer> .
        <urn:before> <urn:p> <urn:else> .
    }}"#,
        )?;
        let q = "SELECT ?s ?v WHERE { GRAPH <urn:g> { ?s <urn:p> ?o . ?s <urn:q> ?v . ?s <urn:p> ?o } }";
        let pinned = db.prepare_query(None, q, false)?;
        db.update(
            "mask",
            r#"DELETE DATA { GRAPH <urn:g> { <urn:s> <urn:q> "en"@en } }"#,
        )?;
        for (mut prep, count) in [(pinned, 2), (db.prepare_query(None, q, false)?, 1)] {
            // Exercise the default prepared RDF stream used by the HTTP server.
            let mut baseline = db.snapshot(Some(prep.version))?;
            baseline.reader.set_planner(Planner::Stock)?;
            let want = rows(&baseline.reader, q)?;
            assert_eq!(want.len(), count);
            let QueryStream::Select {
                vars,
                rows: mut stream,
            } = prep.execute_rdf_stream()?
            else {
                panic!()
            };
            assert_eq!(vars, ["s", "v"]);
            let mut got = vec![];
            for r in stream.by_ref() {
                got.push(
                    r?.into_iter()
                        .map(|v| v.map(|t| t.to_string()))
                        .collect::<Vec<_>>(),
                );
            }
            assert!(stream.next().is_none());
            got.sort();
            assert_eq!(got, want);
            let m = prep.metrics().planning;
            assert_eq!(m.planner_requested, "hypergraph");
            assert_eq!(m.planner_used, "hypergraph", "{m:?}");
            assert!(!m.local_ids && m.translated_ids);
            drop(stream);
            prep.replay();
            assert_eq!(prep.metrics().planning.candidates, 0);
            let Answer::Select {
                rows: mut plain, ..
            } = prep.execute()?
            else {
                panic!()
            };
            plain.sort();
            assert_eq!(plain, want);
            assert_eq!(prep.metrics().planning.plan_id, m.plan_id);
        }
        let mut missing = db.prepare_query(None, &q.replace("urn:g", "urn:absent"), false)?;
        missing.set_planner(Planner::Hypergraph)?;
        let Answer::Select { rows, .. } = missing.execute()? else {
            panic!()
        };
        assert!(rows.is_empty());
        assert_eq!(
            missing.metrics().planning.fallback_reason,
            Some("missing-graph")
        );
        Ok(())
    }

    #[test]
    fn one_dictionary_preserves_rdf_identity_and_snapshot_masks() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        db.update(
            "seed",
            r#"INSERT DATA {
            <urn:other> <urn:label> "outside" .
            GRAPH <urn:g> {
                <urn:g> <urn:p> <urn:q> ; <urn:q> "title"@en, "title"@fr .
                _:b <urn:p> _:a ; <urn:q> "01"^^<http://www.w3.org/2001/XMLSchema#integer>, 1 .
                _:a <urn:p> <urn:g> ; <urn:q> "title" .
                <urn:q> <urn:p> <urn:q> ; <urn:q> "title"@en .
            }
        }"#,
        )?;
        let before = db.snapshot(None)?;
        db.update(
            "remove",
            r#"DELETE DATA { GRAPH <urn:g> { <urn:g> <urn:q> "title"@fr } }"#,
        )?;
        for (mut snapshot, count) in [(before, 6), (db.snapshot(None)?, 5)] {
            let r = &mut snapshot.reader;
            for (body, n) in [
                ("?s <urn:p> ?o . ?s <urn:q> ?v", count),
                ("?s <urn:p> ?o . ?o <urn:q> ?v", 3 + (count - 4)),
                (r#"?s <urn:p> <urn:q> . ?s <urn:q> "title"@en"#, 2),
                (
                    r#"?s <urn:p> ?o . ?s <urn:q> "01"^^<http://www.w3.org/2001/XMLSchema#integer>"#,
                    1,
                ),
                ("?s <urn:p> <urn:missing> . ?s <urn:q> ?v", 0),
            ] {
                let q = format!("SELECT ?s ?o ?v ?unknown WHERE {{ GRAPH <urn:g> {{ {body} }} }}");
                r.set_planner(Planner::Stock)?;
                let want = rows(r, &q)?;
                assert_eq!(want.len(), n, "{body}");
                r.replay();
                r.set_planner(Planner::Hypergraph)?;
                assert_eq!(rows(r, &q)?, want, "{body}");
                assert!(r.metrics().planning.local_ids, "{body}");
            }
        }
        Ok(())
    }

    #[test]
    fn dictionary_numbers_do_not_cross_section_boundaries() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = Database::local(tmp.path())?;
        db.update(
            "a",
            "INSERT DATA { <urn:a> <urn:p> <urn:z> . <urn:b> <urn:p> <urn:t> }",
        )?;
        db.update(
            "b",
            "INSERT DATA { <urn:b> <urn:q> <urn:t> . <urn:c> <urn:q> <urn:z> }",
        )?;
        let mut r = db.snapshot(None)?.reader;
        r.set_planner(Planner::Hypergraph)?;
        let q = "SELECT ?s WHERE { ?s <urn:p> ?o . ?s <urn:q> ?o }";
        assert_eq!(rows(&r, q)?, vec![vec![Some("<urn:b>".to_owned())]]);
        let m = r.metrics().planning;
        assert_eq!(m.planner_used, "hypergraph");
        assert!(!m.local_ids && m.translated_ids);
        Ok(())
    }

    #[test]
    fn translated_bgp_keeps_long_literals_blank_scopes_and_bag_counts() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = Database::local(tmp.path())?;
        let big = "long value ".repeat(1024);
        db.update("one", &format!(r#"INSERT DATA {{
            GRAPH <urn:g> {{
                <urn:x> <urn:p> "a"@fr, "a"@en, "{big}", "01"^^<http://www.w3.org/2001/XMLSchema#integer> .
                _:b <urn:p> "in both" .
            }}
            GRAPH <urn:outside> {{ <urn:x> <urn:q> "a"@fr }}
        }}"#))?;
        db.update(
            "two",
            &format!(
                r#"INSERT DATA {{
            GRAPH <urn:g> {{
                <urn:x> <urn:q> "a"@en, "a"@de, "{big}", 1 .
                _:b <urn:q> "in both" .
            }}
        }}"#
            ),
        )?;
        db.update(
            "overlap",
            r#"INSERT DATA {
            GRAPH <urn:g> { <urn:x> <urn:p> "a"@en, "extra" . <urn:y> <urn:p> 1 }
        }"#,
        )?;
        let before = db.snapshot(None)?;
        db.update(
            "delete",
            r#"DELETE DATA { GRAPH <urn:g> { <urn:x> <urn:p> "a"@en } }"#,
        )?;
        let after = db.snapshot(None)?;
        db.update(
            "reinsert",
            r#"INSERT DATA { GRAPH <urn:g> { <urn:x> <urn:p> "a"@en } }"#,
        )?;
        for (mut snap, n) in [(before, 2), (after, 1), (db.snapshot(None)?, 2)] {
            let r = &mut snap.reader;
            for projection in ["?s ?v", "?s ?unbound"] {
                let q = format!(
                    "SELECT {projection} WHERE {{ GRAPH <urn:g> {{ ?s <urn:p> ?v . ?s <urn:q> ?v }} }}"
                );
                r.set_planner(Planner::Stock)?;
                let expected = rows(r, &q)?;
                assert_eq!(expected.len(), n);
                r.replay();
                r.set_planner(Planner::Hypergraph)?;
                assert_eq!(rows(r, &q)?, expected);
                let m = r.metrics();
                assert!(m.planning.translated_ids && !m.planning.local_ids);
                assert!(m.planning.translation_checks > 0);
                assert!(m.dedup_checks > 0);
            }
        }
        Ok(())
    }

    #[test]
    fn unsupported_algebra_is_delegated_and_limits_are_preserved() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let db = Database::local(dir.path())?;
        db.update("initial","INSERT DATA { <urn:s> <urn:p> <urn:a>, <urn:b> ; <urn:q> 3 . GRAPH <urn:g> { <urn:s> <urn:p> <urn:a> ; <urn:q> 4 } }")?;
        let mut rd = db.snapshot(None)?.reader;
        let mut control = db.snapshot(None)?;
        control.reader.set_planner(Planner::Stock)?;
        for q in [
            "SELECT * WHERE { ?s <urn:p> ?o }",
            "SELECT * WHERE { ?s <urn:p> ?o . ?s ?p 3 }",
            "SELECT * WHERE { ?s <urn:p> ?s . ?s <urn:q> ?v }",
            "SELECT * WHERE { ?s <urn:p> ?o . ?x <urn:q> ?v }",
            "SELECT * WHERE { ?s <urn:p> ?o . <urn:s> <urn:q> 3 }",
            "SELECT * WHERE { ?s <urn:p> ?o . OPTIONAL { ?s <urn:q> ?v } }",
            "SELECT * WHERE { GRAPH ?g { ?s <urn:p> ?o . ?s <urn:q> ?v } }",
            "SELECT * FROM <urn:g> WHERE { ?s <urn:p> ?o . ?s <urn:q> ?v }",
            "SELECT * WHERE { ?s <urn:p> ?o . ?s <urn:q> ?v FILTER(?v=3) }",
        ] {
            rd.replay();
            assert_eq!(rows(&rd, q)?, rows(&control.reader, q)?);
            let m = rd.metrics().planning;
            assert_eq!(m.planner_requested, "hypergraph");
            assert!(m.fallback_reason.is_some(), "{q}");
            assert_ne!(m.planner_used, "hypergraph");
        }
        let q = "SELECT * WHERE { ?s <urn:p> ?o . ?s <urn:q> ?v }";
        rd.policy.union = true;
        assert_eq!(rows(&rd, q)?.len(), 4);
        assert_eq!(rd.metrics().planning.fallback_reason, Some("scope"));
        rd.policy.union = false;
        rd.policy.max_select_rows = 1;
        assert!(rd.query(q).is_err());
        assert_eq!(rd.metrics().planning.planner_used, "hypergraph");
        let mut snapshot = db.prepare_query(None, q, false)?;
        snapshot.set_planner(Planner::Hypergraph)?;
        let token = s3graph::spareval::CancellationToken::new();
        snapshot.set_cancellation_token(token.clone());
        token.cancel();
        assert!(snapshot.execute().is_err());
        Ok(())
    }

    #[test]
    fn masks_at_width_limits_and_greedy_overflow() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let db = Database::local(tmp.path())?;
        db.update("data", "INSERT DATA { <urn:a> <urn:p> <urn:a> }")?;
        let mut rd = db.snapshot(None)?.reader;
        rd.set_planner(Planner::Hypergraph)?;
        for (n, mode) in [(10, "greedy-cap"), (11, "greedy"), (32, "greedy"), (33, "")] {
            let patterns = (0..n)
                .map(|i| format!("?s <urn:p> ?o{i} . "))
                .collect::<String>();
            let q = format!("SELECT ?s WHERE {{ {patterns} }}");
            assert_eq!(rows(&rd, &q)?.len(), 1);
            let m = rd.metrics().planning;
            assert_eq!(m.search_mode, mode);
            assert!(m.candidates <= 20_000);
            if n == 33 {
                assert_eq!(m.fallback_reason, Some("width"))
            }
        }
        let disjoint = (0..32)
            .map(|i| format!("?s{i} <urn:p> ?o{i} . "))
            .collect::<String>();
        assert_eq!(
            rows(&rd, &format!("SELECT ?s0 WHERE {{ {disjoint} }}"))?.len(),
            1
        );
        assert_eq!(rd.metrics().planning.fallback_reason, Some("disconnected"));
        Ok(())
    }
}

#[test]
fn reading_an_empty_join_past_eof_is_safe() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = Database::local(tmp.path())?;
    db.update(
        "one",
        "INSERT DATA { <urn:a> <urn:p> <urn:b> . <urn:c> <urn:q> <urn:d> }",
    )?;
    let mut reader = db.snapshot(None)?.reader;
    for mode in [Planner::Legacy, Planner::Stock, Planner::Hypergraph] {
        if mode == Planner::Hypergraph && !cfg!(feature = "lateral") {
            continue;
        }
        reader.set_planner(mode)?;
        let QueryStream::Select { mut rows, .. } =
            reader.query_stream("SELECT ?s WHERE { ?s <urn:p> ?o . ?s <urn:q> ?o }")?
        else {
            panic!()
        };
        assert!(rows.next().is_none());
        assert!(rows.next().is_none());
        drop(rows);
        let QueryStream::Graph(mut triples) = reader
            .query_stream("CONSTRUCT { ?s <urn:x> ?o } WHERE { ?s <urn:p> ?o . ?s <urn:q> ?o }")?
        else {
            panic!()
        };
        assert!(triples.next().is_none());
        assert!(triples.next().is_none());
    }
    Ok(())
}

#[test]
#[cfg(feature = "lateral")]
fn large_missing_statistics_and_mid_stream_cancellation() -> Result<()> {
    use s3graph::{predicates::PredicateMode, prepare, reader::Reader, store::Local, writer};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let src = root.join("data.nt");
    let input = root.join("in");
    let out = root.join("out");
    let mut nt = String::new();
    for i in 0..4000 {
        for p in ["p", "q"] {
            nt.push_str(&format!("<urn:{i}> <urn:{p}> <urn:value> .\n"));
        }
    }
    std::fs::write(&src, &nt)?;
    prepare::prepare(&src, &input, "section")?;
    writer::from_prepared_with_index(
        [(input.as_path(), "")].into_iter(),
        &out,
        Default::default(),
        PredicateMode::Off,
    )?;
    let pin = serde_json::from_slice(&std::fs::read(out.join("pin.json"))?)?;
    let mut reader = Reader::open(Box::new(Local(out)), &pin, Default::default())?;
    reader.set_planner(Planner::Hypergraph)?;
    let q = "SELECT ?s WHERE { ?s <urn:p> ?v . ?s <urn:q> ?v }";
    reader.replay();
    assert!(
        reader
            .explain_bgp(&spargebra::SparqlParser::new().parse_query(q)?)?
            .is_some()
    );
    let metrics = reader.metrics();
    assert_eq!(metrics.planning.fallback_reason, None);
    assert_eq!(metrics.planning.unprofiled_leaves, 2);
    assert_eq!(metrics.reads, 0);
    let s3graph::query::Answer::Select { rows, .. } = reader.query(q)? else {
        panic!()
    };
    assert_eq!(rows.len(), 4000);
    let db = Database::local(root.join("tx"))?;
    db.update("rows", &format!("INSERT DATA {{ {nt} }}"))?;
    let mut prep = db.prepare_query(None, q, false)?;
    prep.set_planner(Planner::Hypergraph)?;
    let token = s3graph::spareval::CancellationToken::new();
    prep.set_cancellation_token(token.clone());
    let QueryStream::Select { mut rows, .. } = prep.execute_stream()? else {
        panic!()
    };
    assert!(rows.next().transpose()?.is_some());
    token.cancel();
    assert!(rows.any(|r| r.is_err()));
    assert_eq!(prep.metrics().planning.planner_used, "hypergraph");
    Ok(())
}
