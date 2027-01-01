//! Physical planning for connected, single-scope SELECT BGPs.
use crate::reader::Reader;
use anyhow::{Result, ensure};
use serde::Serialize;
#[cfg(feature = "lateral")]
pub(crate) mod cost;
#[cfg(feature = "lateral")]
mod graph;
pub(crate) mod iri_filter;
#[cfg(feature = "lateral")]
mod lower;
pub(crate) mod paths;
#[cfg(feature = "lateral")]
mod search;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, clap::ValueEnum)]
pub enum Planner {
    /// Honor the reader's adaptive_joins policy.
    #[value(skip)]
    Legacy,
    Adaptive,
    #[cfg_attr(not(feature = "lateral"), default)]
    Stock,
    /// Plan connected SELECT joins, falling back to the reader policy.
    #[cfg_attr(feature = "lateral", default)]
    Hypergraph,
    /// Diagnostic controls. These are available in the LUBM runner.
    #[value(hide = true)]
    HypergraphBase,
    #[value(hide = true)]
    HypergraphStats,
    #[value(hide = true)]
    HypergraphSwitch,
    #[value(hide = true)]
    PosEstimate,
    #[value(hide = true)]
    Fixed,
    #[value(hide = true)]
    Greedy,
    #[value(hide = true)]
    LeftDp,
    #[value(hide = true)]
    AdaptiveReordered,
}

impl Planner {
    pub fn name(self) -> &'static str {
        match self {
            Self::Legacy => "legacy",
            Self::Adaptive => "adaptive",
            Self::Stock => "stock",
            Self::Hypergraph => "hypergraph",
            Self::HypergraphBase => "hg-base",
            Self::HypergraphStats => "hg-stats",
            Self::HypergraphSwitch => "hg-switch",
            Self::PosEstimate => "pos-estimate",
            Self::Fixed => "fixed",
            Self::Greedy => "greedy",
            Self::LeftDp => "left-dp",
            Self::AdaptiveReordered => "adaptive-reordered",
        }
    }
}

/// Preorder diagnostics for a selected physical plan. No RDF values or names.
#[derive(Clone, Debug, Serialize)]
pub struct Estimate {
    pub operator: &'static str,
    pub patterns: u32,
    pub variables: u64,
    pub rows: f64,
    pub peak_bytes: u64,
    pub ranges: u64,
    pub bytes: u64,
}

#[derive(Clone, Default, Debug, Serialize)]
pub struct Planning {
    pub planner_requested: &'static str,
    pub planner_used: &'static str,
    pub executor_used: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback_reason: Option<&'static str>,
    /// All joins on this plan share one section dictionary.
    pub local_ids: bool,
    /// Join bindings use query-local translations from multiple dictionaries.
    pub translated_ids: bool,
    pub translation_hashes: u64,
    pub translation_hits: u64,
    pub translation_terms: u64,
    pub translation_checks: u64,
    pub translation_spills: u64,
    pub plan_ns: u64,
    pub search_ns: u64,
    pub candidates: u32,
    pub states: usize,
    pub search_mode: &'static str,
    pub plan_id: String,
    pub unprofiled_leaves: u32,
    pub value_hits: u32,
    pub cycle_edges: u32,
    pub cycle_prefetches: u32,
    pub join_checks: u32,
    pub hash_to_probe: u32,
    pub probe_to_hash: u32,
    #[cfg(feature = "lateral")]
    #[serde(skip)]
    pub(crate) thresholds: std::collections::VecDeque<(bool, usize)>,
    pub est_rows: u64,
    pub est_peak_bytes: u64,
    pub est_gets: u64,
    pub est_bytes: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub estimates: Vec<Estimate>,
}

impl Reader {
    /// Build an untimed diagnostic plan for a plain SELECT BGP on this snapshot.
    /// Returns None if the selected physical planner would delegate the query.
    /// No RDF data is read. The search counters are included in reader metrics.
    #[cfg(feature = "lateral")]
    pub fn explain_bgp(
        &self,
        query: &spargebra::Query,
    ) -> Result<Option<sparopt::algebra::GraphPattern>> {
        ensure!(
            matches!(
                self.planner,
                Planner::PosEstimate
                    | Planner::Fixed
                    | Planner::Greedy
                    | Planner::LeftDp
                    | Planner::Hypergraph
                    | Planner::HypergraphBase
                    | Planner::HypergraphStats
                    | Planner::HypergraphSwitch
            ),
            "select a physical BGP planner before requesting a plan"
        );
        prepare(self, query, true)
    }

    /// Set the BGP policy for subsequent reads on this snapshot.
    pub fn set_planner(&mut self, planner: Planner) -> Result<()> {
        ensure!(
            cfg!(feature = "lateral") || matches!(planner, Planner::Legacy | Planner::Stock),
            "the requested planner requires the lateral feature"
        );
        self.planner = planner;
        Ok(())
    }
}

#[cfg(feature = "lateral")]
pub(crate) use lower::prepare;

pub(crate) mod vector;
pub use vector::{
    VectorMetrics, VectorPlanning,
    answer::{AnswerPlan, AnswerStrategy},
};
