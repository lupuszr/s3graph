//! Named-term consequences for ranking paths. Never materializes triples.
use super::*;
use std::collections::VecDeque;
const OWL: &str = "http://www.w3.org/2002/07/owl#";

#[derive(Default)]
pub(super) struct Rules<'a> {
    props: HashMap<&'a NamedNode, Vec<(&'a NamedNode, bool)>>,
    disjoint: HashMap<&'a NamedNode, Vec<&'a NamedNode>>,
}

impl<'a> Rules<'a> {
    pub(super) fn new(
        schema: &'a [Statement],
        parents: &mut HashMap<&'a NamedNode, Vec<&'a NamedNode>>,
    ) -> Self {
        let mut rules = Self::default();
        for t in schema {
            let (Term::NamedNode(a), Term::NamedNode(b)) = (&t.subject, &t.object) else {
                continue;
            };
            if t.predicate == rdfs::SUB_PROPERTY_OF {
                rules.props.entry(a).or_default().push((b, false));
            }
            match t.predicate.as_str().strip_prefix(OWL) {
                Some("equivalentClass") => {
                    parents.entry(a).or_default().push(b);
                    parents.entry(b).or_default().push(a);
                }
                Some("disjointWith") => {
                    rules.disjoint.entry(a).or_default().push(b);
                    rules.disjoint.entry(b).or_default().push(a);
                }
                Some(kind @ ("equivalentProperty" | "inverseOf")) => {
                    let inverse = kind == "inverseOf";
                    rules.props.entry(a).or_default().push((b, inverse));
                    rules.props.entry(b).or_default().push((a, inverse));
                }
                _ if t.predicate == rdf::TYPE
                    && b.as_str().strip_prefix(OWL) == Some("SymmetricProperty") =>
                {
                    rules.props.entry(a).or_default().push((a, true));
                }
                _ => {}
            }
        }
        rules
    }
    // Carry parity through chains of inverse properties. Keep traversal
    // linear in reachable declarations, even for cyclic vocabularies.
    pub(super) fn consequences(&self, p: &NamedNode) -> Vec<(&'a NamedNode, bool)> {
        let Some(&start) = self.props.get_key_value(p).map(|(k, _)| k) else {
            return Vec::new();
        };
        let mut seen = HashSet::from([(start, false)]);
        let mut queue = VecDeque::from([(start, false)]);
        let mut out = Vec::new();
        while let Some((node, flip)) = queue.pop_front() {
            if let Some(links) = self.props.get(node) {
                for &(q, rev) in links {
                    let key = (q, flip ^ rev);
                    if seen.insert(key) {
                        queue.push_back(key);
                        out.push(key);
                    }
                }
            }
        }
        out
    }
}
impl<'a> Ontology<'a> {
    /// Enable named class and oriented property inference for this vocabulary.
    pub fn with_owl(mut self) -> Self {
        if self.rules.is_none() {
            self.rules = Some(Box::new(Rules::new(self.schema, &mut self.parents)));
        }
        self
    }
    /// Consequences of a witnessed (s,p,o). A true flag swaps s and o.
    /// Excludes the original assertion, which remains the SPARQL witness.
    pub fn property_consequences(&self, p: &NamedNode) -> Vec<(&'a NamedNode, bool)> {
        self.rules
            .as_ref()
            .map_or_else(Vec::new, |r| r.consequences(p))
    }
    fn ancestors<'b>(&'b self, class: &'b NamedNode) -> HashSet<&'b NamedNode> {
        let mut stack = vec![class];
        let mut seen = HashSet::new();
        while let Some(t) = stack.pop() {
            if seen.insert(t)
                && let Some(parents) = self.parents.get(t)
            {
                stack.extend(parents.iter().copied());
            }
        }
        seen
    }
    pub fn subclass_of(&self, child: &NamedNode, parent: &NamedNode) -> bool {
        child == parent || self.ancestors(child).contains(parent)
    }
    pub fn disjoint(&self, a: &NamedNode, b: &NamedNode) -> bool {
        let Some(rules) = &self.rules else {
            return false;
        };
        let right = self.ancestors(b);
        self.ancestors(a).iter().any(|t| {
            rules
                .disjoint
                .get(t)
                .is_some_and(|ds| ds.iter().any(|d| right.contains(d)))
        })
    }
}
