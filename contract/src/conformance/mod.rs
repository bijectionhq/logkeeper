//! Reusable conformance suite for the journal contract.
//!
//! The suite lives in [`next`]. Configure the journal with [`next::LIMITS`].
//! A consumer taking over a stream must apply records through the head
//! returned by seal before it serves requests.

pub mod log;
pub mod log_history;
pub mod next;

use std::{
    fmt::Debug,
    future::{Future, poll_fn},
    pin::pin,
    time::Duration,
};

use crate::next::Record;

fn expect<T: Debug + PartialEq>(name: &str, actual: T, expected: T) {
    assert_eq!(actual, expected, "{name}");
}

async fn within<F: Future, Timer: Future<Output = ()>>(
    check: &str,
    duration: Duration,
    sleep: &impl Fn(Duration) -> Timer,
    future: F,
) -> F::Output {
    let mut future = pin!(future);
    let mut timeout = pin!(sleep(duration));
    poll_fn(|cx| {
        let result = future.as_mut().poll(cx);
        if result.is_pending() {
            assert!(
                timeout.as_mut().poll(cx).is_pending(),
                "{check}: deadline expired"
            );
        }
        result
    })
    .await
}

fn one(bytes: &'static [u8]) -> Vec<Record> {
    vec![Record::plain(bytes)]
}

struct Schedule(u64);

impl Schedule {
    fn next(&mut self) -> u64 {
        // SplitMix64, including a well-defined schedule for seed zero.
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut value = self.0;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
        value ^ (value >> 31)
    }

    #[allow(dead_code)]
    fn shuffle<T>(&mut self, entries: &mut [T]) {
        for i in (1..entries.len()).rev() {
            entries.swap(i, (self.next() % (i + 1) as u64) as usize);
        }
    }
}
