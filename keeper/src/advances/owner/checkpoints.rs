use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::{Excluded, Unbounded},
};

use logkeeper_contract::{KeeperId, OwnerCheckpoint, OwnerCursor, OwnerReadError, SourceIncarnation};

use crate::advances::shard::RETENTION_US;

const ENTRIES_PER_CHECKPOINT: u64 = 256;
const CHECKPOINT_INTERVAL_US: i64 = 1_000_000;
const DELTAS_PER_FULL: usize = 64;

type Vector = BTreeMap<SourceIncarnation, u64>;
type Issuer = (KeeperId, u128);

struct StoredCheckpoint {
    checkpoint: OwnerCheckpoint,
    retained_at: i64,
    depth: usize,
}

#[derive(Default)]
struct History {
    links: BTreeMap<u64, StoredCheckpoint>,
    bases: BTreeSet<u64>,
    retired_before: Option<u64>,
}

impl History {
    fn expiry(&self) -> Option<i64> {
        // Keep the entire run until its successor full base has itself been
        // visible here for the retention window.
        let second = self.bases.iter().nth(1)?;
        let older = self.links.range(..*second).map(|(_, record)| record.retained_at).max()?;
        Some(self.links[second].retained_at.max(older).saturating_add(RETENTION_US))
    }

    fn expire_first(&mut self) {
        self.bases.pop_first().expect("due checkpoint base");
        let keep = *self.bases.first().expect("successor full base");
        // Each run holds up to DELTAS_PER_FULL deltas. Splitting at a full
        // base keeps the surviving chain independently decodable.
        self.links = self.links.split_off(&keep);
        self.retired_before = Some(keep);
    }
}

pub(super) struct Checkpoints {
    local: OwnerCursor,
    histories: BTreeMap<Issuer, History>,
    deadlines: BTreeSet<(i64, Issuer)>,
    changed: Vector,
    last_at_us: Option<i64>,
}

impl Checkpoints {
    pub(super) fn new(local: OwnerCursor) -> Self {
        let origin = OwnerCheckpoint { position: local.clone(), previous: None, changes: Vector::new() };
        let mut state = Self {
            local, histories: BTreeMap::new(), deadlines: BTreeSet::new(), changed: Vector::new(), last_at_us: None,
        };
        assert!(state.replicate(origin, i64::MIN));
        state
    }

    pub(super) fn note(&mut self, source: SourceIncarnation, seq: u64) {
        self.changed.insert(source, seq);
    }

    pub(super) fn next_record_at(&self, high: u64) -> Option<i64> {
        let (last, _) = self.latest();
        (high > last).then(|| {
            if high - last >= ENTRIES_PER_CHECKPOINT {
                i64::MIN
            } else {
                self.last_at_us.map_or(i64::MIN, |at| at.saturating_add(CHECKPOINT_INTERVAL_US))
            }
        })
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
        assert!(self.replicate(checkpoint.clone(), now_us));
        self.last_at_us = Some(self.last_at_us.map_or(now_us, |before| before.max(now_us)));
        checkpoint
    }

    fn latest(&self) -> (u64, &StoredCheckpoint) {
        let (&seq, checkpoint) = self.histories[&(self.local.owner, self.local.generation)]
            .links.last_key_value().expect("local checkpoint base");
        (seq, checkpoint)
    }

    pub(super) fn local_seq(&self) -> u64 {
        self.latest().0
    }

    pub(super) fn saved_at(&self) -> Option<i64> {
        self.last_at_us
    }

    pub(super) fn records(&self) -> impl Iterator<Item = (i64, &OwnerCheckpoint)> {
        self.histories.values().flat_map(|history| history.links.values())
            .map(|link| (link.retained_at, &link.checkpoint))
    }

    pub(super) fn retired_floors(&self) -> impl Iterator<Item = (KeeperId, u128, u64)> + '_ {
        self.histories.iter().filter_map(|(&(owner, generation), history)| {
            Some((owner, generation, history.retired_before?))
        })
    }

    pub(super) fn retired_before(&self, cursor: &OwnerCursor) -> Option<u64> {
        self.histories.get(&(cursor.owner, cursor.generation))?.retired_before
    }

    pub(super) fn record_floor(&mut self, issuer: Issuer, floor: u64) -> bool {
        let Some(history) = self.histories.get_mut(&issuer) else { return false };
        if history.bases.first() != Some(&floor) || history.retired_before.is_some_and(|prior| prior >= floor) {
            return false;
        }
        history.retired_before = Some(floor);
        true
    }

    pub(super) fn equals(&self, checkpoint: &OwnerCheckpoint) -> bool {
        let position = &checkpoint.position;
        self.histories.get(&(position.owner, position.generation))
            .and_then(|history| history.links.get(&position.seq))
            .is_some_and(|record| &record.checkpoint == checkpoint)
    }

    pub(super) fn start_image(&mut self) {
        self.histories.clear();
        self.deadlines.clear();
    }

    pub(super) fn next_local(&self, after: Option<&OwnerCursor>) -> Option<OwnerCheckpoint> {
        let history = &self.histories[&(self.local.owner, self.local.generation)];
        let after = after.filter(|cursor| cursor.generation == self.local.generation)
            .map_or(Unbounded, |cursor| Excluded(cursor.seq));
        history.links.range((after, Unbounded)).next().map(|(_, record)| record.checkpoint.clone())
    }

    pub(super) fn next_carried(&self, after: Option<&OwnerCursor>) -> Option<OwnerCheckpoint> {
        let issuer = after.map(|cursor| (cursor.owner, cursor.generation));
        if let Some(after) = after && let Some(history) = self.histories.get(&(after.owner, after.generation))
            && let Some((_, record)) = history.links.range((Excluded(after.seq), Unbounded)).next()
        {
            return Some(record.checkpoint.clone());
        }
        self.histories.range((issuer.map_or(Unbounded, Excluded), Unbounded))
            .find_map(|(_, history)| history.links.first_key_value().map(|(_, record)| record.checkpoint.clone()))
    }

    pub(super) fn restore_clock_and_changes(&mut self, at_us: Option<i64>, marks: Vector) -> bool {
        let Some(history) = self.histories.get(&(self.local.owner, self.local.generation)) else { return false };
        let Some((&seq, latest)) = history.links.last_key_value() else { return false };
        if (seq == 0) != at_us.is_none() {
            return false;
        }
        let Ok(Some(vector)) = self.at(&latest.checkpoint.position) else { return false };
        if vector.iter().any(|(source, seq)| marks.get(source).is_none_or(|high| high < seq)) {
            return false;
        }
        self.changed = marks.into_iter().filter(|(source, high)| vector.get(source) != Some(high)).collect();
        self.last_at_us = at_us;
        true
    }

    pub(super) fn contains(&self, cursor: &OwnerCursor) -> bool {
        self.histories.get(&(cursor.owner, cursor.generation))
            .is_some_and(|history| history.links.contains_key(&cursor.seq))
    }

    pub(super) fn replicate(&mut self, checkpoint: OwnerCheckpoint, now_us: i64) -> bool {
        let position = &checkpoint.position;
        if position.stream != self.local.stream || checkpoint.changes.values().any(|&seq| seq == 0)
            || (position.seq == 0 && !checkpoint.changes.is_empty())
        {
            return false;
        }
        let issuer = (position.owner, position.generation);
        if checkpoint.previous.is_some() && !self.histories.contains_key(&issuer) { return false; }
        let history = self.histories.entry(issuer).or_default();
        if let Some(known) = history.links.get(&position.seq) {
            return known.checkpoint == checkpoint;
        }
        if history.retired_before.is_some_and(|before| position.seq < before) { return false; }
        let previous = history.links.range(..position.seq).next_back();
        if history.links.range((Excluded(position.seq), Unbounded)).next()
            .is_some_and(|(_, next)| next.checkpoint.previous.is_some())
        {
            return false;
        }
        let depth = match checkpoint.previous {
            Some(base) => {
                let Some((&last, before)) = previous else { return false; };
                if base != last || before.depth == DELTAS_PER_FULL || checkpoint.changes.is_empty() {
                    return false;
                }
                before.depth + 1
            }
            None => 0,
        };
        let retained_at = now_us;
        let before = history.expiry();
        if depth == 0 {
            history.bases.insert(position.seq);
        }
        history.links.insert(position.seq, StoredCheckpoint { checkpoint, retained_at, depth });
        let after = history.expiry();
        if before != after {
            if let Some(at) = before {
                self.deadlines.remove(&(at, issuer));
            }
            if let Some(at) = after {
                self.deadlines.insert((at, issuer));
            }
        }
        true
    }

    pub(super) fn next_expiry(&self) -> Option<i64> {
        self.deadlines.first().map(|&(at, _)| at)
    }

    pub(super) fn prune(&mut self, now_us: i64, limit: usize) -> bool {
        let mut changed = false;
        for _ in 0..limit {
            let Some(&due) = self.deadlines.first().filter(|(at, _)| *at <= now_us) else { break };
            self.deadlines.remove(&due);
            let issuer = due.1;
            let history = self.histories.get_mut(&issuer).expect("scheduled checkpoint history");
            history.expire_first();
            if let Some(at) = history.expiry() {
                self.deadlines.insert((at, issuer));
            }
            changed = true;
        }
        changed
    }

    /// An unknown generation may still be replicating. Only a known history
    /// whose first full base exceeds the cursor proves a local retirement.
    pub(super) fn at(&self, cursor: &OwnerCursor) -> Result<Option<Vector>, OwnerReadError> {
        let history = self.histories.get(&(cursor.owner, cursor.generation)).ok_or(OwnerReadError::Busy)?;
        if history.links.is_empty() {
            return Err(OwnerReadError::Busy);
        }
        let Some((_, mut latest)) = history.links.range(..=cursor.seq).next_back() else {
            return if history.retired_before.is_some_and(|floor| cursor.seq < floor) { Ok(None) } else { Err(OwnerReadError::Busy) };
        };
        let mut deltas = Vec::with_capacity(latest.depth);
        while let Some(previous) = latest.checkpoint.previous {
            deltas.push(&latest.checkpoint.changes);
            latest = &history.links[&previous];
        }
        let mut vector = latest.checkpoint.changes.clone();
        for changes in deltas.into_iter().rev() {
            vector.extend(changes.iter().map(|(&source, &seq)| (source, seq)));
        }
        Ok(Some(vector))
    }
}
