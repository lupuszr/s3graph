//! Optional transformations of the full question for the embedding provider.
//! Do not rewrite the text used for RDF linking, family selection or masking.
use anyhow::{Result, ensure};
use std::borrow::Cow;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, clap::ValueEnum)]
pub enum QueryNormalization {
    /// Use the exact question, including case and punctuation.
    #[default]
    None,
    /// Remove terminal question marks, preserving case and internal punctuation.
    StripQuestionMark,
    /// Unicode lowercase, preserving punctuation.
    Lowercase,
    /// Remove terminal question marks and lowercase the result.
    Both,
}

impl QueryNormalization {
    /// The exact key for the full question in a precomputed vector provider.
    pub fn prepare(self, text: &str) -> Result<Cow<'_, str>> {
        let mut input = text;
        if matches!(self, Self::StripQuestionMark | Self::Both) {
            let end = text.trim_end();
            let stripped = end.trim_end_matches(['?', '？', '؟']);
            if stripped.len() != end.len() {
                input = stripped.trim_end();
            }
        }
        ensure!(
            !input.trim().is_empty(),
            "empty question after normalization"
        );
        if matches!(self, Self::Lowercase | Self::Both) {
            Ok(Cow::Owned(input.to_lowercase()))
        } else {
            Ok(Cow::Borrowed(input))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::QueryNormalization::*;

    #[test]
    fn preserve_names_and_nonterminal_punctuation() {
        let q = "  Čija je ‘A?B’ – ПЕРА ??  ";
        assert_eq!(None.prepare(q).unwrap(), q);
        assert_eq!(Lowercase.prepare(q).unwrap(), "  čija je ‘a?b’ – пера ??  ");
        assert_eq!(
            StripQuestionMark.prepare(q).unwrap(),
            "  Čija je ‘A?B’ – ПЕРА"
        );
        assert_eq!(Both.prepare(q).unwrap(), "  čija je ‘a?b’ – пера");
        assert_eq!(StripQuestionMark.prepare("AC/DC?! ").unwrap(), "AC/DC?! ");
        assert_eq!(Both.prepare("Čiji？").unwrap(), "čiji");
        assert_eq!(Both.prepare("أين؟").unwrap(), "أين");
        assert!(Both.prepare(" ?？ ").is_err());
        assert!(Lowercase.prepare(" ").is_err());
    }
}
