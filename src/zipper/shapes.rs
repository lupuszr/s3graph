//! SHACL Core subset over terminal SELECT bindings. A focus is checked
//! against its pinned graph, never against a truncated neighborhood.
use super::*;
use oxrdf::vocab::xsd;
use oxrdfio::{RdfFormat, RdfParser};
use std::io::Read;

const SH: &str = "http://www.w3.org/ns/shacl#";
const OWL: &str = "http://www.w3.org/2002/07/owl#";
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapePolicy {
    /// Use positive and negative evidence for ranking. Missing types are neutral.
    Advisory,
    /// Apply evidence only when a predicate is independently grounded in the question.
    Grounded,
    /// Every returned binding must be targeted and pass all its constraints.
    Strict,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Validation {
    NotApplicable,
    Conforms,
    /// An explicit class witness is absent or a bounded lookup overflowed.
    Unknown,
    Violation,
}

#[derive(Clone, Default)]
struct Constraints {
    class: Option<NamedNode>,
    datatype: Option<NamedNode>,
    kind: Option<String>,
    min: Option<usize>,
    max: Option<usize>,
    has: Vec<Term>,
}
#[derive(Default)]
struct Shape {
    node: Constraints,
    paths: Vec<(NamedNode, Constraints)>,
}

/// Reusable shapes for a fixed vocabulary. TargetObjectsOf and TargetSubjectsOf
/// select values along the actual terminal edge in the indicated direction.
#[derive(Default)]
pub struct Shapes {
    shapes: Vec<Shape>,
    objects: HashMap<NamedNode, Vec<usize>>,
    subjects: HashMap<NamedNode, Vec<usize>>,
    classes: HashMap<NamedNode, Vec<usize>>,
    nodes: HashMap<Term, Vec<usize>>,
}
type Fields = HashMap<String, Vec<Term>>;

fn named(t: &Term) -> Result<&NamedNode> {
    if let Term::NamedNode(n) = t {
        Ok(n)
    } else {
        anyhow::bail!("expected an IRI in a shape")
    }
}
fn one<'a>(f: &'a Fields, name: &str) -> Result<Option<&'a Term>> {
    let Some(xs) = f.get(name) else {
        return Ok(None);
    };
    ensure!(xs.len() == 1, "duplicate sh:{name}");
    Ok(xs.first())
}
// Advisory ranking compares datatype IRIs. In strict mode also validate
// known lexical spaces without converting or canonicalizing answer values.
fn valid_lexical(l: &oxrdf::Literal) -> bool {
    let s = l.value().trim_matches([' ', '\t', '\r', '\n']);
    match l.datatype() {
        xsd::BOOLEAN => s.parse::<oxsdatatypes::Boolean>().is_ok(),
        xsd::DATE => s.parse::<oxsdatatypes::Date>().is_ok(),
        xsd::DATE_TIME => s.parse::<oxsdatatypes::DateTime>().is_ok(),
        xsd::TIME => s.parse::<oxsdatatypes::Time>().is_ok(),
        xsd::G_YEAR => s.parse::<oxsdatatypes::GYear>().is_ok(),
        xsd::G_YEAR_MONTH => s.parse::<oxsdatatypes::GYearMonth>().is_ok(),
        xsd::DURATION => s.parse::<oxsdatatypes::Duration>().is_ok(),
        xsd::INTEGER | xsd::NON_NEGATIVE_INTEGER => {
            let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
            !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && (l.datatype() == xsd::INTEGER
                    || !s.starts_with('-')
                    || digits.bytes().all(|b| b == b'0'))
        }
        xsd::DECIMAL => {
            let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
            let (a, b) = digits.split_once('.').unwrap_or((digits, ""));
            (!a.is_empty() || !b.is_empty())
                && a.bytes()
                    .chain(b.bytes())
                    .all(|digit| digit.is_ascii_digit())
        }
        xsd::DOUBLE | xsd::FLOAT => {
            matches!(s, "INF" | "-INF" | "NaN")
                || (s
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'e' | b'E' | b'+' | b'-' | b'.'))
                    && s.parse::<f64>().is_ok())
        }
        _ => true,
    }
}
fn constraints(f: &Fields, property: bool) -> Result<Constraints> {
    let iri = |key: &str| -> Result<_> { Ok(one(f, key)?.map(named).transpose()?.cloned()) };
    let kind = iri("nodeKind")?
        .map(|t| -> Result<_> {
            let k = t.as_str().strip_prefix(SH).context("invalid sh:nodeKind")?;
            ensure!(
                matches!(
                    k,
                    "IRI"
                        | "Literal"
                        | "BlankNode"
                        | "BlankNodeOrIRI"
                        | "BlankNodeOrLiteral"
                        | "IRIOrLiteral"
                ),
                "unsupported sh:nodeKind"
            );
            Ok(k.to_owned())
        })
        .transpose()?;
    let count = |key: &str| -> Result<Option<usize>> {
        let Some(t) = one(f, key)? else {
            return Ok(None);
        };
        ensure!(property, "sh:{key} requires a property shape");
        let Term::Literal(l) = t else {
            anyhow::bail!("invalid sh:{key}")
        };
        ensure!(l.datatype() == xsd::INTEGER, "invalid sh:{key} datatype");
        Ok(Some(l.value().parse()?))
    };
    let has = f.get("hasValue").cloned().unwrap_or_default();
    ensure!(
        !has.iter().any(|t| matches!(t, Term::BlankNode(_))),
        "blank node sh:hasValue is not portable"
    );
    Ok(Constraints {
        class: iri("class")?,
        datatype: iri("datatype")?,
        kind,
        min: count("minCount")?,
        max: count("maxCount")?,
        has,
    })
}

impl Shapes {
    /// Only direct predicate targets are safe to describe without probing
    /// the graph. These are hints, not evidence of conformance.
    pub(super) fn edge_hints(&self, edge: &Edge, labels: &Labels<'_>) -> Vec<String> {
        let index = if edge.inverse {
            &self.subjects
        } else {
            &self.objects
        };
        index
            .get(&edge.statement.predicate)
            .into_iter()
            .flatten()
            .take(2)
            .filter_map(|&id| {
                let c = &self.shapes[id].node;
                if let Some(class) = &c.class {
                    Some(format!("class {}", labels.name(class)))
                } else if let Some(t) = &c.datatype {
                    Some(format!("datatype {}", labels.name(t)))
                } else {
                    c.kind.as_ref().map(|k| format!("kind {k}"))
                }
            })
            .collect()
    }
    pub(super) fn targets_edge(&self, edge: &Edge) -> bool {
        let map = if edge.inverse {
            &self.subjects
        } else {
            &self.objects
        };
        !self.nodes.is_empty()
            || !self.classes.is_empty()
            || map.contains_key(&edge.statement.predicate)
    }
    pub fn len(&self) -> usize {
        self.shapes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.shapes.is_empty()
    }
    /// Construct advisory object shapes from declared, named ranges.
    /// This conversion is a policy choice. RDFS itself does not impose validation.
    pub fn from_ranges(schema: &[Statement]) -> Self {
        let mut out = Self::default();
        let data: HashSet<_> = schema
            .iter()
            .filter_map(|s| {
                let Term::NamedNode(n) = &s.object else {
                    return None;
                };
                (s.predicate == rdf::TYPE
                    && n.as_str().strip_prefix(OWL) == Some("DatatypeProperty"))
                .then_some(&s.subject)
            })
            .collect();
        let mut seen = HashSet::new();
        for t in schema {
            let (Term::NamedNode(p), Term::NamedNode(v)) = (&t.subject, &t.object) else {
                continue;
            };
            if t.predicate != rdfs::RANGE
                || !seen.insert((p, v))
                || v.as_str().strip_prefix(OWL) == Some("Thing")
                || *v == rdfs::RESOURCE
            {
                continue;
            }
            let mut c = Constraints::default();
            if *v == rdfs::LITERAL {
                c.kind = Some("Literal".into())
            } else if data.contains(&t.subject)
                || v.as_str().starts_with("http://www.w3.org/2001/XMLSchema#")
                || *v == rdf::LANG_STRING
            {
                c.datatype = Some(v.clone());
            } else {
                c.class = Some(v.clone())
            }
            let i = out.len();
            out.objects.entry(p.clone()).or_default().push(i);
            out.shapes.push(Shape {
                node: c,
                paths: vec![],
            });
        }
        out
    }

    /// Parse direct-path node shapes. Unknown SHACL features fail at load time.
    pub fn from_turtle(reader: impl Read) -> Result<Self> {
        let mut index = HashMap::<Term, Fields>::new();
        let mut order = Vec::new();
        for quad in RdfParser::from_format(RdfFormat::Turtle).for_reader(reader) {
            let t = quad?;
            let key = if t.predicate == rdf::TYPE {
                if let Term::NamedNode(n) = &t.object
                    && let Some(kind) = n.as_str().strip_prefix(SH)
                {
                    ensure!(
                        matches!(kind, "NodeShape" | "PropertyShape"),
                        "unsupported shape type {kind}"
                    );
                    continue;
                }
                continue;
            } else if let Some(key) = t.predicate.as_str().strip_prefix(SH) {
                key
            } else {
                continue;
            };
            ensure!(
                matches!(
                    key,
                    "targetObjectsOf"
                        | "targetSubjectsOf"
                        | "targetNode"
                        | "targetClass"
                        | "property"
                        | "path"
                        | "minCount"
                        | "maxCount"
                        | "datatype"
                        | "class"
                        | "nodeKind"
                        | "hasValue"
                        | "name"
                        | "description"
                        | "message"
                ),
                "unsupported sh:{key}"
            );
            if matches!(key, "name" | "description" | "message") {
                continue;
            }
            let node: Term = t.subject.into();
            if !index.contains_key(&node) {
                order.push(node.clone());
            }
            let values = index
                .entry(node)
                .or_default()
                .entry(key.into())
                .or_default();
            if !values.contains(&t.object) {
                values.push(t.object)
            }
        }
        let mut out = Self::default();
        let mut attached = HashSet::new();
        for id in &order {
            let fields = &index[id];
            if !fields.keys().any(|s| s.starts_with("target")) {
                continue;
            }
            let mut shape = Shape::default();
            let mut property = |f: &Fields| -> Result<()> {
                let path = named(one(f, "path")?.context("expected a direct sh:path")?)?;
                ensure!(
                    !f.contains_key("property"),
                    "nested property shapes are unsupported"
                );
                shape.paths.push((path.clone(), constraints(f, true)?));
                Ok(())
            };
            if fields.contains_key("path") {
                property(fields)?;
            } else {
                shape.node = constraints(fields, false)?;
                for n in fields.get("property").into_iter().flatten() {
                    property(index.get(n).context("missing property shape")?)?;
                    attached.insert(n);
                }
            }
            let pos = out.len();
            for (key, map) in [
                ("targetObjectsOf", &mut out.objects),
                ("targetSubjectsOf", &mut out.subjects),
                ("targetClass", &mut out.classes),
            ] {
                for t in fields.get(key).into_iter().flatten() {
                    map.entry(named(t)?.clone()).or_default().push(pos)
                }
            }
            for t in fields.get("targetNode").into_iter().flatten() {
                ensure!(
                    !matches!(t, Term::BlankNode(_)),
                    "unsupported blank node target"
                );
                out.nodes.entry(t.clone()).or_default().push(pos);
            }
            out.shapes.push(shape);
        }
        ensure!(
            order.iter().all(
                |id| attached.contains(id) || index[id].keys().any(|s| s.starts_with("target"))
            ),
            "unattached SHACL constraint"
        );
        ensure!(!out.is_empty(), "no supported shapes");
        Ok(out)
    }
}

impl<'a> SemanticZipper<'a> {
    /// Attach optional terminal binding validation to an autonomous cursor.
    pub fn with_shapes(mut self, shapes: &'a Shapes, policy: ShapePolicy) -> Result<Self> {
        ensure!(
            !self.begun && !shapes.is_empty(),
            "attach nonempty shapes before traversal"
        );
        ensure!(
            policy != ShapePolicy::Strict || self.lang.form == Form::Select,
            "strict terminal shapes require a SELECT question"
        );
        let agent = self
            .agent
            .as_mut()
            .context("shapes require autonomous search")?;
        agent.shapes = Some((shapes, policy));
        Ok(self)
    }
}
pub(super) struct Check<'a, 'b> {
    pub schema: &'a Ontology<'b>,
    pub source: &'a Source<'b>,
    pub deadline: Instant,
    pub budget: &'a SearchBudget,
    pub cost: &'a mut Cost,
    pub stats: &'a mut Navigation,
    pub strict: bool,
}
impl Check<'_, '_> {
    fn lookup(&mut self, term: &Term, p: &NamedNode) -> Result<Option<Vec<Term>>> {
        if matches!(term, Term::Literal(_)) {
            return Ok(Some(Vec::new()));
        }
        if !matches!(term, Term::NamedNode(_)) {
            return Ok(None);
        }
        let query = format!(
            "SELECT DISTINCT ?answer WHERE {{ GRAPH {} {{ {term} {p} ?answer }} }} LIMIT {}",
            self.source.graph,
            agent::MAX_VALUES + 1
        );
        if query.len() > 32768 {
            return Ok(None);
        }
        self.stats.shape_queries += 1;
        let rows = self
            .source
            .verify(&query, self.deadline, self.budget, self.cost)?;
        Ok((rows.len() <= agent::MAX_VALUES).then_some(rows))
    }
    fn instance(&mut self, t: &Term, class: &NamedNode) -> Result<Validation> {
        if matches!(t, Term::Literal(_)) {
            return Ok(Validation::Violation);
        }
        let Some(types) = self.lookup(t, &rdf::TYPE.into_owned())? else {
            return Ok(Validation::Unknown);
        };
        let mut disjoint = false;
        for ty in types {
            if let Term::NamedNode(n) = ty {
                if self.schema.subclass_of(&n, class) {
                    return Ok(Validation::Conforms);
                }
                disjoint |= self.schema.disjoint(&n, class);
            }
        }
        Ok(if disjoint {
            Validation::Violation
        } else {
            Validation::Unknown
        })
    }
    fn check(&mut self, c: &Constraints, values: &[Term]) -> Result<Validation> {
        if c.min.is_some_and(|n| values.len() < n)
            || c.max.is_some_and(|n| values.len() > n)
            || c.has.iter().any(|v| !values.contains(v))
        {
            return Ok(Validation::Violation);
        }
        let mut state = Validation::Conforms;
        for v in values {
            if let Some(kind) = &c.kind {
                let ok = match v {
                    Term::Literal(_) => matches!(
                        kind.as_str(),
                        "Literal" | "BlankNodeOrLiteral" | "IRIOrLiteral"
                    ),
                    Term::NamedNode(_) => {
                        matches!(kind.as_str(), "IRI" | "BlankNodeOrIRI" | "IRIOrLiteral")
                    }
                    Term::BlankNode(_) => matches!(
                        kind.as_str(),
                        "BlankNode" | "BlankNodeOrLiteral" | "BlankNodeOrIRI"
                    ),
                };
                if !ok {
                    return Ok(Validation::Violation);
                }
            }
            if let Some(dt) = &c.datatype
                && !matches!(v,Term::Literal(l) if l.datatype()==dt.as_ref() && (!self.strict || valid_lexical(l)))
            {
                return Ok(Validation::Violation);
            }
            if let Some(class) = &c.class {
                state = state.max(self.instance(v, class)?);
            }
            if state == Validation::Violation {
                break;
            }
        }
        Ok(state)
    }
    pub fn validate(
        &mut self,
        shapes: &Shapes,
        edge: &Edge,
        values: &[Term],
    ) -> Result<Validation> {
        let map = if edge.inverse {
            &shapes.subjects
        } else {
            &shapes.objects
        };
        let by_edge = map.get(&edge.statement.predicate);
        if by_edge.is_none() && shapes.nodes.is_empty() && shapes.classes.is_empty() {
            return Ok(Validation::NotApplicable);
        }
        let mut state = Validation::NotApplicable;
        for v in values {
            let mut selected: Vec<_> = by_edge
                .into_iter()
                .flatten()
                .chain(shapes.nodes.get(v).into_iter().flatten())
                .copied()
                .collect();
            if !shapes.classes.is_empty() && matches!(v, Term::NamedNode(_)) {
                let Some(types) = self.lookup(v, &rdf::TYPE.into_owned())? else {
                    return Ok(Validation::Unknown);
                };
                for (class, ids) in &shapes.classes {
                    if types
                        .iter()
                        .any(|t| matches!(t,Term::NamedNode(n)if self.schema.subclass_of(n,class)))
                    {
                        selected.extend(ids);
                    }
                }
            }
            selected.sort_unstable();
            selected.dedup();
            if self.strict && selected.is_empty() {
                return Ok(Validation::NotApplicable);
            }
            for i in selected {
                self.stats.shape_checks += 1;
                let s = &shapes.shapes[i];
                state = state.max(self.check(&s.node, std::slice::from_ref(v))?);
                for (p, c) in &s.paths {
                    let Some(rows) = self.lookup(v, p)? else {
                        state = state.max(Validation::Unknown);
                        continue;
                    };
                    state = state.max(self.check(c, &rows)?);
                }
                if state == Validation::Violation {
                    return Ok(state);
                }
            }
        }
        Ok(state)
    }
}
