//! Immutable RDF segments, verified byte ranges and native SPARQL evaluation.
#![forbid(unsafe_code)]
pub mod compact;
pub mod dict;
pub mod format;
mod frames;
pub mod inspect;
pub mod pack;
pub mod predicates;
pub mod prepare;
pub mod query;
pub mod reader;
pub mod s3;
pub mod store;
pub mod writer;
