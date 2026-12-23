//! Local extension to the spargebra 0.4.9 grammar. See STREAMING.md.
use super::{ParserState, SparqlParser, parser};
use oxrdf::{NamedNode, Term};

/// One term delivered by the INSERT DATA grammar.
#[derive(Debug)]
pub enum InsertTerm<'input> {
    /// The complete, canonical N-Triples spelling, including delimiters.
    Verbatim(&'input str),
    /// A term requiring resolution, normalization or blank-node scoping.
    Parsed(Term),
}

impl SparqlParser {
    /// Fold one INSERT DATA request into private state without collecting quads.
    /// A graph is borrowed for the call only. Verbatim terms can outlive the
    /// callback but never the input. The callback must not publish effects:
    /// its prefix may belong to an incomplete or compound request.
    ///
    /// Returns Some only after EOF. On None discard the private state and parse
    /// the complete request with parse_update for normal semantics/diagnostics.
    /// The first sink error aborts the fold and is returned unchanged.
    pub fn fold_insert_data<'input, T, E>(
        self,
        input: &'input str,
        mut state: T,
        mut push: impl FnMut(&mut T, Option<&NamedNode>, [InsertTerm<'input>; 3]) -> Result<(), E>,
    ) -> Result<Option<T>, E> {
        #[cfg(feature = "standard-unicode-escaping")]
        if super::needs_unescape_unicode_codepoints(input) {
            return Ok(None);
        }
        let mut parser_state =
            ParserState::new(self.base_iri, self.prefixes, self.custom_aggregate_functions);
        let mut error = None;
        let complete = parser::StreamInsert(input, &mut parser_state, &mut |graph, row| {
            if error.is_none() {
                error = push(&mut state, graph, row).err();
            }
            error.is_none()
        });
        if let Some(e) = error {
            return Err(e);
        }
        Ok(matches!(complete, Ok(true)).then_some(state))
    }
}
