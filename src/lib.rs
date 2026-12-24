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
pub mod predicates;
pub mod prepare;
mod prune;
pub mod query;
pub mod reader;
mod routing;
pub mod s3;
pub mod store;
pub mod tx;
pub mod writer;

#[cfg(test)]
extern crate self as s3graph;
