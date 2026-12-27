//! A deterministic projection of explicit statements and a pinned RDF schema.
//! Derived relations affect the text only. They are never asserted or returned
//! as source matches.
use super::*;
use oxrdf::vocab::{rdf, rdfs};
use verbalize::{TEMPLATE, Template, common, relation, sentence, typed, words};

pub(super) const CHAIN: NamedNodeRef<'static> =
    NamedNodeRef::new_unchecked("http://www.w3.org/2002/07/owl#propertyChainAxiom");

fn read(reader: &Reader, graph: &str, token: Token<'_>) -> Result<Vec<Statement>> {
    let graph = NamedNodeRef::new(graph)?;
    let query = spargebra::SparqlParser::new().parse_query(&format!(
        "SELECT ?s ?p ?o WHERE {{ GRAPH {graph} {{ ?s ?p ?o }} }}"
    ))?;
    let QueryStream::Select { rows, .. } = reader.project_stream(query, Term::clone)? else {
        unreachable!()
    };
    let mut sorted = BTreeMap::new();
    for row in rows {
        check(token)?;
        let mut row = row?.into_iter();
        let (Some(Some(subject)), Some(Some(Term::NamedNode(predicate))), Some(Some(object))) =
            (row.next(), row.next(), row.next())
        else {
            bail!("invalid RDF binding")
        };
        let fact = Statement {
            subject,
            predicate,
            object,
        };
        sorted.insert(fact.key(), fact);
    }
    Ok(sorted.into_values().collect())
}

pub(super) fn schema(reader: &Reader, graph: &str) -> Result<Vec<Statement>> {
    let rows = read(reader, graph, None)?;
    filter_schema(rows)
}

pub(super) fn filter_schema(mut rows: Vec<Statement>) -> Result<Vec<Statement>> {
    rows.retain(|r| {
        matches!(
            r.predicate.as_ref(),
            rdf::TYPE
                | rdf::FIRST
                | rdf::REST
                | rdfs::LABEL
                | rdfs::COMMENT
                | rdfs::DOMAIN
                | rdfs::RANGE
                | rdfs::SUB_CLASS_OF
                | TEMPLATE
                | CHAIN
        )
    });
    ensure!(!rows.is_empty(), "no supported ontology statements");
    Ok(rows)
}

#[derive(Default)]
struct Words {
    labels: BTreeSet<String>,
    comments: BTreeSet<String>,
    label_sources: BTreeSet<u32>,
    comment_sources: BTreeSet<u32>,
}
struct Chain<'a> {
    predicate: &'a Term,
    steps: Vec<&'a NamedNode>,
}

type Edges<'a> = HashMap<&'a Term, Vec<&'a Term>>;
#[derive(Default)]
struct Renderer<'a> {
    schema_names: HashSet<&'a NamedNode>,
    words: HashMap<Term, Words>,
    templates: HashMap<&'a NamedNode, Template>,
    frames: HashMap<&'a NamedNode, verbalize::Frame<'a>>,
    outgoing: HashMap<&'a Term, Vec<u32>>,
    parents: Edges<'a>,
    domains: Edges<'a>,
    ranges: Edges<'a>,
    chains: Vec<Chain<'a>>,
    facts: &'a [Statement],
}

impl<'a> Renderer<'a> {
    fn new(schema: &'a [Statement], facts: &'a [Statement]) -> Result<Self> {
        let mut this = Self {
            facts,
            frames: verbalize::frames(schema),
            ..Self::default()
        };
        let mut lists = HashMap::<&Term, (Vec<&Term>, Vec<&Term>)>::new();
        for t in schema {
            if let Term::NamedNode(name) = &t.subject {
                this.schema_names.insert(name);
            }
            match t.predicate.as_ref() {
                TEMPLATE => {
                    let Term::NamedNode(predicate) = &t.subject else {
                        bail!("vec:template needs a predicate IRI")
                    };
                    ensure!(
                        this.templates
                            .insert(predicate, Template::parse(&t.object)?)
                            .is_none(),
                        "multiple vec:template values on {predicate}"
                    );
                }
                rdf::FIRST => lists.entry(&t.subject).or_default().0.push(&t.object),
                rdf::REST => lists.entry(&t.subject).or_default().1.push(&t.object),
                rdfs::SUB_CLASS_OF => this.parents.entry(&t.subject).or_default().push(&t.object),
                rdfs::DOMAIN => this.domains.entry(&t.subject).or_default().push(&t.object),
                rdfs::RANGE => this.ranges.entry(&t.subject).or_default().push(&t.object),
                _ => this.describe(t, None),
            }
        }
        for axiom in schema.iter().filter(|t| t.predicate.as_ref() == CHAIN) {
            ensure!(
                matches!(axiom.subject, Term::NamedNode(_)),
                "chain head must be an IRI"
            );
            let mut node = &axiom.object;
            let mut seen = HashSet::new();
            let mut steps = Vec::new();
            while !matches!(node, Term::NamedNode(n) if n.as_ref()==rdf::NIL) {
                ensure!(seen.insert(node), "cyclic OWL list");
                let (first, rest) = lists.get(node).context("incomplete OWL list")?;
                ensure!(first.len() == 1 && rest.len() == 1, "ambiguous OWL list");
                let Term::NamedNode(p) = first[0] else {
                    bail!("expected named chain predicate")
                };
                steps.push(p);
                node = rest[0];
            }
            ensure!(
                steps.len() >= 2,
                "a property chain requires at least two steps"
            );
            this.chains.push(Chain {
                predicate: &axiom.subject,
                steps,
            });
        }
        for (i, t) in facts.iter().enumerate() {
            let id = u32::try_from(i)?;
            this.outgoing.entry(&t.subject).or_default().push(id);
            this.describe(t, Some(id));
        }
        Ok(this)
    }
    fn describe(&mut self, t: &Statement, id: Option<u32>) {
        if !matches!(t.predicate.as_ref(), rdfs::LABEL | rdfs::COMMENT) {
            return;
        }
        let Term::Literal(value) = &t.object else {
            return;
        };
        if value.value().trim().is_empty() {
            return;
        }
        let entry = self.words.entry(t.subject.clone()).or_default();

        // Keep each fact on one line even for newlines and control characters.
        let text = value.value().chars().flat_map(char::escape_debug).collect();
        if t.predicate.as_ref() == rdfs::LABEL {
            entry.labels.insert(text);
            entry.label_sources.extend(id);
        } else {
            entry.comments.insert(text);
            entry.comment_sources.extend(id);
        }
    }
    fn name(&self, node: &Term, out: &mut Output) -> String {
        let desc = self.words.get(node);
        let name = desc
            .filter(|w| !w.labels.is_empty())
            .map(|w| w.labels.iter().cloned().collect::<Vec<_>>().join(" / "))
            .unwrap_or_else(|| match node {
                Term::NamedNode(n) if n.as_ref() == rdf::TYPE => "type".into(),
                Term::NamedNode(n) if n.as_ref() == rdfs::LABEL => "label".into(),
                Term::NamedNode(n) if n.as_ref() == rdfs::COMMENT => "comment".into(),
                Term::NamedNode(n) => words(n),
                Term::Literal(l) => l.value().chars().flat_map(char::escape_debug).collect(),
                _ => node.to_string(),
            });
        if let Some(desc) = desc {
            out.refs.extend(&desc.label_sources);
            out.detail_refs.extend(&desc.comment_sources);
            for comment in &desc.comments {
                out.details.insert(sentence(comment.clone()));
            }
        }
        name
    }
    // If an actor or event has no label, display its explicit named classes.
    // The RDF binding and posting still retain the actual node identity.
    fn display(&self, node: &Term, out: &mut Output) -> String {
        if self.words.get(node).is_none_or(|w| w.labels.is_empty()) {
            let mut classes = BTreeSet::new();
            for (id, t) in self
                .edges(node)
                .filter(|(_, t)| t.predicate.as_ref() == rdf::TYPE)
            {
                if self
                    .words
                    .get(&t.object)
                    .is_some_and(|w| !w.labels.is_empty())
                {
                    classes.insert(self.name(&t.object, out));
                    out.refs.insert(id);
                }
            }
            if !classes.is_empty() {
                if self.words.contains_key(node) {
                    self.name(node, out);
                }
                return format!(
                    "The {}",
                    common(&classes.into_iter().collect::<Vec<_>>().join(" / "))
                );
            }
        }
        self.name(node, out)
    }
    fn unique(&self, node: &Term, p: NamedNodeRef<'_>) -> Option<(u32, &'a Statement)> {
        let mut values = self.edges(node).filter(|(_, t)| t.predicate.as_ref() == p);
        let result = values.next()?;
        values.next().is_none().then_some(result)
    }
    fn line(&self, t: &Statement, out: &mut Output, anchor: bool) -> String {
        let object = self.display(&t.object, out);
        if let Some(template) = self.templates.get(&t.predicate) {
            // Stage evidence separately: an absent or ambiguous slot invalidates
            // the entire template, including any earlier successful bindings.
            let mut evidence = Output::default();
            if let Some(text) = template.render(
                || self.display(&t.subject, out),
                &object,
                |predicate| {
                    let (id, sibling) = self.unique(&t.subject, predicate.as_ref())?;
                    evidence.refs.insert(id);
                    evidence.consumed.insert(id);
                    Some(self.display(&sibling.object, &mut evidence))
                },
            ) {
                out.refs.extend(evidence.refs);
                if anchor {
                    out.templated = true;
                    out.consumed = evidence.consumed;
                }
                return text;
            }
        } else if anchor
            && !self.labeled(&t.subject)
            && let Some(frame) = self.frames.get(&t.predicate)
            && let Some((class_id, class)) = self.unique(&t.subject, rdf::TYPE)
            && &class.object == frame.class
            && let Some((id, sibling)) = self.unique(&t.subject, frame.actor.as_ref())
            && self.labeled(&sibling.object)
            && self.labeled(&t.object)
        {
            out.templated = true;
            out.refs.extend([class_id, id]);
            out.consumed.insert(id);
            let actor = self.display(&sibling.object, out);
            return sentence(format!("{actor} {} {object}", frame.phrase));
        }
        let subject = self.display(&t.subject, out);
        match t.predicate.as_ref() {
            rdf::TYPE if subject == format!("The {}", common(&object)) => typed("This", &object),
            rdf::TYPE => typed(&subject, &object),
            rdfs::LABEL => sentence(format!("The name is {object}")),
            rdfs::COMMENT => sentence(format!("{subject}: {object}")),
            _ => {
                let pred = self.name(&t.predicate.clone().into(), out);
                if !self.labeled(&t.subject)
                    && let Some(class) = subject.strip_prefix("The ")
                    && !verbalize::verbal(&common(&pred))
                {
                    let role = common(&pred);
                    if anchor {
                        sentence(format!("{object} is the {role} of the {class}"))
                    } else {
                        sentence(format!("{object} is the {role}"))
                    }
                } else {
                    relation(&subject, &pred, &object)
                }
            }
        }
    }
    fn labeled(&self, t: &Term) -> bool {
        self.words.get(t).is_some_and(|w| !w.labels.is_empty())
    }
    fn edges(&self, node: &Term) -> impl Iterator<Item = (u32, &'a Statement)> + '_ {
        self.outgoing
            .get(node)
            .into_iter()
            .flatten()
            .map(|&id| (id, &self.facts[id as usize]))
    }

    fn follow(
        &self,
        start: &'a Term,
        chain: &Chain<'a>,
        token: Token<'_>,
    ) -> Result<HashMap<&'a Term, BTreeSet<u32>>> {
        let mut paths = HashMap::from([(start, BTreeSet::<u32>::new())]);
        for &predicate in &chain.steps {
            check(token)?;
            let mut next = HashMap::<&Term, BTreeSet<u32>>::new();
            for (node, prior) in paths {
                for (id, t) in self.edges(node).filter(|(_, e)| &e.predicate == predicate) {
                    if matches!(t.object, Term::Literal(_)) {
                        continue;
                    }
                    let proof = next.entry(&t.object).or_default();
                    proof.extend(&prior);
                    proof.insert(id);
                }
            }
            paths = next;
            if paths.is_empty() {
                break;
            }
        }
        Ok(paths)
    }
    // Union evidence for paths ending at the same node. Dead ends contribute
    // no evidence. Each step consumes explicit edges, never inferred edges.
    fn derive(&self, anchor: &'a Statement, out: &mut Output, token: Token<'_>) -> Result<()> {
        for chain in &self.chains {
            let paths = self.follow(&anchor.subject, chain, token)?;
            for (end, proof) in paths {
                // Named participants and explicit path sentences already convey
                // the chain. Retain the derived description for opaque paths.
                let named = proof
                    .iter()
                    .all(|&id| self.labeled(&self.facts[id as usize].object));
                out.edges.extend(proof);
                if named {
                    out.named_path = true;
                    continue;
                }
                out.opaque_path = true;
                let p = self.name(chain.predicate, out);
                let o = self.display(end, out);
                let name = self.display(&anchor.subject, out);
                out.details.insert(relation(&name, &p, &o));
            }
        }
        Ok(())
    }
    fn types(&self, node: &Term, mut pending: Vec<&'a Term>, out: &mut Output) {
        for (id, t) in self
            .edges(node)
            .filter(|(_, t)| t.predicate.as_ref() == rdf::TYPE)
        {
            pending.push(&t.object);
            out.refs.insert(id);
        }
        let mut seen = HashSet::new();
        while let Some(class) = pending.pop() {
            if !matches!(class, Term::NamedNode(_)) || !seen.insert(class) {
                continue;
            }
            let (n, c) = (self.display(node, out), self.name(class, out));
            if n != c && n != format!("The {}", common(&c)) {
                out.details.insert(typed(&n, &c));
            }
            pending.extend(self.parents.get(class).into_iter().flatten().copied());
        }
    }
    fn render(&self, id: u32, token: Token<'_>) -> Result<(String, Vec<u32>)> {
        let anchor = &self.facts[id as usize];
        let mut out = Output::default();
        let main = self.line(anchor, &mut out, true);
        out.edges.insert(id);
        let metadata = matches!(
            anchor.predicate.as_ref(),
            rdf::TYPE | rdfs::LABEL | rdfs::COMMENT
        );
        // Keep metadata focused. A label should not describe every relation
        // of a named subject. Unnamed nodes still need identifying context.
        let named_subject = self.labeled(&anchor.subject);
        if !metadata || !named_subject {
            self.derive(anchor, &mut out, token)?;
            if !out.templated && !named_subject {
                for (other, t) in self.edges(&anchor.subject) {
                    if self.schema_names.contains(&t.predicate)
                        && !matches!(
                            t.predicate.as_ref(),
                            rdf::TYPE | rdfs::COMMENT | rdfs::LABEL
                        )
                    {
                        out.edges.insert(other);
                    }
                }
            }
        }
        // A self-contained relation needs no unrelated facts about a
        // named subject. Keep type hints on opaque roles and endpoints.
        let predicate = Term::from(anchor.predicate.clone());
        let needs_description = self
            .words
            .get(&predicate)
            .is_some_and(|w| w.labels.is_empty() && !w.comments.is_empty());
        let named_pair = !metadata
            && !needs_description
            && named_subject
            && (self.labeled(&anchor.object) || matches!(anchor.object, Term::Literal(_)));
        let concise = out.templated || ((out.named_path || named_pair) && !out.opaque_path);
        let mut types = HashMap::<&Term, Vec<&Term>>::new();
        for edge in std::mem::take(&mut out.edges) {
            check(token)?;
            let t = &self.facts[edge as usize];
            if edge != id && !out.consumed.contains(&edge) {
                let line = self.line(t, &mut out, false);
                if t.subject == anchor.subject {
                    out.lines.insert(line);
                } else {
                    out.path.insert(line);
                }
                out.refs.insert(edge);
            }
            if concise {
                continue;
            }
            let predicate = Term::from(t.predicate.clone());
            types
                .entry(&t.subject)
                .or_default()
                .extend(self.domains.get(&predicate).into_iter().flatten().copied());
            if !matches!(t.object, Term::Literal(_)) {
                types
                    .entry(&t.object)
                    .or_default()
                    .extend(self.ranges.get(&predicate).into_iter().flatten().copied());
            }
        }
        for (node, classes) in types {
            self.types(node, classes, &mut out);
        }
        if concise {
            out.details.clear();
        } else {
            out.refs.extend(out.detail_refs);
        }
        out.refs.remove(&id);
        out.lines.remove(&main);
        out.details.remove(&main);
        out.path.remove(&main);
        let mut text = main;
        for line in out
            .lines
            .iter()
            .chain(out.path.difference(&out.lines))
            .chain(
                out.details
                    .difference(&out.lines)
                    .filter(|line| !out.path.contains(*line)),
            )
        {
            text.push(' ');
            text.push_str(line);
        }
        Ok((text, out.refs.into_iter().collect()))
    }
}
#[derive(Default)]
struct Output {
    refs: BTreeSet<u32>,
    edges: BTreeSet<u32>,
    lines: BTreeSet<String>,
    path: BTreeSet<String>,
    details: BTreeSet<String>,
    detail_refs: BTreeSet<u32>,
    consumed: BTreeSet<u32>,
    templated: bool,
    named_path: bool,
    opaque_path: bool,
}

impl Documents {
    pub(super) fn build(
        reader: &Reader,
        graph: &str,
        schema: Vec<Statement>,
        token: Token<'_>,
    ) -> Result<Self> {
        let facts = read(reader, graph, token)?;
        Self::render_all(facts, schema, token)
    }

    pub(super) fn render_all(
        facts: Vec<Statement>,
        schema: Vec<Statement>,
        token: Token<'_>,
    ) -> Result<Self> {
        let renderer = Renderer::new(&schema, &facts)?;
        let mut documents = Vec::<Document>::new();
        let mut ids = HashMap::<[u8; 32], usize>::new();
        let mut dependencies = Vec::with_capacity(facts.len());
        for i in 0..facts.len() {
            check(token)?;
            let id = u32::try_from(i)?;
            let (text, refs) = renderer.render(id, token)?;
            let key = Sha256::digest(text.as_bytes()).into();
            let pos = if let Some(&pos) = ids.get(&key) {
                ensure!(
                    documents[pos].text == text,
                    "distinct text with the same digest"
                );
                pos
            } else {
                let index = documents.len();
                documents.push(Document {
                    text,
                    owners: vec![],
                });
                ids.insert(key, index);
                index
            };
            documents[pos].owners.push(id);
            dependencies.push(refs);
        }
        Ok(Self {
            schema,
            facts,
            dependencies,
            documents,
        })
    }
}

pub(super) struct Witness {
    pub head: NamedNode,
    pub facts: Arc<[u32]>,
}
pub(super) type Paths = HashMap<u32, Vec<Witness>>;

// An actual assertion (s, p, o) and a declared property chain from s to
// the SAME o form a verified join. Never manufacture the implied triple.
impl Documents {
    pub(super) fn closed_paths(&self, token: Token<'_>) -> Result<Paths> {
        let mut out = Paths::new();
        if !self.schema.iter().any(|t| t.predicate == CHAIN) {
            return Ok(out);
        }
        let renderer = Renderer::new(&self.schema, &self.facts)?;
        for subject in renderer.outgoing.keys() {
            for chain in &renderer.chains {
                let Term::NamedNode(head) = chain.predicate else {
                    continue;
                };
                let ends = renderer.follow(subject, chain, token)?;
                if ends.is_empty() {
                    continue;
                }
                let mut shared = HashMap::new();
                for (id, t) in renderer.edges(subject) {
                    check(token)?;
                    if let Some(proof) = ends.get(&t.object)
                        && !proof.contains(&id)
                        && t.predicate != rdf::TYPE
                        && t.predicate != rdfs::LABEL
                    {
                        let facts = shared
                            .entry(&t.object)
                            .or_insert_with(|| Arc::<[u32]>::from_iter(proof.iter().copied()));
                        out.entry(id).or_default().push(Witness {
                            head: head.clone(),
                            facts: facts.clone(),
                        });
                    }
                }
            }
        }
        Ok(out)
    }
}
