use std::{collections::{BTreeMap, btree_map::Entry}, ops::Bound::{Excluded, Unbounded}};

use logkeeper_contract::{KeeperId, OwnerCheckpoint, OwnerCursor, SourceIncarnation};

const ENTRIES_PER_CHECKPOINT: u64 = 256;
const CHECKPOINT_INTERVAL_US: i64 = 1_000_000;
const DELTAS_PER_FULL: usize = 64;

type Vector = BTreeMap<SourceIncarnation, u64>;
type History = BTreeMap<u64, StoredCheckpoint>;

struct StoredCheckpoint {
    checkpoint: OwnerCheckpoint,
    depth: usize,
}

pub(super) struct Checkpoints {
    local: OwnerCursor,
    histories: BTreeMap<(KeeperId, u128), History>,
    changed: Vector,
    last_at_us: Option<i64>,
}

impl Checkpoints {
    pub(super) fn new(local: OwnerCursor) -> Self {
        let origin = OwnerCheckpoint { position: local.clone(), previous: None, changes: Vector::new() };
        let mut state = Self { local, histories: BTreeMap::new(), changed: Vector::new(), last_at_us: None };
        assert!(state.replicate(origin));
        state
    }

    pub(super) fn note(&mut self, source: SourceIncarnation, seq: u64) {
        self.changed.insert(source, seq);
    }

    pub(super) fn due(&self, high: u64, now_us: i64) -> bool {
        let (last, _) = self.latest();
        high > last && (high - last >= ENTRIES_PER_CHECKPOINT
            || self.last_at_us.is_none_or(|at| now_us.saturating_sub(at) >= CHECKPOINT_INTERVAL_US))
    }

    pub(super) fn record(
        &mut self, seq: u64, now_us: i64, marks: impl IntoIterator<Item = (SourceIncarnation, u64)>,
    ) -> OwnerCheckpoint {
        let (last, previous) = self.latest();
        if seq == last {
            return previous.checkpoint.clone();
        }
        let full = previous.depth == DELTAS_PER_FULL;
        let changes = if full {
            self.changed.clear();
            marks.into_iter().collect()
        } else {
            std::mem::take(&mut self.changed)
        };
        let checkpoint = OwnerCheckpoint {
            position: OwnerCursor { seq, ..self.local.clone() },
            previous: (!full).then_some(last),
            changes,
        };
        assert!(self.replicate(checkpoint.clone()));
        self.last_at_us = Some(self.last_at_us.map_or(now_us, |before| before.max(now_us)));
        checkpoint
    }

    fn latest(&self) -> (u64, &StoredCheckpoint) {
        let (&seq, checkpoint) = self.histories[&(self.local.owner, self.local.generation)]
            .last_key_value().expect("origin checkpoint");
        (seq, checkpoint)
    }

    pub(super) fn local_seq(&self) -> u64 {
        self.latest().0
    }

    pub(super) fn saved_at(&self) -> Option<i64> {
        self.last_at_us
    }

    pub(super) fn records(&self) -> impl Iterator<Item = &OwnerCheckpoint> {
        self.histories.values().flat_map(|history| history.values()).map(|record| &record.checkpoint)
    }

    pub(super) fn next_local(&self, after: Option<&OwnerCursor>) -> Option<OwnerCheckpoint> {
        let history = &self.histories[&(self.local.owner, self.local.generation)];
        let after = after.filter(|cursor| cursor.generation == self.local.generation)
            .map_or(Unbounded, |cursor| Excluded(cursor.seq));
        history.range((after, Unbounded)).next().map(|(_, record)| record.checkpoint.clone())
    }

    pub(super) fn restore_clock_and_changes(&mut self, at_us: Option<i64>, marks: Vector) -> bool {
        let (seq, latest) = self.latest();
        if (seq == 0) != at_us.is_none() {
            return false;
        }
        let Some(vector) = self.at(&latest.checkpoint.position) else { return false };
        if vector.iter().any(|(source, seq)| marks.get(source).is_none_or(|high| high < seq)) {
            return false;
        }
        self.changed = marks.into_iter().filter(|(source, high)| vector.get(source) != Some(high)).collect();
        self.last_at_us = at_us;
        true
    }

    pub(super) fn contains(&self, cursor: &OwnerCursor) -> bool {
        self.histories.get(&(cursor.owner, cursor.generation))
            .is_some_and(|history| history.contains_key(&cursor.seq))
    }

    pub(super) fn replicate(&mut self, checkpoint: OwnerCheckpoint) -> bool {
        let position = &checkpoint.position;
        if position.stream != self.local.stream || checkpoint.changes.values().any(|&seq| seq == 0)
            || (position.seq == 0 && !checkpoint.changes.is_empty())
        {
            return false;
        }
        let history = self.histories.entry((position.owner, position.generation)).or_default();
        let depth = match checkpoint.previous {
            Some(base) if base < position.seq => {
                let Some(before) = history.get(&base) else { return false };
                if before.depth == DELTAS_PER_FULL || checkpoint.changes.is_empty() {
                    return false;
                }
                before.depth + 1
            }
            Some(_) => return false,
            None => 0,
        };
        match history.entry(position.seq) {
            Entry::Occupied(entry) => entry.get().checkpoint == checkpoint,
            Entry::Vacant(entry) => {
                entry.insert(StoredCheckpoint { checkpoint, depth });
                true
            }
        }
    }

    pub(super) fn at(&self, cursor: &OwnerCursor) -> Option<Vector> {
        let history = self.histories.get(&(cursor.owner, cursor.generation))?;
        let (_, mut latest) = history.range(..=cursor.seq).next_back()?;
        let mut deltas = Vec::with_capacity(latest.depth);
        while let Some(previous) = latest.checkpoint.previous {
            deltas.push(&latest.checkpoint.changes);
            latest = &history[&previous];
        }
        let mut vector = latest.checkpoint.changes.clone();
        for changes in deltas.into_iter().rev() {
            vector.extend(changes.iter().map(|(&source, &seq)| (source, seq)));
        }
        Some(vector)
    }
}
