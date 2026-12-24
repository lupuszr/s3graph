//! Output shared by the general evaluator and the adaptive join executor.
use anyhow::{Result, ensure};
use genawaiter::rc::{Co, Gen};
use serde::Serialize;
use std::{collections::HashSet, io::Write};

/// RDF terms in projection order. Unbound variables are None.
pub type Binding<T = String> = Vec<Option<T>>;

#[derive(Debug, Serialize, PartialEq, Eq)]
pub enum Answer {
    Ask(bool),
    Select {
        vars: Vec<String>,
        rows: Vec<Binding>,
    },
    Graph(Vec<String>),
}

/// Pull one result at a time. Iteration can fail after successful rows.
/// Consume through EOF to check for errors, or drop to cancel.
#[must_use]
pub enum QueryStream<'a, T = String> {
    Ask(bool),
    Select {
        vars: Vec<String>,
        rows: Box<dyn Iterator<Item = Result<Binding<T>>> + 'a>,
    },
    /// Unique N-Triples lines in encounter order.
    Graph(Box<dyn Iterator<Item = Result<String>> + 'a>),
}

impl<'a, T: 'a> QueryStream<'a, T> {
    pub(crate) fn select(
        vars: Vec<String>,
        rows: impl Iterator<Item = Result<Binding<T>>> + 'a,
        max: usize,
    ) -> Self {
        // Some generators panic if resumed after their final None.
        let rows = rows.fuse();
        let rows: Box<dyn Iterator<Item = _>> = if max == usize::MAX {
            Box::new(rows)
        } else {
            // Probe one extra result so exactly max rows succeeds. Do not
            // silently truncate larger answers or mask a deferred scan error.
            Box::new(rows.take(max + 1).enumerate().map(move |(i, row)| {
                let row = row?;
                ensure!(
                    i < max,
                    "SELECT answer budget exceeded (max_select_rows = {max})"
                );
                Ok(row)
            }))
        };
        Self::Select { vars, rows }
    }

    pub(super) fn graph(
        rows: impl Iterator<Item = Result<String>> + 'a,
        memory: &'a crate::memory::Memory,
    ) -> Self {
        let stream = Gen::new(move |out| async move {
            if let Err(e) = distinct(rows, &out, memory).await {
                out.yield_(Err(e)).await;
            }
        });
        Self::Graph(Box::new(stream.into_iter().fuse()))
    }
}
impl QueryStream<'_> {
    /// Materialize the answer, retaining the historical sorted graph order.
    pub fn collect(self) -> Result<Answer> {
        Ok(match self {
            Self::Ask(v) => Answer::Ask(v),
            Self::Select { vars, rows } => Answer::Select {
                vars,
                rows: rows.collect::<Result<_>>()?,
            },
            Self::Graph(triples) => {
                let mut lines = triples.collect::<Result<Vec<_>>>()?;
                lines.sort_unstable();
                Answer::Graph(lines)
            }
        })
    }

    /// Write the same JSON shape as Answer. Use a buffered writer for files.
    /// On any error discard the incomplete document.
    pub fn write_json(self, mut out: impl Write) -> Result<()> {
        match self {
            Self::Ask(v) => serde_json::to_writer(out, &Answer::Ask(v))?,
            Self::Select { vars, rows } => {
                out.write_all(br#"{"Select":{"vars":"#)?;
                serde_json::to_writer(&mut out, &vars)?;
                out.write_all(br#","rows":"#)?;
                write_array(&mut out, rows)?;
                out.write_all(b"}}")?;
            }
            Self::Graph(triples) => {
                out.write_all(br#"{"Graph":"#)?;
                write_array(&mut out, triples)?;
                out.write_all(b"}")?;
            }
        }
        Ok(())
    }
}

fn write_array<T: Serialize>(
    out: &mut impl Write,
    items: impl Iterator<Item = Result<T>>,
) -> Result<()> {
    out.write_all(b"[")?;
    for (i, item) in items.enumerate() {
        let item = item?;
        if i != 0 {
            out.write_all(b",")?;
        }
        serde_json::to_writer(&mut *out, &item)?;
    }
    out.write_all(b"]")?;
    Ok(())
}

// CONSTRUCT/DESCRIBE are sets. Deduplicate online so the first triple can
// leave immediately, even if a later one is a duplicate across a spill.
const SET_BYTES: usize = 4 << 20;
const SEEN: redb::TableDefinition<&str, ()> = redb::TableDefinition::new("seen");

async fn distinct(
    mut rows: impl Iterator<Item = Result<String>>,
    out: &Co<Result<String>>,
    memory: &crate::memory::Memory,
) -> Result<()> {
    let mut charge = memory.working();
    let mut seen = HashSet::new();
    let mut bytes = 0;
    let first = loop {
        let Some(line) = rows.next() else {
            return Ok(());
        };
        let line = line?;
        if seen.contains(&line) {
            continue;
        }
        bytes += line.len() + 2 * size_of::<String>();
        if bytes > SET_BYTES || !charge.resize(bytes) {
            break line;
        }
        seen.insert(line.clone());
        out.yield_(Ok(line)).await;
    };

    // Use full keys for collision-free membership. The anonymous scratch
    // file goes away on EOF, cancellation, write failure or query error.
    memory.spill();
    let batch_bytes = if memory.options.workspace_bytes > 0 {
        512 << 10
    } else {
        SET_BYTES
    };
    let db = redb::Database::builder()
        .set_cache_size(batch_bytes)
        .create_file(tempfile::tempfile()?)?;
    let mut rows = std::iter::once(Ok(first)).chain(rows);
    loop {
        let mut txn = db.begin_write()?;
        txn.set_durability(redb::Durability::None)?;
        let mut table = txn.open_table(SEEN)?;
        for key in std::mem::take(&mut seen) {
            table.insert(key.as_str(), ())?;
            memory.spilled_row();
        }
        bytes = 0;
        charge.resize(0);
        while bytes < batch_bytes {
            let Some(line) = rows.next() else {
                return Ok(());
            };
            let line = line?;
            bytes += line.len() + 2 * size_of::<String>();
            if table.insert(line.as_str(), ())?.is_none() {
                memory.spilled_row();
                out.yield_(Ok(line)).await;
            }
        }
        drop(table);
        txn.commit()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn graph_is_online_and_remembers_keys_across_spills() -> Result<()> {
        let pulls = Cell::new(0);
        let text = "x".repeat(4096);
        let lines = (0..5000).chain([0, 2200, 4999]).map(|i| {
            pulls.set(pulls.get() + 1);
            Ok(format!("<urn:{i}> <urn:p> \"{text}\" ."))
        });
        let memory = crate::memory::Memory::new(Default::default());
        let QueryStream::Graph(mut triples) = QueryStream::<String>::graph(lines, &memory) else {
            panic!()
        };
        assert!(triples.next().unwrap()?.starts_with("<urn:0>"));
        assert_eq!(pulls.get(), 1);
        for i in 1..5000 {
            assert!(triples.next().unwrap()?.starts_with(&format!("<urn:{i}> ")));
        }
        assert!(triples.next().is_none());
        assert_eq!(pulls.get(), 5003);
        Ok(())
    }
}
