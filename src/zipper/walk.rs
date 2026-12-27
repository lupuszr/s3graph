//! Manual traversal on one explicit, pinned source. Pages are caller-owned.
use super::*;

struct Position {
    node: NamedNode,
    follow: Option<(NamedNode, bool, usize)>,
}

/// A branchable view of a named graph. The focus is a named node.
/// Follow a predicate, enter any named result, then return to the parent.
pub struct GraphCursor<'a> {
    source: Source<'a>,
    budget: SearchBudget,
    cost: Cost,
    position: Position,
    parents: Vec<Position>,
}
impl<'a> GraphCursor<'a> {
    pub fn new(source: Source<'a>, node: NamedNode, budget: SearchBudget) -> Result<Self> {
        ensure!((1..=4096).contains(&budget.fanout), "invalid page size");
        Ok(Self {
            source,
            budget,
            cost: Cost::default(),
            position: Position { node, follow: None },
            parents: vec![],
        })
    }
    pub fn node(&self) -> &NamedNode {
        &self.position.node
    }
    pub fn cost(&self) -> Cost {
        self.cost
    }
    /// Reset the path. Costs are cumulative until this cursor is dropped.
    pub fn focus(&mut self, node: NamedNode) {
        self.parents.clear();
        self.position = Position { node, follow: None };
    }
    pub fn grant_probes(&mut self, additional: usize) -> Result<()> {
        self.budget.max_probes = self
            .budget
            .max_probes
            .checked_add(additional)
            .context("probe budget overflow")?;
        Ok(())
    }
    fn start(&mut self, time: Duration) -> Result<Instant> {
        ensure!(!time.is_zero(), Stop::Time);
        ensure!(self.cost.probes < self.budget.max_probes, Stop::Probes);
        self.cost.probes += 1;
        Instant::now()
            .checked_add(time)
            .context("time budget overflow")
    }
    fn predicates(&mut self, inverse: bool, time: Duration) -> Result<Vec<NamedNode>> {
        let end = self.start(time)?;
        self.source.predicates(
            &self.position.node,
            inverse,
            end,
            &self.budget,
            &mut self.cost,
        )
    }
    pub fn outgoing_predicates(&mut self, time: Duration) -> Result<Vec<NamedNode>> {
        self.predicates(false, time)
    }
    pub fn incoming_predicates(&mut self, time: Duration) -> Result<Vec<NamedNode>> {
        self.predicates(true, time)
    }
    pub fn follow(&mut self, p: &NamedNode, time: Duration) -> Result<Vec<Edge>> {
        self.read(p, false, 0, time)
    }
    pub fn follow_inverse(&mut self, p: &NamedNode, time: Duration) -> Result<Vec<Edge>> {
        self.read(p, true, 0, time)
    }
    /// Continue the selected predicate. None means that enumeration is complete.
    pub fn expand(&mut self, time: Duration) -> Result<Option<Vec<Edge>>> {
        let Some((p, inverse, n)) = self.position.follow.clone() else {
            return Ok(None);
        };
        self.read(&p, inverse, n, time).map(Some)
    }
    fn read(
        &mut self,
        p: &NamedNode,
        inverse: bool,
        offset: usize,
        time: Duration,
    ) -> Result<Vec<Edge>> {
        let end = self.start(time)?;
        let key = Key {
            source: 0,
            focus: self.node().clone(),
            predicate: Some(p.clone()),
            inverse,
        };
        self.cost.predicate_probes += 1;
        let mut page = self
            .source
            .edges(&key, Some(offset), end, &self.budget, &mut self.cost)?;
        self.position.follow = if page.len() > self.budget.fanout {
            page.pop();
            Some((
                p.clone(),
                inverse,
                offset.checked_add(page.len()).context("page overflow")?,
            ))
        } else {
            None
        };
        Ok(page)
    }
    /// Move to the endpoint of a selected edge in the current graph.
    pub fn enter(&mut self, edge: &Edge) -> Result<()> {
        let from = if edge.inverse {
            &edge.statement.object
        } else {
            &edge.statement.subject
        };
        ensure!(
            edge.source == 0
                && edge.graph == self.source.graph
                && matches!(from,Term::NamedNode(n) if n==self.node()),
            "edge outside focus"
        );
        let Term::NamedNode(node) = edge.end() else {
            anyhow::bail!("endpoint is not a named node")
        };
        ensure!(
            self.parents.len() < self.budget.max_depth,
            "maximum path depth"
        );
        self.parents.push(std::mem::replace(
            &mut self.position,
            Position {
                node: node.clone(),
                follow: None,
            },
        ));
        Ok(())
    }
    pub fn back(&mut self) -> bool {
        if let Some(p) = self.parents.pop() {
            self.position = p;
            true
        } else {
            false
        }
    }
}
