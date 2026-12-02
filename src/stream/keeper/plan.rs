//! Round data and the admission rules for the v6 keeper.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (!adds_record || reserve as int + wal_bytes as int <= free as int),
))]
pub(super) fn reserve_admits(adds_record: bool, free: u64, reserve: u64, wal_bytes: u64) -> bool {
    !adds_record || free >= reserve && wal_bytes <= free - reserve
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (first_missing >= floor),
))]
pub(super) fn ledger_complete(first_missing: u64, floor: u64) -> bool {
    first_missing >= floor
}

#[cfg(not(verus_keep_ghost))]
mod runtime {
    use std::{collections::VecDeque, io};

    use bytes::Bytes;
    use tokio::sync::oneshot;

    use crate::stream::{
        keeper::wal::{Delivery, Groups, Output},
        wire::StreamId,
    };

    pub(in crate::stream::keeper) struct RoundPlan<R> {
        pub entries: VecDeque<(StreamId, Bytes)>,
        pub deliveries: Vec<Option<Delivery<R>>>,
    }

    impl<R> Default for RoundPlan<R> {
        fn default() -> Self {
            Self {
                entries: VecDeque::new(),
                deliveries: Vec::new(),
            }
        }
    }

    impl<R> RoundPlan<R> {
        pub fn hold(&mut self, done: oneshot::Sender<R>, output: Output<R>) {
            self.deliveries.push(Some(Delivery { done, output }));
        }

        pub fn into_groups(self) -> io::Result<(Groups, Vec<Option<Delivery<R>>>)> {
            Ok((Groups::new(self.entries)?, self.deliveries))
        }
    }

    pub(in crate::stream::keeper) fn run_plan<R: Send + 'static>(
        read: impl FnOnce() -> R + Send + 'static,
    ) -> Output<R> {
        Output::Plan(Box::new(|done| {
            tokio::task::spawn_blocking(move || {
                let _ = done.send(read());
            });
        }))
    }
}

#[cfg(not(verus_keep_ghost))]
pub(super) use runtime::{RoundPlan, run_plan};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_free_requests_can_use_the_reserve() {
        assert!(reserve_admits(false, 20, 100, 1_000));
        assert!(!reserve_admits(true, 20, 100, 0));
        assert!(reserve_admits(true, 110, 100, 10));
        assert!(!reserve_admits(true, 110, 100, 11));
    }

    #[test]
    fn control_nd12() {
        assert!(!ledger_complete(5, 6));
        assert!(ledger_complete(6, 6));
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (through <= leaves_durable)))]
pub(super) fn leaves_cover(through: u64, leaves_durable: u64) -> bool {
    through <= leaves_durable
}
