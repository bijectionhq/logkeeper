//! The predecessor and successor range identities in one signed view change.

use crate::{AdvanceStream, FeedKeyRange, Scope};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RangeTransition {
    pub scope: Scope,
    pub view: u64,
    pub predecessors: Vec<AdvanceStream>,
    pub successors: Vec<AdvanceStream>,
}

impl RangeTransition {
    /// A split or merge replaces exactly the same interval. A re-opened range
    /// has a new identity even when its byte bounds match an older range.
    pub fn valid(&self) -> bool {
        if self.view <= 1 || !matches!((self.predecessors.len(), self.successors.len()), (1, 2) | (2, 1)) {
            return false;
        }
        if self.predecessors.iter().any(|range| range.birth >= self.view)
            || self.successors.iter().any(|range| range.birth != self.view)
            || self.predecessors.iter().chain(&self.successors).any(|range| !range.valid() || range.scope != self.scope)
        {
            return false;
        }
        let before = partition(&self.predecessors);
        before.is_some() && before == partition(&self.successors)
    }
}

fn partition(ranges: &[AdvanceStream]) -> Option<FeedKeyRange> {
    if !ranges.windows(2).all(|pair| pair[0].range.end.as_ref() == Some(&pair[1].range.start)) {
        return None;
    }
    Some(FeedKeyRange { start: ranges.first()?.range.start.clone(), end: ranges.last()?.range.end.clone() })
}
