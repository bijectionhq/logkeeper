//! One repair policy fault, scoped to a simulator run.

#[derive(Clone, Copy, Eq, PartialEq)]
pub(crate) enum Mutation {
    SealBeforeSpare,
    SealAtMax,
    SilentIsQuiet,
    IgnoreLearners,
    ResealOnFenced,
    FreshEpochOnUnavailable,
    QuorumOffByOne,
    NotFoundNotLost,
    RetiredNotLost,
    DomainBlindSpare,
}

tokio::task_local! {
    pub(crate) static REPAIR_MUTATION: Option<Mutation>;
}

impl Mutation {
    pub(super) fn enabled(self) -> bool {
        REPAIR_MUTATION
            .try_with(|mutation| *mutation == Some(self))
            .unwrap_or(false)
    }

    pub(crate) fn selected() -> Option<Self> {
        let value = std::env::var("LK_REPAIR_MUTATION").ok()?;
        Some(match value.as_str() {
            "NR1" => Self::SealBeforeSpare,
            "NR2" => Self::SealAtMax,
            "NR3" => Self::SilentIsQuiet,
            "NR4" => Self::IgnoreLearners,
            "NR5" => Self::ResealOnFenced,
            "NR6" => Self::FreshEpochOnUnavailable,
            "NR7" => Self::QuorumOffByOne,
            "NR8" => Self::NotFoundNotLost,
            "NR9" => Self::RetiredNotLost,
            "NR10" => Self::DomainBlindSpare,
            _ => panic!("unknown LK_REPAIR_MUTATION {value:?}"),
        })
    }
}
