use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::stream::{
    codec::{MAX_ENVELOPE_REQUESTS, MAX_FRAME_BYTES, enveloped_request_len},
    traffic::Traffic,
    wire::Request,
};

pub(super) const QUEUED_ENVELOPES: usize = Traffic::COUNT * MAX_ENVELOPE_REQUESTS;

const MIB: usize = 1024 * 1024;
const MAX_QUEUED_FRAME_BYTES: usize = MAX_FRAME_BYTES + 5;
const QUEUE_FRAMES: [usize; Traffic::COUNT] = [4, 2, 1];
const WAL_BYTES_PER_ROUND: [usize; Traffic::COUNT] = [32 * MIB, 16 * MIB, 8 * MIB];
const REQUEST_WEIGHTS: [usize; Traffic::COUNT] = [4, 2, 1];

#[derive(Clone)]
pub(super) struct Admission {
    requests: [Arc<Semaphore>; Traffic::COUNT],
    bytes: [Arc<Semaphore>; Traffic::COUNT],
}

pub(super) struct Credit {
    _requests: OwnedSemaphorePermit,
    _bytes: OwnedSemaphorePermit,
}

impl Default for Admission {
    fn default() -> Self {
        Self {
            requests: std::array::from_fn(|_| Arc::new(Semaphore::new(MAX_ENVELOPE_REQUESTS))),
            bytes: QUEUE_FRAMES
                .map(|frames| Arc::new(Semaphore::new(frames * MAX_QUEUED_FRAME_BYTES))),
        }
    }
}

impl Admission {
    pub(super) fn admit(&self, class: Traffic, requests: &[Request]) -> Option<Arc<Credit>> {
        let lane = class as usize;
        let count = u32::try_from(requests.len()).ok()?;
        let request_credit = self.requests[lane]
            .clone()
            .try_acquire_many_owned(count)
            .ok()?;
        let bytes = requests.iter().try_fold(0usize, |total, request| {
            total.checked_add(enveloped_request_len(request))
        })?;
        // The size of an enveloped request includes its field header, so allow
        // that header on an otherwise maximum-size standalone frame.
        if bytes > MAX_QUEUED_FRAME_BYTES {
            return None;
        }
        let byte_credit = self.bytes[lane]
            .clone()
            .try_acquire_many_owned(bytes as u32)
            .ok()?;
        Some(Arc::new(Credit {
            _requests: request_credit,
            _bytes: byte_credit,
        }))
    }
}

pub(super) struct RoundBudget {
    requests: [usize; Traffic::COUNT],
    bytes: [usize; Traffic::COUNT],
}

impl RoundBudget {
    pub(super) fn new(contended: bool, round_requests: usize) -> Self {
        if !contended {
            return Self {
                requests: [usize::MAX; Traffic::COUNT],
                bytes: [usize::MAX; Traffic::COUNT],
            };
        }
        Self {
            requests: REQUEST_WEIGHTS
                .map(|weight| (round_requests.saturating_mul(weight) / 4).max(1)),
            bytes: WAL_BYTES_PER_ROUND,
        }
    }

    pub(super) fn take_request(&mut self, class: Traffic) -> bool {
        let available = &mut self.requests[class as usize];
        let Some(next) = available.checked_sub(1) else {
            return false;
        };
        *available = next;
        true
    }

    pub(super) fn bytes_left(&self, class: Traffic) -> usize {
        self.bytes[class as usize]
    }

    pub(super) fn write(&mut self, class: Traffic, bytes: usize) {
        self.bytes[class as usize] -= bytes;
    }
}
