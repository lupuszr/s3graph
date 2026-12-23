//! Stream triples into graph-local IDs. Drop all tentative state if the
//! grammar needs the general update parser. No writes precede validation.
use super::{batch::Batch, update::MAX_CHANGES};
use anyhow::{Result, ensure};
use oxrdf::{BlankNode, Term};
use spargebra::{InsertTerm, SparqlParser};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
};

type Graphs<'a> = BTreeMap<String, Batch<Cow<'a, str>>>;

pub(super) fn parse(text: &str) -> Result<Option<Graphs<'_>>> {
    let mut blanks = HashMap::<BlankNode, BlankNode>::new();
    let mut count = 0;
    SparqlParser::new().fold_insert_data(text, Graphs::new(), |graphs, graph, row| {
        count += 1;
        ensure!(
            count <= MAX_CHANGES,
            "update exceeds {MAX_CHANGES} candidate changes"
        );
        let name = graph.map_or("", |node| node.as_str());
        let batch = match graphs.get_mut(name) {
            Some(batch) => batch,
            None => graphs.entry(name.to_owned()).or_default(),
        };
        batch.push(row.map(|term| match term {
            InsertTerm::Verbatim(token) => Cow::Borrowed(token),
            InsertTerm::Parsed(Term::BlankNode(b)) => {
                Cow::Owned(blanks.entry(b).or_default().to_string())
            }
            InsertTerm::Parsed(value) => Cow::Owned(value.to_string()),
        }))?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use spargebra::{GraphUpdateOperation, SparqlParser};

    #[test]
    fn borrowed_terms_match_the_full_parser() -> Result<()> {
        let text = r#"inSert DaTa {
            <urn:s> <urn:p> "hello"^^<http://www.w3.org/2001/XMLSchema#string> .
            GRAPH <urn:n> {
                <urn:ž> <urn:ime> "Zdravo. } {"@sr-latn .
                <urn:z> <urn:q> "01"^^<http://www.w3.org/2001/XMLSchema#integer>
            } .
            <urn:s> <urn:p> "hello" .
            graph <urn:n> { <urn:z> <urn:q> <urn:a> }
            GRAPH <urn:empty> {}
        }"#;
        let parsed = SparqlParser::new().parse_update(text)?;
        let [GraphUpdateOperation::InsertData { data }] = parsed.operations.as_slice() else {
            panic!("expected a single insert")
        };
        let mut expected = data.iter().map(|q| q.to_string()).collect::<Vec<_>>();
        expected.sort_unstable();
        expected.dedup();
        let mut actual = Vec::new();
        for (name, batch) in parse(text)?.unwrap() {
            let (terms, rows) = batch.finish();
            assert!(
                terms
                    .iter()
                    .all(|t| text.as_bytes().as_ptr_range().contains(&t.as_ptr()))
            );
            assert!(terms.is_sorted() && rows.is_sorted());
            for row in rows {
                let [s, p, o] = row.map(|id| terms[id as usize].as_ref());
                let g = if name.is_empty() {
                    String::new()
                } else {
                    format!(" <{name}>")
                };
                actual.push(format!("{s} {p} {o}{g}"));
            }
        }
        actual.sort_unstable();
        assert_eq!(actual, expected);
        Ok(())
    }

    #[test]
    fn mixed_tokens_match_normalized_rdf() -> Result<()> {
        for text in [
            r#"PREFIX ex: <http://example.org/>
               INSERT DATA { GRAPH ex:g {
                  ex:one a ex:thing ; ex:p "hello"@EN, "line\n" .
                  ex:two ex:n 42 . <urn:x> ex:r true .
               } };"#,
            r#"BASE <http://example.org/base/> INSERT DATA {
                <../s> <p> <./o> . <./a> <p> "b"^^<x> }"#,
            r#"INSERT DATA { # complete RDF normalization
                <urn:s> <urn:p> "x"@EN-us . <urn:q> <urn:t> "\u00E9" .
                <urn:a> <urn:p> "x" ^^ <http://www.w3.org/2001/XMLSchema#string> .
                <urn:q> <urn:t> "\\\"\t" . <urn:q> <urn:t> 1.20e3 .
                <urn:s> <urn:p> '''x''' . <urn:s> <urn:p> <urn:\u0041> .
            }"#,
        ] {
            let parsed = SparqlParser::new().parse_update(text)?;
            let [GraphUpdateOperation::InsertData { data }] = parsed.operations.as_slice() else {
                panic!("expected one insert");
            };
            let mut expected: Vec<_> = data.iter().map(|q| q.to_string()).collect();
            let mut actual = Vec::new();
            for (name, batch) in parse(text)?.expect("streamed INSERT DATA") {
                let (terms, rows) = batch.finish();
                let graph = if name.is_empty() {
                    String::new()
                } else {
                    format!(" <{name}>")
                };
                for row in rows {
                    let [s, p, o] = row.map(|id| terms[id as usize].as_ref());
                    actual.push(format!("{s} {p} {o}{graph}"));
                }
            }
            actual.sort_unstable();
            expected.sort_unstable();
            expected.dedup();
            assert_eq!(actual, expected);
        }
        Ok(())
    }

    #[test]
    fn incomplete_requests_and_compound_updates_discard_staging() -> Result<()> {
        for text in [
            r#"INSERT DATA { <urn:s> <urn:p> "x"@en- }"#,
            r#"INSERT DATA { <urn:s> <urn:p> "x }"#,
            r#"INSERT DATA { <urn:s> <urn:p> <relative> }"#,
            r#"INSERT DATA { <urn:s> <urn:p> ?v }"#,
            r#"INSERT DATA { <urn:s> <urn:p> <urn:o> } ; CLEAR ALL"#,
            r#"INSERT DATA { GRAPH <urn:g> { <urn:s> <urn:p> <urn:o> }"#,
            r#"INSERT DATA { <urn:s> <urn:p> <urn:o> . BAD }"#,
            r#"INSERT DATA { <urn:s> <urn:p> <urn:o> } garbage"#,
            r#"INSERT DATA { GRAPH <urn:g> { GRAPH <urn:h> {} } }"#,
        ] {
            assert!(parse(text)?.is_none(), "{text}");
        }
        Ok(())
    }

    #[test]
    fn sink_stops_on_error_and_peg_does_not_replay() {
        let mut calls = 0;
        let text = "INSERT DATA { <urn:s> <urn:p> <urn:o> . <urn:s> <urn:p> <urn:b> }";
        let result = SparqlParser::new().fold_insert_data(text, (), |_, _, _| {
            calls += 1;
            Err("stop")
        });
        assert_eq!(result, Err("stop"));
        assert_eq!(calls, 1);
        let mut calls = 0;
        let result =
            SparqlParser::new().fold_insert_data(&format!("{text} trailing"), (), |_, _, _| {
                calls += 1;
                Ok::<_, ()>(())
            });
        assert_eq!(result, Ok(None));
        assert_eq!(calls, 2);
    }
}
