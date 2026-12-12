//! Owner-local sampling. A low-water check is scheduled at the last busy
//! bucket's deadline, so idle ranges do not need periodic polling.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use logkeeper_contract::{AdvanceStream, FeedKey, RangeTraffic};

const SECOND: i64 = 1_000_000;
const WINDOW: i64 = 30;
const MIN_AGE: i64 = 4 * WINDOW;
const HIGH_PER_SECOND: u32 = 256;
const LOW_PER_SECOND: u32 = 64;

#[derive(Default)]
struct Bucket {
    count: u32,
    min: Option<FeedKey>,
    max: Option<FeedKey>,
}

struct Activity {
    observed: i64,
    busy_through: i64,
    buckets: BTreeMap<i64, Bucket>,
}

#[derive(Default)]
pub(super) struct Traffic {
    activity: HashMap<AdvanceStream, Activity>,
    due: VecDeque<AdvanceStream>,
    pending: HashSet<AdvanceStream>,
}

impl Traffic {
    fn observe(&mut self, stream: &AdvanceStream, second: i64) -> &mut Activity {
        self.activity
            .entry(stream.clone())
            .or_insert_with(|| Activity {
                observed: second.saturating_add(1),
                busy_through: second,
                buckets: BTreeMap::new(),
            })
    }

    pub(super) fn record(&mut self, stream: &AdvanceStream, key: FeedKey, now_us: i64) {
        let second = now_us.div_euclid(SECOND);
        let activity = self.observe(stream, second);
        activity
            .buckets
            .retain(|&at, _| at > second.saturating_sub(WINDOW + 1));
        let bucket = activity.buckets.entry(second).or_default();
        bucket.count = bucket.count.saturating_add(1);
        if bucket.min.as_ref().is_none_or(|old| &key < old) {
            bucket.min = Some(key.clone());
        }
        if bucket.max.as_ref().is_none_or(|old| &key > old) {
            bucket.max = Some(key);
        }
        if bucket.count >= LOW_PER_SECOND {
            activity.busy_through = activity.busy_through.max(second);
        }
        if self.pending.insert(stream.clone()) {
            self.due.push_back(stream.clone());
        }
    }

    pub(super) fn read(&mut self, stream: &AdvanceStream, now_us: i64) -> RangeTraffic {
        let second = now_us.div_euclid(SECOND);
        let activity = self.observe(stream, second);
        let cool_at = activity
            .observed
            .saturating_add(MIN_AGE)
            .max(activity.busy_through.saturating_add(MIN_AGE + 1));
        let cool = second >= cool_at;
        let mut hot_key = None;
        if second >= activity.observed.saturating_add(MIN_AGE) {
            let recent = || {
                activity
                    .buckets
                    .range(second.saturating_sub(WINDOW)..second)
            };
            if recent().count() == WINDOW as usize
                && recent().all(|(_, bucket)| bucket.count > HIGH_PER_SECOND)
            {
                let min = recent().filter_map(|(_, bucket)| bucket.min.as_ref()).min();
                let max = recent().filter_map(|(_, bucket)| bucket.max.as_ref()).max();
                if min.zip(max).is_some_and(|(min, max)| min < max) {
                    hot_key = max.cloned();
                }
            }
        }
        let hot_check = activity
            .buckets
            .get(&second)
            .filter(|bucket| bucket.count > HIGH_PER_SECOND)
            .map(|_| second.saturating_add(1));
        let reconsider = match (hot_check, cool) {
            (Some(hot), false) => Some(hot.min(cool_at)),
            (Some(hot), true) => Some(hot),
            (None, false) => Some(cool_at),
            (None, true) => None,
        };
        RangeTraffic {
            hot_key,
            cool,
            reconsider_at_us: reconsider.map(|at| at.saturating_mul(SECOND)),
        }
    }

    pub(super) fn take(&mut self, limit: usize) -> Vec<AdvanceStream> {
        (0..limit)
            .map_while(|_| {
                let stream = self.due.pop_front()?;
                self.pending.remove(&stream);
                Some(stream)
            })
            .collect()
    }
}
