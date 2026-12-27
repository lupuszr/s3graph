use super::*;
use oxrdf::vocab::rdfs;

/// Only the anchor is filtered. Labels remain available as context for facts.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, clap::ValueEnum)]
pub enum Candidates {
    /// Use grounding only when explicitly enabled on this projection.
    #[default]
    Configured,
    All,
    /// Restrict the inferred family by unambiguous linked entities.
    Entities,
    /// Add ontology and path evidence without linking entities.
    Ontology,
    /// Link entities, verify RDF paths and use ontology evidence.
    Grounded,
    /// Control for masked search. Match predicate roles with the original question.
    Matching,
    /// Control for masked search. Only replace names in the ontology query.
    MaskOnly,
    /// Match predicate roles with a separate, type-masked ontology query.
    Masked,
    Relations,
    Labels,
    /// Infer an anchor family from English or Serbian question forms.
    Auto,
}

impl Candidates {
    pub(super) fn accepts(self, fact: &Statement) -> bool {
        match self {
            Self::All => true,
            Self::Labels => fact.predicate == rdfs::LABEL,
            Self::Relations => fact.predicate != rdfs::LABEL,
            Self::Auto
            | Self::Configured
            | Self::Entities
            | Self::Ontology
            | Self::Grounded
            | Self::Matching
            | Self::Masked
            | Self::MaskOnly => {
                unreachable!("resolve the question before ranking")
            }
        }
    }

    pub(super) fn resolve(self, text: &str, facts: &[Statement]) -> Self {
        if self != Self::Auto {
            return self;
        }
        let inferred = infer(text);
        if inferred != Self::All && facts.iter().any(|f| inferred.accepts(f)) {
            inferred
        } else {
            Self::All
        }
    }
}

// Use the opening words, not arbitrary keywords inside a title or entity.
// Bare descriptions and ambiguous identity questions keep every candidate.
fn infer(text: &str) -> Candidates {
    use Candidates::*;
    let lower = text.to_lowercase();
    let words: Vec<_> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();
    match words.as_slice() {
        [
            "what" | "which",
            "is" | "are",
            "the",
            "name" | "label" | "names" | "labels",
            ..,
        ]
        | ["what" | "which", "name" | "label", ..]
        | ["what", "is" | "are", .., "called" | "named"]
        | [
            "kako" | "како",
            "se" | "се",
            "zove" | "zovu" | "зове" | "зову",
            ..,
        ]
        | [
            "koji" | "koje" | "који" | "које",
            "je" | "је",
            "naziv" | "ime" | "назив" | "име",
            ..,
        ] => Labels,
        ["who" | "what", "is" | "was" | "are" | "were", next, ..]
            if !matches!(*next, "the" | "a" | "an") =>
        {
            All
        }
        ["ko" | "šta" | "sta" | "ко" | "шта", "je" | "је", _] => All,
        [
            "who" | "what" | "where" | "which" | "when" | "how" | "whose" | "ko" | "šta" | "sta"
            | "gde" | "kada" | "kako" | "koji" | "koja" | "koje" | "kojem" | "kome" | "ко" | "шта"
            | "где" | "када" | "како" | "који" | "која" | "које" | "којем" | "коме",
            _,
            ..,
        ]
        | ["s" | "sa" | "с" | "са", "kim" | "ким", ..]
        | [
            "u" | "na" | "у" | "на",
            "kojoj" | "kojem" | "kom" | "којој" | "којем" | "ком",
            ..,
        ]
        | ["in" | "at" | "by", "which" | "what" | "whom", ..] => Relations,
        _ => All,
    }
}

#[cfg(test)]
mod tests {
    use super::{Candidates::*, infer};
    #[test]
    fn question_forms() {
        assert_eq!(infer("Who wrote The Name of the Rose?"), Relations);
        assert_eq!(infer("Koje je ime autora?"), Labels);
        assert_eq!(infer("Како се зове аутор?"), Labels);
        assert_eq!(infer("What is this place called?"), Labels);
        assert_eq!(infer("Where is this place?"), Relations);
        assert_eq!(infer("Who is Ana?"), All);
        assert_eq!(infer("Pera went to work."), All);
        assert_eq!(infer("Dónde nació Ana?"), All);
    }
}
