use logkeeper_contract::{AdvanceStream, KeeperId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceIncarnation {
    pub keeper: KeeperId,
    pub incarnation: u128,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnerCursor {
    pub stream: AdvanceStream,
    pub generation: u128,
    pub owner: KeeperId,
    pub seq: u64,
}
