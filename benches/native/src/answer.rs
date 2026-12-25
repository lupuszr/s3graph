use crate::*;
use sparesults::{QueryResultsFormat, QueryResultsParser, ReaderQueryResultsParserOutput};
pub type Rows = Vec<Vec<Option<String>>>;
pub fn parse(data: &[u8]) -> Result<(Vec<String>, Rows)> {
    let ReaderQueryResultsParserOutput::Solutions(it) =
        QueryResultsParser::from_format(QueryResultsFormat::Json).for_reader(data)?
    else {
        bail!("SELECT required")
    };
    let names = it
        .variables()
        .iter()
        .map(|x| x.as_str().to_string())
        .collect();
    let rows = it
        .map(|row| {
            Ok(row?
                .values()
                .iter()
                .map(|v| v.as_ref().map(ToString::to_string))
                .collect())
        })
        .collect::<Result<_>>()?;
    Ok((names, rows))
}
// Historic pins use compact ASCII JSON for LUBM, and a space after commas for DKG.
pub fn json_hash(value: &impl serde::Serialize, spaces: bool) -> Result<String> {
    let encoded = serde_json::to_string(value)?;
    if !spaces && encoded.is_ascii() {
        return Ok(sha(encoded));
    }
    use std::fmt::Write;
    let mut output = String::with_capacity(encoded.len());
    let (mut in_text, mut escape) = (false, false);
    for c in encoded.chars() {
        if c == '"' && !escape {
            in_text = !in_text;
        }
        escape = c == '\\' && !escape;
        if (c as u32) >= 127 {
            for n in c.encode_utf16(&mut [0; 2]) {
                write!(output, "\\u{n:04x}")?;
            }
        } else {
            output.push(c);
            if spaces && !in_text && c == ',' {
                output.push(' ');
            }
        }
    }
    Ok(sha(output))
}
pub fn bindings(cols: &[String], mut rows: Rows) -> Result<Value> {
    ensure!(rows.iter().all(|r| r.len() == cols.len()), "row width");
    rows.sort_unstable();
    Ok(json!({"columns":cols,"rows":rows.len(),"sha256":json_hash(&(cols,rows),false)?}))
}
pub fn integer(text: &str) -> Result<u64> {
    text.strip_prefix('"')
        .and_then(|s| s.strip_suffix("\"^^<http://www.w3.org/2001/XMLSchema#integer>"))
        .context("expected xsd:integer")?
        .parse()
        .map_err(Into::into)
}
pub fn count(data: &[u8]) -> Result<u64> {
    let (cols, rows) = parse(data)?;
    ensure!(cols == ["n"] && rows.len() == 1, "invalid count result");
    integer(rows[0][0].as_deref().context("unbound count")?)
}
pub fn triples(raw: &[u8]) -> Result<Value> {
    let (cols, rows) = parse(raw)?;
    ensure!(cols == ["s", "p", "o"]);
    let mut hashes = Vec::with_capacity(rows.len());
    for row in rows {
        let mut h = Sha256::new();
        for term in row {
            let term = term.context("unbound RDF term")?;
            h.update((term.len() as u64).to_le_bytes());
            h.update(term);
        }
        hashes.push(h.finalize());
    }
    hashes.sort_unstable();
    ensure!(
        hashes.windows(2).all(|w| w[0] != w[1]),
        "duplicate RDF triple"
    );
    let mut h = Sha256::new();
    for digest in &hashes {
        h.update(digest);
    }
    Ok(json!({"rows":hashes.len(),"digest":hex::encode(h.finalize())}))
}
pub fn scale(name: &str, cols: &[String], mut rows: Rows, pin: &Value) -> Result<Value> {
    let (names, len): (&[&str], &str) = match name {
        "full" => (&["g", "s", "p", "o"], "rows"),
        "name" => (&["g", "s", "name"], "bindings"),
        "group" => (&["g", "n", "chars"], "graphs"),
        _ => bail!("unknown projection"),
    };
    ensure!(names == cols && pin[len] == rows.len() && rows.iter().flatten().all(Option::is_some));
    rows.sort_unstable();
    let digest = if name == "group" {
        let groups = rows
            .iter()
            .map(|r| {
                Ok((
                    &r[0],
                    integer(r[1].as_deref().unwrap())?,
                    integer(r[2].as_deref().unwrap())?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        json_hash(&groups, true)?
    } else {
        json_hash(&rows, true)?
    };
    ensure!(digest == pin[name], "scale digest mismatch for {name}");
    Ok(json!({"rows":rows.len(),"sha256":digest,"columns":cols}))
}
pub fn verify(actual: &Value, expected: &Value) -> Result<()> {
    for field in ["sha256", "rows", "columns", "digest"] {
        ensure!(
            actual[field] == expected[field],
            "answer mismatch for {field}: {actual} vs {expected}"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn multiset() -> Result<()> {
        let cols = ["x".to_owned()];
        let a = vec![Some("<urn:a>".to_owned())];
        let b = vec![None];
        let two = bindings(&cols, vec![a.clone(), b.clone()])?;
        assert_eq!(two, bindings(&cols, vec![b.clone(), a.clone()])?);
        assert_ne!(two, bindings(&cols, vec![b, a.clone(), a])?);
        Ok(())
    }
    #[test]
    fn ascii_pin() -> Result<()> {
        assert_eq!(
            json_hash(&["a,b", "🦀"], true)?,
            sha(r#"["a,b", "\ud83e\udd80"]"#)
        );
        Ok(())
    }
}
