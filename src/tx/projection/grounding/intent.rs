//! Link on the original tokens. Only the query sent to the ontology scorer
//! loses entity names. Every other search operation keeps the original terms.
use super::*;

pub(super) struct Span {
    pub start: usize,
    pub end: usize,
    pub id: u32,
}

pub(super) struct Intent<'a> {
    pub mask: String,
    pub entities: Vec<&'a Term>,
    pub remainder: String,
}

impl Links {
    fn term<'a>(&self, data: &'a Documents, id: u32) -> &'a Term {
        let slot = self.endpoints[id as usize];
        let t = &data.facts[slot / 2];
        if slot & 1 == 0 { &t.subject } else { &t.object }
    }

    // Both the in-memory builder and wire reader sort by serialized SPO.
    // Find only this predicate or class's declarations in the pinned ontology.
    fn declarations<'a>(
        data: &'a Documents,
        iri: &NamedNode,
    ) -> impl Iterator<Item = &'a Statement> {
        // Compare the terminating '>' too. A raw IRI prefix sorts differently
        // from its N-Triples token. Blank node subjects sort after all IRIs.
        let less = |t: &Statement| match &t.subject {
            Term::NamedNode(n) => n
                .as_str()
                .bytes()
                .chain([b'>'])
                .cmp(iri.as_str().bytes().chain([b'>']))
                .is_lt(),
            _ => false,
        };
        let start = data.schema.partition_point(less);
        let subject = Term::NamedNode(iri.clone());
        data.schema[start..]
            .iter()
            .take_while(move |t| t.subject == subject)
    }

    fn replacement(&self, data: &Documents, id: u32, token: Token<'_>) -> Result<String> {
        let node = self.term(data, id);
        let mut types = HashSet::new();
        let mut roles = HashSet::new();
        for &i in &self.postings[id as usize] {
            check(token)?;
            let t = &data.facts[i as usize];
            if node == &t.subject {
                if t.predicate == rdf::TYPE {
                    if let Term::NamedNode(n) = &t.object {
                        types.insert(n);
                    }
                } else {
                    roles.insert((&t.predicate, rdfs::DOMAIN));
                }
            }
            if node == &t.object {
                roles.insert((&t.predicate, rdfs::RANGE));
            }
        }
        if types.is_empty() {
            for (p, role) in roles {
                for t in Self::declarations(data, p) {
                    if t.predicate == role
                        && let Term::NamedNode(n) = &t.object
                    {
                        types.insert(n);
                    }
                }
            }
        }
        if types.len() == 1 {
            let iri = types.into_iter().next().unwrap();
            if let Some(label) = Self::declarations(data, iri).find_map(|t| {
                if t.predicate == rdfs::LABEL
                    && let Term::Literal(l) = &t.object
                {
                    let label = normalize(l.value());
                    if !label.is_empty() && label.len() <= 80 {
                        return Some(label);
                    }
                }
                None
            }) {
                return Ok(label);
            }
        }
        Ok("entity".into())
    }

    pub(super) fn intent<'a>(
        &self,
        data: &'a Documents,
        text: &str,
        spans: &[Span],
        masked: bool,
        token: Token<'_>,
    ) -> Result<Option<Intent<'a>>> {
        let text = normalize(text);
        let mut mask = String::new();
        let mut remainder = String::new();
        let mut offset = 0;
        let mut replacements = HashMap::new();
        let mut entities = Vec::new();
        for s in spans {
            let before = &text[offset..s.start];
            mask.push_str(before);
            remainder.push_str(before);
            if let std::collections::hash_map::Entry::Vacant(e) = replacements.entry(s.id) {
                entities.push(self.term(data, s.id));
                e.insert(if masked {
                    self.replacement(data, s.id, token)?
                } else {
                    String::new()
                });
            }
            mask.push_str(&replacements[&s.id]);
            offset = s.end;
        }
        mask.push_str(&text[offset..]);
        remainder.push_str(&text[offset..]);
        if remainder.trim().is_empty() || mask == text {
            return Ok(None);
        }
        Ok(Some(Intent {
            mask,
            entities,
            remainder,
        }))
    }
}

// An intent is a preference within the eligible rows. It must never remove
// the only answer, turn an annotation into a relation or assert a new fact.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    Name,
    Type,
    Relation,
}

impl Role {
    fn of(t: &Statement) -> Self {
        if label(&t.predicate) {
            Self::Name
        } else if t.predicate == rdf::TYPE {
            Self::Type
        } else {
            Self::Relation
        }
    }
}

impl Intent<'_> {
    fn preferred(&self) -> Role {
        // Test only words outside linked aliases (e.g. "The Name of the Rose").
        let mut role = Role::Relation;
        for w in self.remainder.split_whitespace() {
            match w {
                "named" | "called" | "name" | "label" | "ime" | "imenu" | "naziv" | "zove"
                | "име" | "имену" | "назив" | "зове" => return Role::Name,
                "type" | "class" | "kind" | "category" | "tip" | "tipa" | "klasa" | "klase"
                | "тип" | "типа" | "класа" | "класе" => role = Role::Type,
                _ => (),
            }
        }
        role
    }

    pub(super) fn apply(
        &self,
        ranked: &mut [Ranked],
        index: &Index,
        paths: &context::Paths,
        scores: &HashMap<&str, f64>,
        metrics: &mut VectorMetrics,
        token: Token<'_>,
    ) -> Result<()> {
        let preferred = self.preferred();
        let fact = |h: &Ranked| &index.data.facts[h.id as usize];
        let evidence = |h: &Ranked| {
            let direct = scores.get(fact(h).predicate.as_str()).copied();
            let heads = paths
                .get(&h.id)
                .into_iter()
                .flatten()
                .filter_map(|w| scores.get(w.head.as_str()).copied());
            direct.into_iter().chain(heads).reduce(f64::max)
        };
        let mut best = None::<f64>;
        let mut any = false;
        let mut mixed = false;
        for h in ranked.iter() {
            check(token)?;
            let t = fact(h);
            if Role::of(t) == preferred {
                any = true;
                if let Some(s) = evidence(h) {
                    best = Some(best.map_or(s, |old| old.max(s)));
                }
            } else {
                mixed = true;
            }
        }
        // When the anchors already agree on their role, the existing
        // concept scorer has used all the evidence from predicate labels.
        if !any || !mixed {
            return Ok(());
        }
        for h in ranked {
            check(token)?;
            let t = fact(h);
            // Bound the score without clipping high cosines to identical 1s.
            if Role::of(t) != preferred {
                h.score /= 1.07;
                continue;
            }
            metrics.predicate_matches += 1;
            let penalty = best
                .zip(evidence(h))
                .map_or(0., |(max, score)| (0.25 * (max - score)).clamp(0., 0.04));
            let mut covered = 0;
            for &entity in &self.entities {
                let mentions = |t: &Statement| entity == &t.subject || entity == &t.object;
                let mut found = mentions(t);
                if !found && let Some(proofs) = paths.get(&h.id) {
                    for &id in proofs.iter().flat_map(|w| w.facts.iter()) {
                        check(token)?;
                        if mentions(&index.data.facts[id as usize]) {
                            found = true;
                            break;
                        }
                    }
                }
                covered += usize::from(found);
            }
            let coverage = covered as f64 / self.entities.len() as f64;
            // A reified event can have multiple roles in one document. Prefer
            // the role filled by the last named entity, with a small weight.
            let focus = if self.entities.len() > 1 && self.entities.last() == Some(&&t.object) {
                0.01
            } else {
                0.
            };
            h.score = (h.score + 0.04 + 0.02 * coverage + focus - penalty) / 1.07;
        }
        Ok(())
    }
}
