//! Optional, graph-scoped retrieval before planning. Use one immutable vocabulary
//! per snapshot. A label or a model score is only a hint, never a new RDF fact.
use super::*;
use crate::{reader::Reader, spareval::QueryableDataset};
use oxrdf::vocab::{rdf, rdfs};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub enum Kind {
    Entity,
    Predicate,
    Class,
}

#[derive(Clone, Debug, Default)]
pub struct Names {
    /// Additional literal-valued names, beyond RDFS, SKOS and FOAF.
    pub aliases: Vec<NamedNode>,
    /// Directed resource aliases. The target inherits the source's names.
    pub redirects: Vec<NamedNode>,
}

#[derive(Default)]
struct Table {
    names: BTreeMap<NamedNode, BTreeSet<String>>,
    links: BTreeMap<NamedNode, BTreeSet<NamedNode>>,
    terms: BTreeSet<(Kind, NamedNode)>,
}
fn usable(name: &str) -> bool {
    name.len() <= 256 && !name.trim().is_empty() && name.chars().any(char::is_alphabetic)
}
impl Table {
    fn record(&mut self, s: &Term, p: &NamedNode, o: &Term, v: &Names, data: bool) {
        if data {
            self.terms.insert((Kind::Predicate, p.clone()));
            for t in [s, o] {
                if let Term::NamedNode(n) = t {
                    self.terms.insert((Kind::Entity, n.clone()));
                }
            }
        }
        let Term::NamedNode(subject) = s else { return };
        if let Term::Literal(l) = o {
            if (matches!(
                p.as_str(),
                "http://www.w3.org/2004/02/skos/core#altLabel"
                    | "http://www.w3.org/2004/02/skos/core#prefLabel"
                    | "http://xmlns.com/foaf/0.1/name"
            ) || *p == rdfs::LABEL
                || v.aliases.contains(p))
                && usable(l.value())
            {
                self.names
                    .entry(subject.clone())
                    .or_default()
                    .insert(l.value().trim().into());
            }
            return;
        }
        let Term::NamedNode(object) = o else { return };
        if *p == rdf::TYPE {
            if data {
                self.terms.insert((Kind::Class, object.clone()));
            }
            match object.as_str() {
                "http://www.w3.org/2002/07/owl#Class"
                | "http://www.w3.org/2000/01/rdf-schema#Class" => {
                    self.terms.insert((Kind::Class, subject.clone()));
                }
                "http://www.w3.org/2002/07/owl#ObjectProperty"
                | "http://www.w3.org/2002/07/owl#DatatypeProperty"
                | "http://www.w3.org/1999/02/22-rdf-syntax-ns#Property" => {
                    self.terms.insert((Kind::Predicate, subject.clone()));
                }
                _ => {}
            }
        } else if matches!(p.as_ref(), rdfs::RANGE | rdfs::DOMAIN) {
            self.terms.insert((Kind::Predicate, subject.clone()));
            self.terms.insert((Kind::Class, object.clone()));
        } else if *p == rdfs::SUB_CLASS_OF {
            self.terms.insert((Kind::Class, subject.clone()));
            self.terms.insert((Kind::Class, object.clone()));
        } else if data && v.redirects.contains(p) {
            self.links
                .entry(object.clone())
                .or_default()
                .insert(subject.clone());
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Label(Kind, String, String, bool);
/// A compact cache of named terms. The vector row is implicit in the label order.
#[derive(Serialize, Deserialize)]
pub struct Lexicon {
    graph: String,
    labels: Vec<Label>,
}
impl Lexicon {
    pub fn scan(reader: &Reader, graph: &str, schema: &[Statement], names: &Names) -> Result<Self> {
        let g: Term = NamedNode::new(graph)?.into();
        let mut t = Table::default();
        for s in schema {
            t.record(&s.subject, &s.predicate, &s.object, names, false);
        }
        for item in reader.internal_quads_for_pattern(None, None, None, Some(Some(&g))) {
            reader.check_cancelled()?;
            let row = item?;
            let Term::NamedNode(p) = row.predicate else {
                bail!("non-IRI predicate")
            };
            t.record(&row.subject, &p, &row.object, names, true);
        }
        let mut labels = vec![];
        for (kind, n) in t.terms {
            let mut unique = BTreeMap::new();
            let mut add = |iri: &NamedNode, via_redirect| {
                let word = iri_words(iri);
                for value in std::iter::once(&word).chain(t.names.get(iri).into_iter().flatten()) {
                    if usable(value) {
                        unique.insert(value.clone(), via_redirect);
                    }
                }
            };
            add(&n, false);
            if kind == Kind::Entity {
                for iri in t.links.get(&n).into_iter().flatten() {
                    add(iri, true);
                }
            }
            for (s, redirect) in unique {
                labels.push(Label(kind, n.as_str().to_owned(), s, redirect));
            }
        }
        Ok(Self {
            graph: graph.into(),
            labels,
        })
    }
    pub fn inputs(&self) -> impl ExactSizeIterator<Item = &str> {
        self.labels.iter().map(|l| l.2.as_str())
    }
    /// Quantize each positive-norm passage once. Equal strings share one row.
    pub fn encode(&self, model: &dyn Embedder) -> Result<Bytes> {
        provider::validate_model(model.model(), model.dimensions())?;
        let texts = self
            .inputs()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let mut rows = Vec::new();
        for chunk in texts.chunks(64) {
            let batch = model.embed(chunk)?;
            ensure!(batch.len() == chunk.len(), "missing label vectors");
            for v in batch {
                provider::norm(model.dimensions(), &v)?;
                rows.extend_from_slice(&VectorEncoding::Int8.pack(&v));
            }
        }
        Ok(rows.into())
    }

    /// Associate a verified sidecar with its frozen encoder. The caller supplies
    /// the integrity check and snapshot pin. Loading borrows slices of one buffer.
    pub fn attach(self, model: &str, dim: usize, rows: Bytes) -> Result<AnchorIndex> {
        provider::validate_model(model, dim)?;
        NamedNodeRef::new(&self.graph)?;
        let names: BTreeSet<_> = self.inputs().collect();
        ensure!(
            names.len().checked_mul(dim) == Some(rows.len()),
            "wrong label row count"
        );
        let mut lookup = HashMap::new();
        for (i, name) in names.into_iter().enumerate() {
            let row = &rows[i * dim..(i + 1) * dim];
            VectorEncoding::Int8.validate(row)?;
            let norm = row
                .iter()
                .map(|b| (*b as i8 as f32).powi(2))
                .sum::<f32>()
                .sqrt();
            lookup.insert(name, (i, norm));
        }
        let mut entries = Vec::new();
        let mut posts = HashMap::<String, Vec<usize>>::new();
        let mut concepts = Vec::new();
        // Imported schema triples may share the data graph. Do not let e.g.
        // a property label consume one of the entity slots.
        let schema_roles: HashSet<_> = self
            .labels
            .iter()
            .filter(|l| l.0 != Kind::Entity)
            .map(|l| l.1.as_str())
            .collect();
        for Label(kind, iri, label, redirect) in &self.labels {
            if *kind == Kind::Entity && schema_roles.contains(iri.as_str()) {
                continue;
            }
            ensure!(usable(label), "invalid anchor label");
            let words = words(label);
            if *kind == Kind::Entity {
                for word in &words {
                    posts.entry(word.clone()).or_default().push(entries.len());
                }
            } else {
                concepts.push(entries.len());
            }
            let (row, norm) = lookup[label.as_str()];
            entries.push(Entry {
                kind: *kind,
                node: NamedNode::new(iri.clone())?,
                words,
                redirect: *redirect,
                row,
                norm,
            });
        }
        Ok(AnchorIndex {
            graph: self.graph,
            model: model.into(),
            dim,
            rows,
            entries,
            posts,
            concepts,
        })
    }
}
fn words(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}
struct Entry {
    kind: Kind,
    node: NamedNode,
    words: Vec<String>,
    redirect: bool,
    row: usize,
    norm: f32,
}
pub struct AnchorIndex {
    graph: String,
    model: String,
    dim: usize,
    rows: Bytes,
    entries: Vec<Entry>,
    posts: HashMap<String, Vec<usize>>,
    concepts: Vec<usize>,
}
impl AnchorIndex {
    pub fn counts(&self) -> [usize; 3] {
        let mut result = [0; 3];
        for e in &self.entries {
            result[e.kind as usize] += 1;
        }
        result
    }
    pub fn vector_bytes(&self) -> usize {
        self.rows.len()
    }
}

mod select;
pub(crate) use select::Bridge;
pub use select::{AnchorBatch, AnchorInput, AnchorOptions, AnchorStats, Hint};
