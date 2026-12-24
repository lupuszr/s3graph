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
        let mut parser_state = ParserState::new(
            self.base_iri,
            self.prefixes,
            self.custom_aggregate_functions,
        );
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

pub(super) enum Step<'a> {
    Graph(NamedNode),
    Close,
    Dot,
    Row([InsertTerm<'a>; 3]),
    Subject(Vec<oxrdf::Triple>),
}

/// Incrementally fold INSERT DATA at complete subject boundaries. Retain the
/// unconsumed tail and prepend it to the next chunk. As with fold_insert_data,
/// callbacks are speculative until finish succeeds.
#[derive(Default)]
pub struct InsertStream {
    state: Option<ParserState>,
    graph: Option<NamedNode>,
    after_graph: bool,
    closed: bool,
}

impl InsertStream {
    /// Returns bytes consumed, or None if the complete grammar is required.
    /// A zero-length prefix can mean an incomplete statement.
    pub fn consume<'a, E>(
        &mut self,
        mut input: &'a str,
        mut push: impl FnMut(Option<&NamedNode>, [InsertTerm<'a>; 3]) -> Result<(), E>,
    ) -> Result<Option<usize>, E> {
        #[cfg(feature = "standard-unicode-escaping")]
        if super::needs_unescape_unicode_codepoints(input) {
            return Ok(None);
        }
        let len = input.len();
        if self.state.is_none() {
            let mut state = ParserState::new(None, Default::default(), Default::default());
            let Ok(n) = parser::InsertStart(input, &mut state) else {
                return Ok(Some(0));
            };
            self.state = Some(state);
            input = &input[n..];
        }
        let state = self.state.as_mut().unwrap();
        while !self.closed && !input.is_empty() {
            let Ok((n, step)) = parser::InsertStep(input, state) else {
                break;
            };
            match step {
                Step::Row(terms) => {
                    self.after_graph = false;
                    push(self.graph.as_ref(), terms)?;
                }
                Step::Subject(triples) => {
                    self.after_graph = false;
                    for t in triples {
                        push(
                            self.graph.as_ref(),
                            [
                                InsertTerm::Parsed(t.subject.into()),
                                InsertTerm::Parsed(t.predicate.into()),
                                InsertTerm::Parsed(t.object),
                            ],
                        )?;
                    }
                }
                Step::Graph(g) if self.graph.is_none() => {
                    self.after_graph = false;
                    self.graph = Some(g);
                }
                Step::Close => {
                    self.after_graph = self.graph.take().is_some();
                    self.closed = !self.after_graph;
                }
                Step::Dot if self.after_graph => self.after_graph = false,
                _ => return Ok(None),
            }
            input = &input[n..];
        }
        Ok(Some(len - input.len()))
    }

    /// Validate the suffix only after the HTTP body has reached EOF.
    pub fn finish(mut self, suffix: &str) -> bool {
        self.closed
            && self
                .state
                .as_mut()
                .is_some_and(|s| parser::InsertEnd(suffix, s).is_ok())
    }
}
