//! Deterministic English surface forms. Templates are ontology data, never code.
use super::*;
use percent_encoding::percent_decode_str;

pub(super) const TEMPLATE: NamedNodeRef<'static> =
    NamedNodeRef::new_unchecked("urn:s3graph:vector:template");

pub(super) struct Template(Vec<Part>);
enum Part {
    Text(String),
    Subject,
    Object,
    Sibling(NamedNode),
}

impl Template {
    pub(super) fn parse(value: &Term) -> Result<Self> {
        let Term::Literal(value) = value else {
            bail!("vec:template must be a string")
        };
        ensure!(
            value.datatype() == oxrdf::vocab::xsd::STRING,
            "vec:template requires an untagged string"
        );
        let mut rest = value.value().trim();
        ensure!(
            !rest.chars().any(char::is_control),
            "control character in vec:template"
        );
        let mut parts = vec![];
        while let Some((before, tail)) = rest.split_once('{') {
            ensure!(!before.contains('}'), "unmatched brace in vec:template");
            if !before.is_empty() {
                parts.push(Part::Text(before.into()));
            }
            let (name, next) = tail
                .split_once('}')
                .context("unclosed vec:template variable")?;
            parts.push(match name {
                "subject" => Part::Subject,
                "object" => Part::Object,
                _ => {
                    let iri = name
                        .strip_prefix('<')
                        .and_then(|s| s.strip_suffix('>'))
                        .context("unknown vec:template variable")?;
                    Part::Sibling(NamedNode::new(iri)?)
                }
            });
            rest = next;
        }
        ensure!(!rest.contains('}'), "unmatched brace in vec:template");
        if !rest.is_empty() {
            parts.push(Part::Text(rest.into()));
        }
        ensure!(
            parts.iter().any(|p| matches!(p, Part::Object))
                && parts
                    .iter()
                    .any(|p| matches!(p, Part::Subject | Part::Sibling(_))),
            "vec:template requires an object and a subject or sibling"
        );
        Ok(Self(parts))
    }

    pub(super) fn render(
        &self,
        mut subject: impl FnMut() -> String,
        object: &str,
        mut sibling: impl FnMut(&NamedNode) -> Option<String>,
    ) -> Option<String> {
        let mut s = String::new();
        for part in &self.0 {
            match part {
                Part::Text(t) => s.push_str(t),
                Part::Subject => s.push_str(&subject()),
                Part::Object => s.push_str(object),
                Part::Sibling(p) => s.push_str(&sibling(p)?),
            }
        }
        Some(sentence(s))
    }
}

/// Split the final IRI component, retaining initialisms such as HTTP and
/// preserving the original IRI when the local part has no usable words.
pub(crate) fn words(iri: &NamedNode) -> String {
    // Split the validated IRI before decoding. A colon in an HTTP path
    // belongs to the title. Only opaque URNs use ':' as a namespace boundary.
    let parsed = oxiri::Iri::parse_unchecked(iri.as_str());
    let tail = if let Some(fragment) = parsed.fragment() {
        fragment
    } else if let Some((_, tail)) = parsed.path().rsplit_once('/') {
        tail
    } else if parsed.scheme().eq_ignore_ascii_case("urn") {
        parsed.path().rsplit(':').next().unwrap()
    } else {
        parsed.path()
    };
    component_words(iri, tail)
}

pub(super) fn component_words(iri: &NamedNode, tail: &str) -> String {
    let decoded = percent_decode_str(tail).decode_utf8();
    let Ok(decoded) = decoded else {
        return iri.to_string();
    };
    if !decoded.chars().any(char::is_alphabetic) {
        return iri.to_string();
    }
    let mut chars = decoded.chars().peekable();
    let mut previous = ' ';
    let mut result = String::new();
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() {
            if !result.is_empty()
                && (!previous.is_alphanumeric()
                    || (c.is_uppercase()
                        && (previous.is_lowercase()
                            || previous.is_numeric()
                            || chars.peek().is_some_and(|n| n.is_lowercase()))))
            {
                result.push(' ');
            }
            result.push(c);
        }
        previous = c;
    }
    result
}

pub(super) fn common(name: &str) -> String {
    name.split_whitespace()
        .map(|s| {
            if s.chars().any(char::is_lowercase) {
                s.to_lowercase()
            } else {
                s.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn sentence(mut text: String) -> String {
    if !text.ends_with(['.', '!', '?']) {
        text.push('.');
    }
    text
}

pub(super) fn typed(name: &str, class: &str) -> String {
    let class = common(class);
    let article = if class.starts_with(['a', 'e', 'i', 'o', 'u']) {
        "an"
    } else {
        "a"
    };
    sentence(format!("{name} is {article} {class}"))
}

pub(super) fn relation(subject: &str, predicate: &str, object: &str) -> String {
    let p = common(predicate);
    if verbal(&p) {
        sentence(format!("{subject} {p} {object}"))
    } else {
        sentence(format!("{subject}'s {p} is {object}"))
    }
}

pub(super) fn verbal(p: &str) -> bool {
    let first = p.split_whitespace().next().unwrap_or_default();
    let last = p.split_whitespace().next_back().unwrap_or_default();
    // Use verbal labels directly. For a noun, keep the direction explicit.
    matches!(first, "is" | "are" | "was" | "has" | "had" | "can" | "does")
        || (first != last
            && matches!(
                last,
                "by" | "for" | "from" | "in" | "on" | "to" | "with" | "at"
            ))
}

/// A narrow English annotation convention. Both participants must be
/// identified by the schema. Never substitute in arbitrary prose, e.g.
/// "A building may be near a school" must not become an asserted fact.
pub(super) struct Frame<'a> {
    pub class: &'a Term,
    pub actor: &'a NamedNode,
    pub phrase: String,
}

fn clause(text: &str) -> Option<(String, String, String)> {
    let lower = text.trim().strip_suffix('.')?.to_lowercase();
    let words: Vec<_> = lower.split_whitespace().collect();
    if !words.iter().all(|s| s.chars().all(char::is_alphabetic)) {
        return None;
    }
    let articles = words
        .iter()
        .enumerate()
        .filter_map(|(i, &w)| matches!(w, "a" | "an" | "the").then_some(i))
        .collect::<Vec<_>>();
    let [0, split] = articles[..] else {
        return None;
    };
    if split < 3 || split + 1 == words.len() {
        return None;
    }
    // Only a single class noun followed by a short verb phrase.
    let phrase = &words[2..split];
    if phrase.len() > 3
        || phrase.iter().any(|&w| {
            matches!(
                w,
                "not"
                    | "never"
                    | "may"
                    | "might"
                    | "can"
                    | "could"
                    | "would"
                    | "should"
                    | "must"
                    | "or"
                    | "and"
            )
        })
    {
        return None;
    }
    Some((
        words[1].to_owned(),
        phrase.join(" "),
        words[split + 1..].join(" "),
    ))
}

pub(super) fn frames(schema: &[Statement]) -> HashMap<&NamedNode, Frame<'_>> {
    use oxrdf::vocab::rdfs;
    let mut labels = HashMap::<&Term, Vec<&str>>::new();
    let mut domains = HashMap::<&Term, Vec<&Term>>::new();
    let mut ranges = HashMap::<&Term, Vec<&Term>>::new();
    let mut comments = HashMap::<&Term, Vec<&str>>::new();
    for t in schema {
        match t.predicate.as_ref() {
            rdfs::DOMAIN => domains.entry(&t.object).or_default().push(&t.subject),
            rdfs::RANGE => ranges.entry(&t.subject).or_default().push(&t.object),
            rdfs::LABEL | rdfs::COMMENT => {
                let Term::Literal(l) = &t.object else {
                    continue;
                };
                match l.language() {
                    Some(lang) if lang.split('-').next() == Some("en") => (),
                    None if l.datatype() == oxrdf::vocab::xsd::STRING => (),
                    _ => continue,
                }
                let map = if t.predicate.as_ref() == rdfs::LABEL {
                    &mut labels
                } else {
                    &mut comments
                };
                map.entry(&t.subject).or_default().push(l.value());
            }
            _ => (),
        }
    }
    let named = |term: &Term, name: &str| {
        labels
            .get(term)
            .is_some_and(|names| names.len() == 1 && names[0].to_lowercase() == name)
    };
    let mut unique = HashMap::new();
    for (class, props) in domains {
        let Some([text]) = comments.get(class).map(Vec::as_slice) else {
            continue;
        };
        let Some((who, phrase, what)) = clause(text) else {
            continue;
        };
        let mut actors = props
            .iter()
            .filter(|&&p| matches!(ranges.get(p).map(Vec::as_slice),Some([r]) if named(r,&who)));
        let mut targets = props.iter().filter(|&&p| named(p, &what));
        let (Some(Term::NamedNode(actor)), Some(Term::NamedNode(target))) =
            (actors.next().copied(), targets.next().copied())
        else {
            continue;
        };
        if actors.next().is_some() || targets.next().is_some() || actor == target {
            continue;
        }
        unique
            .entry(target)
            .and_modify(|f| *f = None)
            .or_insert(Some(Frame {
                class,
                actor,
                phrase,
            }));
    }
    unique
        .into_iter()
        .filter_map(|(p, f)| Some((p, f?)))
        .collect()
}

#[cfg(test)]
mod iri_tests {
    use super::*;

    #[test]
    fn split_structural_components_before_percent_decoding() -> Result<()> {
        for (iri, expected) in [
            (
                "https://example.org:9443/books/Chapterhouse:_Dune?lang=sr:en",
                "Chapterhouse Dune",
            ),
            (
                "http://example.org/Chapterhouse%3A%20Dune",
                "Chapterhouse Dune",
            ),
            ("http://example.org/caf%C3%A9%2FBar?q=/bad", "café Bar"),
            ("https://example.org/p#Title:Part", "Title Part"),
            ("urn:example:HTTPClient", "HTTP Client"),
            ("urn:books:works/Title:Part", "Title Part"),
        ] {
            assert_eq!(words(&NamedNode::new(iri)?), expected);
        }
        Ok(())
    }
}
