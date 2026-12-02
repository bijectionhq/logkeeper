/// Quiet-period policy for acquiring a new Writer seal.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Clone, Copy, Default)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq, Hash))]
pub enum Guard {
    /// Acquire a higher Writer seal regardless of recent activity.
    #[default]
    None,
    /// Wait for quiet measured by each keeper, up to the genesis quiet period.
    Quiet { ms: u64 },
}
