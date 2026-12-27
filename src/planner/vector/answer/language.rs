//! Small English lexical model for ranking, independent of dataset names.
//! All RDF constants come from the pinned snapshot.
use crate::tx::projection::{Statement, iri_words};
use oxrdf::{NamedNode, Term, vocab::rdfs};
use std::collections::{HashMap, HashSet};

fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect()
}
fn canonical(word: &str) -> String {
    let root = match word {
        "born" | "birthplace" => "birth",
        "died" | "die" | "dead" => "death",
        "marry" | "married" | "wife" | "husband" => "spouse",
        "mother" | "father" => "parent",
        "son" | "daughter" | "children" => "child",
        "write" | "written" | "wrote" | "writer" => "author",
        "founded" | "founder" | "founding" | "established" => "found",
        "work" | "works" | "employer" | "employment" => "employ",
        "website" | "websites" | "homepage" => "website",
        "job" | "profession" | "occupation" => "occupation",
        "starring" | "starred" | "actors" | "actor" | "cast" => "star",
        "created" | "creator" => "create",
        "directed" | "director" => "direct",
        "published" | "publisher" => "publish",
        "located" | "location" => "place",
        "produced" | "producer" => "produce",
        "named" | "called" => "name",
        w if w.len() > 4 && w.ends_with("ies") => return format!("{}y", &w[..w.len() - 3]),
        w if w.len() > 3 && w.ends_with('s') && !w.ends_with("ss") => &w[..w.len() - 1],
        w => w,
    };
    root.to_owned()
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Form {
    Select,
    Count,
    Ask,
}

pub(crate) struct Language<'a> {
    pub(crate) enabled: bool,
    raw: Vec<String>,
    terms: HashSet<String>,
    labels: HashMap<&'a NamedNode, Vec<&'a str>>,
    pub form: Form,
    pub same: bool,
    pub plural: bool,
    time: bool,
    location: bool,
    person: bool,
}
impl<'a> Language<'a> {
    /// No parsing, English vocabulary, type inference, or question-dependent
    /// features. Project reached RDF values when no operator was inferred.
    pub(crate) fn disabled() -> Self {
        Self {
            enabled: false,
            raw: Vec::new(),
            terms: HashSet::new(),
            labels: HashMap::new(),
            form: Form::Select,
            same: false,
            plural: false,
            time: false,
            location: false,
            person: false,
        }
    }
    fn labels(
        schema: &'a [Statement],
        anchors: &'a [crate::tx::projection::Hit],
    ) -> HashMap<&'a NamedNode, Vec<&'a str>> {
        let mut labels = HashMap::<_, Vec<_>>::new();
        for fact in schema.iter().chain(
            anchors
                .iter()
                .flat_map(|h| h.context.dependencies.iter().chain([&h.context.statement])),
        ) {
            if fact.predicate == rdfs::LABEL
                && let (Term::NamedNode(n), Term::Literal(l)) = (&fact.subject, &fact.object)
                && l.language().is_none_or(|lang| lang == "en")
            {
                labels.entry(n).or_default().push(l.value());
            }
        }
        labels
    }
    pub(crate) fn exact_names(
        text: &str,
        schema: &'a [Statement],
        anchors: &'a [crate::tx::projection::Hit],
    ) -> Self {
        Self {
            raw: tokens(text),
            labels: Self::labels(schema, anchors),
            ..Self::disabled()
        }
    }
    pub fn new(
        text: &str,
        schema: &'a [Statement],
        anchors: &'a [crate::tx::projection::Hit],
    ) -> Self {
        let raw = tokens(text);
        let labels = Self::labels(schema, anchors);
        let first = raw.first().map(String::as_str).unwrap_or("");
        let count = first == "how" && raw.get(1).is_some_and(|s| s == "many");
        let form = if count {
            Form::Count
        } else if matches!(
            first,
            "is" | "was" | "were" | "are" | "does" | "do" | "has" | "have" | "did" | "can"
        ) {
            Form::Ask
        } else {
            Form::Select
        };
        let time = first == "when";
        let location = first == "where";
        let person = matches!(first, "who" | "whom" | "whose");
        let same = raw
            .iter()
            .position(|w| w == "same")
            .zip(raw.iter().rposition(|w| w == "as"))
            .is_some_and(|(a, b)| b > a + 1);
        let plural = raw
            .iter()
            .any(|w| matches!(w.as_str(), "are" | "were" | "all" | "list" | "many"))
            || (matches!(first, "which" | "what")
                && raw
                    .get(1)
                    // Auxiliaries in "what is" or "which was" do not mark a plural noun.
                    .is_some_and(|s| {
                        !matches!(s.as_str(), "is" | "was" | "does" | "has")
                            && s.ends_with('s')
                            && !s.ends_with("ss")
                    }));
        let terms = raw
            .iter()
            .filter(|w| {
                !matches!(
                    w.as_str(),
                    "where"
                        | "when"
                        | "who"
                        | "which"
                        | "what"
                        | "was"
                        | "is"
                        | "were"
                        | "are"
                        | "has"
                        | "do"
                        | "did"
                        | "does"
                        | "the"
                        | "a"
                        | "an"
                        | "in"
                        | "on"
                        | "as"
                        | "how"
                        | "many"
                        | "of"
                        | "and"
                        | "give"
                        | "all"
                        | "to"
                        | "me"
                        | "from"
                        | "same"
                        | "for"
                        | "by"
                        | "at"
                        | "with"
                        | "that"
                        | "s"
                )
            })
            .map(|w| canonical(w))
            .collect();
        Self {
            enabled: true,
            raw,
            terms,
            labels,
            form,
            same,
            plural,
            time,
            location,
            person,
        }
    }
    fn phrase(&self, words: &[String]) -> bool {
        !words.is_empty() && self.raw.windows(words.len()).any(|window| window == words)
    }
    pub fn mention(&self, t: &Term) -> f64 {
        if !self.enabled {
            let Term::NamedNode(n) = t else { return 0. };
            return f64::from(
                !self.raw.is_empty()
                    && (self.phrase(&tokens(&iri_words(n)))
                        || self
                            .labels
                            .get(n)
                            .into_iter()
                            .flatten()
                            .any(|label| self.phrase(&tokens(label)))),
            );
        }
        let mut score = 0.0f64;
        let mut consider = |s: &str| {
            if s.len() > 512 {
                return;
            }
            let parts = tokens(s);
            if !parts.is_empty()
                && self.phrase(&parts)
                && parts.iter().any(|w| self.terms.contains(&canonical(w)))
            {
                score = score.max(1.0);
            } else if !parts.is_empty() {
                let matched = parts
                    .iter()
                    .filter(|t| self.terms.contains(&canonical(t)))
                    .count();
                score = score.max(0.65 * matched as f64 / parts.len() as f64);
            }
        };
        match t {
            Term::NamedNode(n) => {
                consider(&iri_words(n));
                for s in self.labels.get(n).into_iter().flatten() {
                    consider(s);
                }
            }
            Term::Literal(l) => consider(l.value()),
            _ => {}
        }
        score
    }
    fn weight(&self, text: &str) -> f64 {
        let parts = tokens(text);
        if parts.is_empty() {
            return 0.;
        }
        let n = parts
            .iter()
            .filter(|w| self.terms.contains(&canonical(w)))
            .count();
        let mut w = if n == 0 {
            0.
        } else {
            0.55 * n as f64 / parts.len() as f64 + 0.45
        };
        if n > 0 && self.phrase(&parts) {
            w += 0.12
        }
        if self.time
            && parts
                .iter()
                .any(|s| matches!(s.as_str(), "date" | "year" | "time"))
        {
            w += 0.48;
        }
        if self.location
            && parts
                .iter()
                .any(|s| matches!(s.as_str(), "place" | "city" | "location" | "country"))
        {
            w += 0.48;
        }
        w
    }
    // Repeating the same lexical evidence on both edges (e.g. book ->
    // author -> other works) is not evidence for a second requested relation.
    pub fn evidence(&self, p: &NamedNode) -> HashSet<String> {
        if !self.enabled {
            return HashSet::new();
        }
        let mut terms = HashSet::new();
        let mut collect = |label: &str| {
            terms.extend(
                tokens(label)
                    .into_iter()
                    .map(|w| canonical(&w))
                    .filter(|w| self.terms.contains(w)),
            );
        };
        collect(&iri_words(p));
        for label in self.labels.get(p).into_iter().flatten() {
            collect(label);
        }
        terms
    }
    // An uncovered word can be a second relation ("country" in "which
    // country was Mira born in?"). Do not stop at the first edge in that case.
    pub fn covers(&self, root: &Term, predicate: &NamedNode) -> bool {
        let Term::NamedNode(entity) = root else {
            return false;
        };
        let names = self.evidence(entity);
        let relation = self.evidence(predicate);
        !relation.is_subset(&names)
            && self
                .terms
                .iter()
                .all(|w| names.contains(w) || relation.contains(w))
    }

    pub(crate) fn asks_for_date(&self) -> bool {
        self.time && !self.terms.contains("year")
    }
    pub fn compatible_answer(&self, value: &Term) -> bool {
        if !self.enabled {
            return true;
        }
        if self.raw.first().is_some_and(|first| first == "how") {
            return false;
        }
        if self.time || self.terms.contains("year") {
            return self.value(value) > 0.;
        }
        self.value(value) >= 0.
    }

    // A positive boolean cannot be inferred from a mention of one entity.
    // Require explicit endpoints and separate words supporting every relation.
    pub(crate) fn grounded_ask<'b>(
        &self,
        root: &NamedNode,
        end: &Term,
        predicates: impl Iterator<Item = &'b NamedNode>,
    ) -> bool {
        if self.mention(&Term::NamedNode(root.clone())) < 1. || self.mention(end) < 1. {
            return false;
        }
        let mut remaining: HashSet<_> = self.terms.iter().map(|w| canonical(w)).collect();
        let words = |p: &NamedNode| {
            let mut result = tokens(&iri_words(p));
            for s in self.labels.get(p).into_iter().flatten() {
                result.extend(tokens(s));
            }
            result
        };
        let mut remove = |w: String| {
            remaining.remove(&canonical(&canonical(&w)));
        };
        words(root).into_iter().for_each(&mut remove);
        match end {
            Term::NamedNode(n) => words(n).into_iter().for_each(&mut remove),
            Term::Literal(l) => tokens(l.value()).into_iter().for_each(&mut remove),
            _ => return false,
        }
        for p in predicates {
            let mut found = false;
            for word in words(p) {
                found |= remaining.remove(&canonical(&canonical(&word)));
            }
            if !found {
                return false;
            }
        }
        true
    }

    // For navigation, reduce plural agent nouns before matching their
    // verbal form. The baseline planner keeps its original ranking.
    pub(crate) fn role_match(&self, p: &NamedNode) -> f64 {
        if !self.enabled {
            return 0.;
        }
        let weight = |name: &str| {
            let singular = tokens(name)
                .into_iter()
                .map(|t| canonical(&t))
                .collect::<Vec<_>>()
                .join(" ");
            self.weight(&singular)
        };
        self.labels
            .get(p)
            .into_iter()
            .flatten()
            .map(|label| weight(label))
            .fold(weight(&iri_words(p)), f64::max)
    }

    pub fn relation(&self, p: &NamedNode) -> f64 {
        if !self.enabled {
            return 0.;
        }
        self.labels
            .get(p)
            .into_iter()
            .flatten()
            .map(|s| self.weight(s))
            .fold(self.weight(&iri_words(p)), f64::max)
    }
    pub fn value(&self, t: &Term) -> f64 {
        match t {
            Term::Literal(l) => {
                let dt = l.datatype().as_str();
                if self.time || self.terms.contains("year") {
                    if dt.contains("#date")
                        || dt.ends_with("#gYear")
                        || l.value().parse::<u16>().is_ok()
                    {
                        0.06
                    } else {
                        -0.03
                    }
                } else if self.person || self.location {
                    -0.05
                } else {
                    0.
                }
            }
            _ if self.time => -0.06,
            _ => 0.,
        }
    }
}

#[cfg(test)]
mod question_features_tests {
    use super::*;

    #[test]
    fn names_only_matches_whole_named_endpoints_without_inferring_grammar() {
        let city = NamedNode::new("urn:opaque").unwrap();
        let facts = [Statement {
            subject: city.clone().into(),
            predicate: rdfs::LABEL.into_owned(),
            object: oxrdf::Literal::new_simple_literal("Salt Lake City").into(),
        }];
        let q = "How many writers were born in SALT Lake City?";
        let names = Language::exact_names(q, &facts, &[]);
        let entity = Term::from(city.clone());
        assert_eq!(names.mention(&entity), 1.);
        assert_eq!(Language::disabled().mention(&entity), 0.);
        assert_eq!(
            Language::exact_names("Salt Lake", &facts, &[]).mention(&entity),
            0.
        );
        assert_eq!(
            Language::exact_names("Salt Lake Cityscape", &facts, &[]).mention(&entity),
            0.
        );
        let writer = NamedNode::new("urn:author").unwrap();
        assert_eq!(names.relation(&writer), 0.);
        assert_eq!(names.role_match(&writer), 0.);
        assert!(names.form == Form::Select && !names.plural && !names.enabled);
    }
}
