//! Independent planner and writer controls. Only the ablation build reads
//! a process-wide mask. Loading and querying must use the same mask.
#[repr(u8)]
pub(crate) enum Strategy {
    #[cfg(feature = "lateral")]
    AnonymousNodes = b'a',
    CompactStatistics = b'b',
    #[cfg(feature = "lateral")]
    EstimateUnknown = b'c',
    #[cfg(feature = "lateral")]
    BatchPath = b'd',
}

impl Strategy {
    pub(crate) fn enabled(self) -> bool {
        #[cfg(feature = "bench-paths")]
        {
            static MASK: std::sync::OnceLock<String> = std::sync::OnceLock::new();
            MASK.get_or_init(|| {
                std::env::var("S3GRAPH_BENCH_PATHS").unwrap_or_else(|_| "abcd".to_owned())
            })
            .as_bytes()
            .contains(&(self as u8))
        }
        #[cfg(not(feature = "bench-paths"))]
        {
            match self {
                Self::CompactStatistics => cfg!(feature = "compact-path-stats"),
                #[cfg(feature = "lateral")]
                Self::AnonymousNodes | Self::EstimateUnknown | Self::BatchPath => true,
            }
        }
    }
}

/// SPARQL blank node labels in a single BGP are existential variables.
/// Give them fresh names only inside the physical plan. The original
/// projection (including SELECT *) and every other scope stay untouched.
#[cfg(feature = "lateral")]
pub(super) fn normalize(q: &spargebra::Query) -> Option<spargebra::Query> {
    use oxrdf::Variable;
    use spargebra::{
        Query,
        algebra::GraphPattern as G,
        term::{NamedNodePattern as N, TermPattern as T},
    };
    use std::collections::{HashMap, HashSet};
    let Query::Select {
        pattern: G::Project { inner, variables },
        dataset: None,
        ..
    } = q
    else {
        return None;
    };
    let inner = match inner.as_ref() {
        G::Graph {
            name: N::NamedNode(_),
            inner,
        } => inner.as_ref(),
        g => g,
    };
    let G::Bgp { patterns } = inner else {
        return None;
    };
    if !(2..=32).contains(&patterns.len())
        || !patterns
            .iter()
            .any(|p| matches!(p.subject, T::BlankNode(_)) || matches!(p.object, T::BlankNode(_)))
    {
        return None;
    }
    let mut taken: HashSet<_> = variables.iter().map(Variable::as_str).collect();
    for p in patterns {
        if matches!(&p.predicate, N::Variable(_)) {
            return None;
        }
        for term in [&p.subject, &p.object] {
            if let T::Variable(v) = term {
                taken.insert(v.as_str());
            }
        }
    }
    let mut lowered = q.clone();
    let Query::Select {
        pattern: G::Project { inner, .. },
        ..
    } = &mut lowered
    else {
        unreachable!()
    };
    let body = match inner.as_mut() {
        G::Graph { inner, .. } => inner.as_mut(),
        g => g,
    };
    let G::Bgp { patterns } = body else {
        unreachable!()
    };
    let mut names = HashMap::new();
    let mut seq = 0;
    for p in patterns {
        for term in [&mut p.subject, &mut p.object] {
            if let T::BlankNode(label) = term {
                let v = names.entry(label.clone()).or_insert_with(|| {
                    loop {
                        seq += 1;
                        let name = format!("__sg_path_{seq}");
                        if !taken.contains(name.as_str()) {
                            break Variable::new_unchecked(name);
                        }
                    }
                });
                *term = T::Variable(v.clone());
            }
        }
    }
    Some(lowered)
}
