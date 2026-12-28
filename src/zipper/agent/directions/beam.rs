//! A bounded frontier for continuations of observed edges. The ordinary
//! scheduler still handles roots and unused reads after the beam drains.
use super::*;

pub(super) struct Beam {
    width: usize,
    depth: usize,
    layer: Vec<Move>,
    active: Option<(usize, NamedNode)>,
}

impl SemanticZipper<'_> {
    /// Keep competing continuations across foci. Each gets a predicate page
    /// before a second page can monopolize the remaining exploration budget.
    pub fn with_path_beam(mut self, width: usize) -> Result<Self> {
        let d = self
            .agent
            .as_mut()
            .and_then(|a| a.directions.as_mut())
            .context("path beam needs predicate traversal")?;
        ensure!(
            !self.begun
                && !d.pages_only
                && d.beam.is_none()
                && (2..=self.budget.beam.min(16)).contains(&width),
            "invalid path beam"
        );
        d.beam = Some(Beam {
            width,
            depth: 1,
            layer: vec![],
            active: None,
        });
        Ok(self)
    }
}

impl Beam {
    pub(super) fn waiting(&self) -> bool {
        self.active.is_some() || !self.layer.is_empty()
    }
    fn select(&mut self, z: &mut SemanticZipper<'_>, seen: &HashSet<(usize, NamedNode)>) {
        let depth = self.depth;
        let mut next = vec![];
        z.frontier.retain(|a| {
            if a.path.trail.len() != depth {
                return true;
            }
            if !seen.contains(&(a.key.source, a.key.focus.clone())) {
                let mut candidate = a.clone();
                if let Some(policy) = &z.learned {
                    candidate.utility += policy.question.adjustment(&a.path.steps(), true);
                }
                next.push(candidate);
            }
            false
        });
        if next.is_empty() {
            return;
        }
        next.sort_by(|a, b| b.utility.total_cmp(&a.utility));
        // Cover distinct parent relations first, then fill spare slots.
        let mut parents = HashSet::new();
        let mut nodes = HashSet::new();
        for diverse in [true, false] {
            for a in &next {
                let id = (a.key.source, &a.key.focus);
                let edge = a.path.trail.last().unwrap();
                let parent = (&a.path.root, &edge.statement.predicate, edge.inverse);
                if nodes.contains(&id) || (diverse && !parents.insert(parent)) {
                    continue;
                }
                nodes.insert(id);
                self.layer.push(a.clone());
                if self.layer.len() == self.width {
                    break;
                }
            }
            if self.layer.len() == self.width {
                break;
            }
        }
        self.layer.reverse();
        self.depth += 1;
    }
}

impl Directions<'_> {
    pub(super) fn beam_step(
        &mut self,
        z: &mut SemanticZipper<'_>,
        deadline: Instant,
    ) -> Result<bool> {
        let Some(beam) = &mut self.beam else {
            return Ok(false);
        };
        if let Some((source, focus)) = &beam.active {
            let best = self
                .ready
                .iter()
                .enumerate()
                .filter(|(_, b)| b.action.key.source == *source && b.action.key.focus == *focus)
                .max_by(|(i, a), (j, b)| {
                    a.action
                        .utility
                        .total_cmp(&b.action.utility)
                        .then_with(|| j.cmp(i))
                })
                .map(|(i, _)| i);
            if let Some(i) = best {
                self.read_page(z, i, deadline)?;
                self.stats.beam_pages += 1;
                self.beam.as_mut().unwrap().active = None;
                return Ok(true);
            }
            beam.active = None;
        }
        if beam.layer.is_empty() && beam.depth < z.budget.max_depth {
            beam.select(z, &self.seen);
            if !beam.layer.is_empty() {
                self.stats.beam_layers += 1;
                self.stats.beam_peak = self.stats.beam_peak.max(beam.layer.len());
            }
        }
        while let Some(origin) = beam.layer.last() {
            let id = (origin.key.source, origin.key.focus.clone());
            if self.seen.contains(&id) {
                beam.layer.pop();
                continue;
            }
            let action = origin.clone();
            self.begin(z, action)?;
            let beam = self.beam.as_mut().unwrap();
            beam.layer.pop();
            beam.active = Some(id);
            self.stats.beam_foci += 1;
            return Ok(true);
        }
        Ok(false)
    }
}
