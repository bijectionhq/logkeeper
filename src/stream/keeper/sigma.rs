//! Keeper durable data and the volatile activity observed by the planner.

#[cfg(not(verus_keep_ghost))]
use std::collections::HashMap;

#[cfg(not(verus_keep_ghost))]
use crate::stream::wire::StreamId;

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == if activity && now > touched { now } else { touched },
))]
pub(super) fn activity_next(touched: u64, now: u64, activity: bool) -> u64 {
    if activity && now > touched {
        now
    } else {
        touched
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (at < floor || has_payload),
))]
pub(super) fn record_material_present(at: u64, floor: u64, has_payload: bool) -> bool {
    at < floor || has_payload
}

/// Time is supplied by the shell in monotonic milliseconds. No clock or
/// cached share is part of the durable image or of a snapshot row.
#[cfg(not(verus_keep_ghost))]
#[derive(Default)]
pub(super) struct ActivityImage(HashMap<StreamId, u64>);

#[cfg(not(verus_keep_ghost))]
impl ActivityImage {
    pub fn recovered(streams: impl IntoIterator<Item = StreamId>, now: u64) -> Self {
        Self(streams.into_iter().map(|stream| (stream, now)).collect())
    }

    pub fn idle_ms(&self, stream: StreamId, now: u64) -> u64 {
        self.0
            .get(&stream)
            .map_or(0, |touched| now.saturating_sub(*touched))
    }

    pub fn record(&mut self, stream: StreamId, now: u64, activity: bool) {
        if activity {
            let touched = self.0.entry(stream).or_insert(now);
            *touched = activity_next(*touched, now, activity);
        }
    }

    pub fn remove(&mut self, stream: StreamId) {
        self.0.remove(&stream);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_nd21() {
        let mut activity = ActivityImage::recovered([StreamId(1), StreamId(2)], 10);
        assert_eq!(activity.idle_ms(StreamId(1), 200), 190);
        activity.record(StreamId(1), 200, true);
        assert_eq!(activity.idle_ms(StreamId(1), 200), 0);
        assert_eq!(activity.idle_ms(StreamId(2), 200), 190);
        activity.record(StreamId(1), 100, true);
        assert_eq!(activity.idle_ms(StreamId(1), 201), 1);
        activity.record(StreamId(1), 202, false);
        assert_eq!(activity.idle_ms(StreamId(1), 202), 2);
    }

    #[test]
    fn control_nd22() {
        assert!(!record_material_present(17, 17, false));
        assert!(!record_material_present(18, 17, false));
        assert!(record_material_present(17, 17, true));
        assert!(record_material_present(16, 17, false));
    }
}
