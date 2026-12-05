//! Shared request and reply reservations for the keeper process.

use std::{
    io,
    sync::{Arc, OnceLock},
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::kwire::invalid;

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const DEFAULT_MEMORY: u64 = 256 * MIB;
const MIN_MEMORY: u64 = 16 * MIB;
pub(super) const STREAM_BYTES: usize = 4 * KIB as usize;

#[derive(Clone)]
pub(super) struct Budget {
    requests: Arc<Semaphore>,
    replies: Arc<Semaphore>,
}

impl Budget {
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

pub(super) fn transport_budget() -> io::Result<&'static Budget> {
    static BUDGET: OnceLock<Result<Budget, String>> = OnceLock::new();
    BUDGET.get_or_init(|| configured_bytes().map(Budget::new).map_err(|error| error.to_string()))
        .as_ref()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.clone()))
}

/// Validate and initialize the keeper process's shared transport byte budget.
pub fn validate_transport_budget() -> io::Result<()> {
    transport_budget().map(|_| ())
}

fn configured_bytes() -> io::Result<u64> {
    if std::env::var_os("LOGKEEPER_CONNECTION_MEMORY_MIB").is_some() {
        return Err(invalid("use LOGKEEPER_IN_FLIGHT_MEMORY_MIB for the new keeper transport"));
    }
    match std::env::var("LOGKEEPER_IN_FLIGHT_MEMORY_MIB") {
        Ok(value) => value.parse::<u64>().ok().and_then(|mib| mib.checked_mul(MIB))
            .filter(|bytes| *bytes >= MIN_MEMORY)
            .ok_or_else(|| invalid("LOGKEEPER_IN_FLIGHT_MEMORY_MIB must be at least 16 MiB")),
        Err(std::env::VarError::NotPresent) => Ok(memory_limit()
            .map_or(DEFAULT_MEMORY, |bytes| (bytes / 4).max(MIN_MEMORY))),
        Err(error) => Err(io::Error::new(io::ErrorKind::InvalidData, error)),
    }
}

fn memory_limit() -> Option<u64> {
    let host = std::fs::read_to_string("/proc/meminfo").ok().and_then(|info| {
        let total = info.lines().find_map(|line| line.strip_prefix("MemTotal:"))?;
        total.split_whitespace().next()?.parse::<u64>().ok()?.checked_mul(KIB)
    });
    [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ]
    .into_iter()
    .filter_map(|path| std::fs::read_to_string(path).ok()?.trim().parse::<u64>().ok())
    .chain(host)
    .min()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_charges_round_up_and_leave_separate_reply_space() {
        let budget = Budget::new(24 * KIB);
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
