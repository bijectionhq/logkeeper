//! Aggregates over feed-key prefixes. An interval splits into whole prefixes
//! and its boundary keys, regardless of how many shards those prefixes hold.

use std::collections::{BTreeMap, BTreeSet, btree_map::Entry};
use std::ops::Bound::{Excluded, Unbounded};

use logkeeper_contract::{FeedKey, FeedKeyRange};

#[derive(Clone, Default)]
pub(super) struct RangeIndex {
    root: Prefix,
    keys: BTreeMap<u64, FeedKey>,
}

#[derive(Clone, Default)]
struct Prefix {
    floor: u64,
    max_floor: u64,
    exact: BTreeSet<u64>,
    sequences: BTreeSet<u64>,
    children: BTreeMap<u8, Prefix>,
}

impl RangeIndex {
    pub(super) fn is_empty(&self) -> bool { self.keys.is_empty() }

    pub(super) fn insert(&mut self, key: &FeedKey, seq: u64) -> bool {
        let Entry::Vacant(entry) = self.keys.entry(seq) else {
            return false;
        };
        entry.insert(key.clone());
        self.root.insert(key.as_bytes(), seq);
        true
    }

    pub(super) fn remove(&mut self, key: &FeedKey, seq: u64) {
        self.keys.remove(&seq);
        self.root.remove(key.as_bytes(), seq);
    }

    pub(super) fn set_floor(&mut self, key: &FeedKey, floor: u64) {
        self.root.set_floor(key.as_bytes(), floor);
    }

    pub(super) fn floor(&self, range: &FeedKeyRange) -> u64 {
        let mut floor = 0;
        self.root.visit(range.start.as_bytes(), range.end.as_ref().map(FeedKey::as_bytes),
            &mut |_, max| floor = floor.max(max));
        floor
    }

    /// The `limit` least sequences above `after` in `range`. Empty for `limit == 0`, and a
    /// sequence handed over twice by `visit` never evicts a held one: the greatest element is
    /// popped only after an insert actually grew the set past `limit`.
    pub(super) fn first(&self, range: &FeedKeyRange, after: u64, limit: usize) -> BTreeSet<u64> {
        let mut first = BTreeSet::new();
        if limit == 0 {
            return first;
        }
        self.root.visit(range.start.as_bytes(), range.end.as_ref().map(FeedKey::as_bytes),
            &mut |sequences, _| {
                for &seq in sequences.range((Excluded(after), Unbounded)) {
                    if first.len() == limit && first.last().is_some_and(|&last| last <= seq) {
                        break;
                    }
                    if first.insert(seq) && first.len() > limit {
                        first.pop_last();
                    }
                }
            });
        first
    }

    pub(super) fn key(&self, seq: u64) -> &FeedKey {
        &self.keys[&seq]
    }
}

impl Prefix {
    fn insert(&mut self, key: &[u8], seq: u64) {
        self.sequences.insert(seq);
        if let Some((&byte, suffix)) = key.split_first() {
            self.children.entry(byte).or_default().insert(suffix, seq);
        } else {
            self.exact.insert(seq);
        }
    }

    fn remove(&mut self, key: &[u8], seq: u64) {
        self.sequences.remove(&seq);
        if let Some((&byte, suffix)) = key.split_first() {
            let child = self.children.get_mut(&byte).expect("indexed prefix");
            child.remove(suffix, seq);
            self.reclaim(byte);
        } else {
            self.exact.remove(&seq);
        }
    }

    fn set_floor(&mut self, key: &[u8], floor: u64) {
        if let Some((&byte, suffix)) = key.split_first() {
            self.children.entry(byte).or_default().set_floor(suffix, floor);
            self.reclaim(byte);
        } else {
            self.floor = floor;
        }
        self.max_floor = self.children.values().map(|child| child.max_floor)
            .fold(self.floor, u64::max);
    }

    fn reclaim(&mut self, byte: u8) {
        let child = &self.children[&byte];
        if child.sequences.is_empty() && child.max_floor == 0 {
            self.children.remove(&byte);
        }
    }

    fn visit(&self, start: &[u8], end: Option<&[u8]>, visit: &mut impl FnMut(&BTreeSet<u64>, u64)) {
        if end.is_some_and(<[u8]>::is_empty) {
            return;
        }
        if start.is_empty() {
            if end.is_none() {
                visit(&self.sequences, self.max_floor);
                return;
            }
            visit(&self.exact, self.floor);
        }
        let first = start.first().copied().unwrap_or(u8::MIN);
        let last = end.map_or(u8::MAX, |end| end[0]);
        for (&byte, child) in self.children.range(first..=last) {
            let start = start.strip_prefix(&[byte]).unwrap_or_default();
            let end = end.and_then(|end| end.strip_prefix(&[byte]));
            child.visit(start, end, visit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_ranges_include_the_start_and_exclude_the_end() {
        let key = |bytes: &[u8]| FeedKey::new(bytes.to_vec()).unwrap();
        let mut index = RangeIndex::default();
        for (bytes, sequence, floor) in [
            (b"".as_slice(), 20, 1), (b"a", 14, 8), (b"a\0", 17, 7), (b"a\xff", 12, 4),
            (b"b", 11, 9), (b"\xff", 30, 2),
        ] {
            let key = key(bytes);
            assert!(index.insert(&key, sequence));
            index.set_floor(&key, floor);
        }
        let range = FeedKeyRange { start: key(b"a\0"), end: Some(key(b"b")) };
        assert_eq!(index.floor(&range), 7);
        assert_eq!(index.first(&range, 11, 2), BTreeSet::from([12, 17]));
        assert_eq!(index.first(&range, 12, 1), BTreeSet::from([17]));
        index.remove(&key(b"a\0"), 17);
        index.set_floor(&key(b"a\0"), 0);
        assert_eq!(index.floor(&range), 4);
        assert!(index.first(&range, 12, 1).is_empty());
        assert_eq!(index.first(&FeedKeyRange::default(), 0, 2), BTreeSet::from([11, 12]));
    }

    #[test]
    fn first_with_limit_zero_is_empty_without_select() {
        let mut index = RangeIndex::default();
        for (bytes, sequence) in [(b"a".as_slice(), 1), (b"b", 2), (b"c", 3)] {
            assert!(index.insert(&FeedKey::new(bytes.to_vec()).unwrap(), sequence));
        }
        assert!(index.first(&FeedKeyRange::default(), 0, 0).is_empty());
    }

    #[test]
    fn first_keeps_limit_distinct_entries_when_a_sequence_is_in_two_keys() {
        let key = |bytes: &[u8]| FeedKey::new(bytes.to_vec()).unwrap();
        let mut index = RangeIndex::default();
        for (bytes, sequence) in [(b"a".as_slice(), 1), (b"a", 2), (b"b", 3)] {
            assert!(index.insert(&key(bytes), sequence));
        }
        // `insert` refuses a held sequence, so duplicate 1 under `b` in the trie directly.
        assert!(!index.insert(&key(b"b"), 1));
        index.root.children.get_mut(&b'b').expect("indexed prefix").insert(b"", 1);
        let range = FeedKeyRange { start: key(b"a"), end: Some(key(b"c")) };
        // Visiting `b` with {1, 2} held: 1 is a no-op insert and must not evict 2.
        assert_eq!(index.first(&range, 0, 2), BTreeSet::from([1, 2]));
        assert_eq!(index.first(&range, 0, 3), BTreeSet::from([1, 2, 3]));
    }
}
