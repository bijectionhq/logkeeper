//! Shared request and reply reservations for the keeper process.

use std::{io, sync::Arc};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::kwire::invalid;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const MIN_MEMORY: u64 = 16 * MIB;
pub(super) const STREAM_BYTES: usize = 4 * KIB as usize;

#[derive(Clone)]
pub struct TransportBudget {
    requests: Arc<Semaphore>,
    replies: Arc<Semaphore>,
}

impl TransportBudget {
    /// A shared byte budget for one serving instance.
    pub fn from_mib(mib: u64) -> io::Result<Self> {
        let bytes = mib
            .checked_mul(MIB)
            .filter(|bytes| *bytes >= MIN_MEMORY)
            .ok_or_else(|| {
                invalid("in_flight_memory_mib must be at least 16 MiB and fit in u64 bytes")
            })?;
        Ok(Self::new(bytes))
    }

    pub(super) fn new(bytes: u64) -> Self {
        let permits = (bytes / (2 * KIB)).min(Semaphore::MAX_PERMITS as u64) as usize;
        Self {
            requests: Arc::new(Semaphore::new(permits)),
            replies: Arc::new(Semaphore::new(permits)),
        }
    }

    pub(super) fn request(&self, len: usize) -> Option<OwnedSemaphorePermit> {
        reserve(&self.requests, len)
    }

    pub(super) fn reply(&self, len: usize) -> Option<OwnedSemaphorePermit> {
        reserve(&self.replies, len)
    }
}

fn reserve(pool: &Arc<Semaphore>, len: usize) -> Option<OwnedSemaphorePermit> {
    let permits = u32::try_from(len.max(STREAM_BYTES).div_ceil(KIB as usize)).ok()?;
    Arc::clone(pool).try_acquire_many_owned(permits).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_charges_round_up_and_leave_separate_reply_space() {
        let budget = TransportBudget::new(24 * KIB);
        let large = budget.request(8 * KIB as usize + 1).unwrap();
        assert!(budget.request(1).is_none());
        let reply = budget.reply(12 * KIB as usize).unwrap();
        assert!(budget.reply(1).is_none());

        drop(large);
        let a = budget.request(1).unwrap();
        let b = budget.request(1).unwrap();
        let c = budget.request(1).unwrap();
        assert!(budget.request(1).is_none());
        drop((a, b, c, reply));
        assert!(budget.request(12 * KIB as usize).is_some());
        assert!(budget.reply(12 * KIB as usize).is_some());
    }
}
