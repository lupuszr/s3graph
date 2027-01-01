//! Immutable RDF segments, verified byte ranges and native SPARQL evaluation.
#![forbid(unsafe_code)]
#[cfg(feature = "lateral")]
mod adaptive;
mod cardinality;
pub mod catalog;
pub mod compact;
pub mod dict;
pub mod format;
mod frames;
pub mod inspect;
mod memory;
pub mod pack;
pub mod planner;
pub mod policy;
pub mod predicates;
pub mod prepare;
mod prune;
pub mod qsrag;
pub mod query;
pub mod reader;
mod routing;
pub mod s3;
pub mod store;
pub mod tx;
pub mod writer;
pub mod zipper;

// Ship the extensions in this crate. A dependency's [patch] table is ignored
// by Cargo when the parent application builds its own dependency graph.
#[doc(hidden)]
#[allow(
    clippy::collapsible_if,
    clippy::type_complexity,
    clippy::too_many_arguments
)]
#[path = "../vendor/spargebra-zero-copy-stream/src/parser.rs"]
pub mod insert_parser;
#[allow(
    clippy::collapsible_if,
    clippy::type_complexity,
    clippy::too_many_arguments
)]
#[path = "../vendor/spareval-planner/src/lib.rs"]
pub mod spareval;

#[cfg(test)]
extern crate self as s3graph;
