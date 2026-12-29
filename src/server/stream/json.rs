//! SPARQL Results JSON for SELECT. Write contiguous string spans straight
//! to the response writer. Never accumulate a result set or a whole row.
use anyhow::{Result, ensure};
use oxrdf::{Term, vocab::xsd};
use s3graph::query::Binding;
use std::io::{self, Write};

fn term(out: &mut impl Write, value: &Term) -> Result<()> {
    match value {
        Term::NamedNode(iri) => {
            out.write_all(br#"{"type":"uri","value":"#)?;
            serde_json::to_writer(&mut *out, iri.as_str())?;
        }
        Term::BlankNode(node) => {
            out.write_all(br#"{"type":"bnode","value":"#)?;
            serde_json::to_writer(&mut *out, node.as_str())?;
        }
        Term::Literal(lit) => {
            out.write_all(br#"{"type":"literal","value":"#)?;
            serde_json::to_writer(&mut *out, lit.value())?;
            if let Some(lang) = lit.language() {
                out.write_all(br#","xml:lang":"#)?;
                serde_json::to_writer(&mut *out, lang)?;
            } else if lit.datatype() != xsd::STRING {
                out.write_all(br#","datatype":"#)?;
                serde_json::to_writer(&mut *out, lit.datatype().as_str())?;
            }
        }
    }
    Ok(out.write_all(b"}")?)
}

pub(super) fn select(
    mut out: impl Write,
    vars: &[String],
    rows: impl Iterator<Item = Result<Binding<Term>>>,
    mut complete: impl FnMut(bool) -> io::Result<()>,
) -> Result<()> {
    let mut keys = Vec::with_capacity(vars.len());
    for var in vars {
        let mut key = serde_json::to_vec(var)?;
        key.push(b':');
        keys.push(key);
    }
    out.write_all(br#"{"head":{"vars":"#)?;
    serde_json::to_writer(&mut out, vars)?;
    out.write_all(br#"},"results":{"bindings":["#)?;
    for (i, row) in rows.enumerate() {
        let row = row?;
        ensure!(row.len() == keys.len(), "invalid SELECT binding width");
        out.write_all(if i == 0 { b"{" } else { b",{" })?;
        let mut comma = false;
        for (key, value) in keys.iter().zip(&row) {
            if let Some(t) = value {
                if comma {
                    out.write_all(b",")?;
                }
                out.write_all(key)?;
                term(&mut out, t)?;
                comma = true;
            }
        }
        out.write_all(b"}")?;
        complete(i == 0)?;
    }
    Ok(out.write_all(b"]}}")?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxrdf::{BlankNode, Literal, NamedNode, Variable};
    use sparesults::{QueryResultsFormat, QueryResultsSerializer};

    #[test]
    fn matches_standard_serializer_across_term_kinds_and_unbound_cells() -> Result<()> {
        let vars = vec!["a".to_owned(), "ž".to_owned()];
        let values: Vec<Term> = vec![
            NamedNode::new("urn:example:abc")?.into(),
            BlankNode::new("b1")?.into(),
            Literal::new_language_tagged_literal("Pera\n\t\"\\\u{0001}🙂", "sr")?.into(),
            Literal::new_simple_literal("abc".repeat(16000)).into(),
            Literal::from(42_i64).into(),
        ];
        let mut rows: Vec<Binding<Term>> = vec![vec![None, None]];
        rows.extend(values.into_iter().map(|term| vec![None, Some(term)]));
        for count in [0, rows.len()] {
            let variables = vars
                .iter()
                .cloned()
                .map(Variable::new)
                .collect::<Result<Vec<_>, _>>()?;
            let mut expected = QueryResultsSerializer::from_format(QueryResultsFormat::Json)
                .serialize_solutions_to_writer(Vec::new(), variables.clone())?;
            for row in &rows[..count] {
                expected.serialize(
                    variables
                        .iter()
                        .zip(row)
                        .filter_map(|(k, v)| v.as_ref().map(|t| (k, t))),
                )?;
            }
            let mut actual = vec![];
            let mut sent = 0;
            select(
                &mut actual,
                &vars,
                rows[..count].iter().cloned().map(Ok),
                |first| {
                    assert_eq!(first, sent == 0);
                    sent += 1;
                    Ok(())
                },
            )?;
            assert_eq!(sent, count);
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&actual)?,
                serde_json::from_slice::<serde_json::Value>(&expected.finish()?)?
            );
        }
        Ok(())
    }

    #[test]
    fn cancelled_stream_stops_before_requesting_another_row() {
        let rows = std::iter::once(Ok(vec![None]))
            .chain(std::iter::once_with(|| panic!("read after cancellation")));
        assert!(
            select(io::sink(), &["v".into()], rows, |_| Err(
                io::ErrorKind::BrokenPipe.into()
            ))
            .is_err()
        );
    }
}
