//! Keeper durable data and the volatile activity observed by the planner.

#[cfg(not(verus_keep_ghost))]
use std::collections::HashMap;

#[cfg(not(verus_keep_ghost))]
use journal_history::StreamId;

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
///
/// Besides each stream's last activity (the keeper-local `q_W` clock), the
/// image holds the reconciler's `Shed` marks: until when this keeper asks a
/// segment's writer to extend it away. Marks are volatile by design: a
/// restart forgets them, and the reconciler renews what it still wants.
#[cfg(not(verus_keep_ghost))]
#[derive(Default)]
#[cfg_attr(test, derive(Clone))]
pub(super) struct ActivityImage {
    touched: HashMap<StreamId, u64>,
    shed: HashMap<StreamId, u64>,
}

#[cfg(not(verus_keep_ghost))]
impl ActivityImage {
    /// Most segments one keeper marks for shedding at once.
    pub const SHED_MAX: usize = 65_536;

    pub fn recovered(streams: impl IntoIterator<Item = StreamId>, now: u64) -> Self {
        Self {
            touched: streams.into_iter().map(|stream| (stream, now)).collect(),
            shed: HashMap::new(),
        }
    }

    pub fn idle_ms(&self, stream: StreamId, now: u64) -> u64 {
        self.touched
            .get(&stream)
            .map_or(0, |touched| now.saturating_sub(*touched))
    }

    pub fn record(&mut self, stream: StreamId, now: u64, activity: bool) {
        if activity {
            let touched = self.touched.entry(stream).or_insert(now);
            *touched = activity_next(*touched, now, activity);
        }
    }

    /// Mark `stream` overloaded until `now + for_ms` (a later mark extends,
    /// `for_ms = 0` clears). Returns the mark's remaining time; zero when
    /// the table is full of live marks and the request was refused.
    pub fn shed(&mut self, stream: StreamId, now: u64, for_ms: u32) -> u32 {
        if for_ms == 0 {
            self.shed.remove(&stream);
            return 0;
        }
        if self.shed.len() >= Self::SHED_MAX && !self.shed.contains_key(&stream) {
            self.shed.retain(|_, until| *until > now);
            if self.shed.len() >= Self::SHED_MAX {
                return 0;
            }
        }
        let until = now.saturating_add(u64::from(for_ms));
        let mark = self.shed.entry(stream).or_insert(until);
        *mark = (*mark).max(until);
        u32::try_from(mark.saturating_sub(now)).unwrap_or(u32::MAX)
    }

    /// The segment carries a live `Shed` mark.
    pub fn overloaded(&self, stream: StreamId, now: u64) -> bool {
        self.shed.get(&stream).is_some_and(|until| *until > now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_is_monotone_and_per_stream() {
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

#[cfg(not(verus_keep_ghost))]
mod keeper_kernel {
    use super::{HashMap, StreamId, record_material_present};
    use journal_history::{
        Digest, LinkIndex, Lsn,
        attest::Leaf,
        kernel::{Entry, Genesis, Link},
    };

    use crate::stream::keeper::{
        chain::authenticated::Chain,
        kernel::{Delta, Life, LogEntry, LogView, Record},
        ledger::LeafFill,
        life::{Forgotten, Image},
        plan::ledger_complete,
    };
    use crate::stream::{Body, kwire::Certified};
    use journal_history::KeeperId;
    use std::{cell::RefCell, io};

    pub(in crate::stream::keeper) type StoredEntry = Entry<Record<Body>>;
    pub(in crate::stream::keeper) type Images = HashMap<StreamId, Image>;

    fn invalid(message: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    /// A forgotten record: committed, trimmed and confirmed in the archive.
    /// Kernel steps never read leaves below the floor (X20).
    static FORGOTTEN_RECORD: Record<Body> = Record::Leaf([0; 32]);

    pub(in crate::stream::keeper) struct PackView<'a> {
        image: &'a Image,
        fault: RefCell<Option<io::Error>>,
    }

    impl PackView<'_> {
        pub fn check(&self) -> io::Result<()> {
            self.fault.borrow_mut().take().map_or(Ok(()), Err)
        }
    }

    impl LogView for PackView<'_> {
        type Payload = Body;

        fn len(&self) -> u64 {
            self.image.forgotten.entries + self.image.entries.len() as u64
        }

        fn entry_at(&self, index: u64) -> Option<LogEntry<'_, Body>> {
            let forgotten = &self.image.forgotten;
            if index < forgotten.entries {
                return Some(
                    match forgotten
                        .links
                        .binary_search_by_key(&index, |(at, _)| *at)
                    {
                        Ok(found) => LogEntry::Link(&forgotten.links[found].1),
                        Err(_) => LogEntry::Record(&FORGOTTEN_RECORD),
                    },
                );
            }
            self.image
                .entries
                .as_slice()
                .entry_at(index - forgotten.entries)
        }

        fn same_payload(&self, index: u64, bytes: &[u8], masking: bool) -> bool {
            let Some(local) = self.image.local(index) else {
                return false;
            };
            match self.image.payload(local) {
                Ok(Some(old)) => old.masking == masking && old.as_ref() == bytes,
                Ok(None) => false,
                Err(error) => {
                    self.fault.replace(Some(error));
                    false
                }
            }
        }

        fn forgotten(&self) -> u64 {
            self.image.forgotten.entries
        }
    }

    impl Image {
        pub fn pack_view(&self) -> PackView<'_> {
            PackView {
                image: self,
                fault: RefCell::new(None),
            }
        }

        /// The local index of segment entry `index`, if it is retained.
        pub fn local(&self, index: u64) -> Option<usize> {
            index
                .checked_sub(self.forgotten.entries)
                .and_then(|local| usize::try_from(local).ok())
                .filter(|local| *local < self.entries.len())
        }

        /// Retained payload at local index `index`.
        pub fn payload(&self, index: usize) -> io::Result<Option<Body>> {
            let expected = match self.entries.get(index) {
                Some(Entry::Record(Record::Payload(payload))) => Some(payload),
                _ => None,
            };
            let Some(extent) = self.packed.get(index).and_then(Option::as_ref) else {
                return Ok(expected.cloned());
            };
            let payload = extent.read()?;
            if expected == Some(&payload) {
                Ok(Some(payload))
            } else {
                Err(invalid(
                    "LKKEEP06 pack extent differs from the accepted bytes",
                ))
            }
        }

        pub fn genesis(&self) -> Option<&Genesis> {
            match &self.meta {
                Life::Live(state) => Some(&state.genesis),
                Life::Absent | Life::Gone => None,
            }
        }

        /// The retained part of the committed prefix: segment entries
        /// `forgotten.entries..cut`.
        pub fn committed(&self) -> &[StoredEntry] {
            match &self.meta {
                Life::Live(state) => {
                    let end = state.cut.saturating_sub(self.forgotten.entries) as usize;
                    &self.entries[..end.min(self.entries.len())]
                }
                _ => &[],
            }
        }

        /// Every committed link, the forgotten ones included, in order.
        pub fn committed_links(&self) -> impl Iterator<Item = &Link> + '_ {
            self.forgotten.links.iter().map(|(_, link)| link).chain(
                self.committed().iter().filter_map(|entry| match entry {
                    Entry::Link(link) => Some(link),
                    Entry::Record(_) => None,
                }),
            )
        }

        /// Committed records with their virtual positions, from the first
        /// retained one.
        pub fn committed_records(&self) -> impl Iterator<Item = (Lsn, usize, &Record<Body>)> + '_ {
            let first = self.first_position().0;
            self.committed()
                .iter()
                .enumerate()
                .filter_map(|(index, entry)| match entry {
                    Entry::Record(record) => Some((index, record)),
                    Entry::Link(_) => None,
                })
                .zip(first + 1..)
                .map(|((index, record), at)| (Lsn(at), index, record))
        }

        pub fn ensemble(&self) -> Vec<KeeperId> {
            let Life::Live(state) = &self.meta else {
                return Vec::new();
            };
            state
                .genesis
                .members
                .iter()
                .map(|(member, _)| member.keeper)
                .collect()
        }

        pub fn history_chain(&self) -> io::Result<Chain> {
            let Life::Live(state) = &self.meta else {
                return Err(invalid("copy has no committed log"));
            };
            let (head, cutting_link) = self.committed_cut();
            Chain::new(&state.genesis, self.committed_links(), head, cutting_link)
                .map_err(io::Error::other)
        }

        pub fn apply(
            &mut self,
            delta: Delta<Body>,
            certified: Option<Certified>,
        ) -> io::Result<()> {
            match delta {
                Delta::None => return Ok(()),
                Delta::Join(state) => {
                    self.last_masking = state.genesis.masking_base();
                    self.meta = Life::Live(state);
                    self.forgotten = Forgotten::default();
                }
                delta => {
                    let first = self.first_position().0;
                    let forgotten_entries = self.forgotten.entries;
                    let Life::Live(state) = &mut self.meta else {
                        unreachable!("kernel mutation requires a live copy")
                    };
                    match delta {
                        Delta::Promise(b) => state.promised = Some(b),
                        Delta::Accept {
                            start,
                            entries,
                            synced,
                            cut,
                            floor,
                        } => {
                            // A forgotten prefix is committed: an Accept never
                            // rewrites it.
                            let local = start
                                .checked_sub(forgotten_entries)
                                .ok_or_else(|| invalid("LKKEEP06 Accept below the forgotten prefix"))?
                                as usize;
                            self.entries.truncate(local);
                            // CONTRACT §5a: raise `last_masking` by the
                            // masking bodies at their virtual positions.
                            let mut at = first
                                + self
                                    .entries
                                    .iter()
                                    .filter(|entry| matches!(entry, Entry::Record(_)))
                                    .count() as u64;
                            for entry in &entries {
                                if let Entry::Record(record) = entry {
                                    at += 1;
                                    if matches!(record, Record::Payload(body) if body.masking) {
                                        self.last_masking = self.last_masking.max(Lsn(at));
                                    }
                                }
                            }
                            self.entries.extend(entries);
                            self.packed.truncate(local);
                            state.synced = synced;
                            state.cut = cut;
                            state.floor = floor;
                        }
                        Delta::Trim { floor } => state.floor = floor,
                        Delta::None | Delta::Join(_) => unreachable!("handled above"),
                    };
                    let mut at = first;
                    for (index, entry) in self.entries.iter_mut().enumerate() {
                        if let Entry::Record(record) = entry {
                            at += 1;
                            if at >= state.floor.0 {
                                break;
                            }
                            if let Some(extent) = self.packed.get_mut(index) {
                                *extent = None;
                            }
                            if let Record::Payload(body) = record {
                                *record = Record::Leaf(Leaf::new(&body.bytes, body.masking).payload_sha256);
                            }
                        }
                    }
                }
            }
            if let Some(certified) = certified {
                let chain = self.history_chain()?;
                self.store.certified.store_certified(&chain, certified);
            }
            Ok(())
        }

        /// `forget_leaves(s, through)`: drop the retained prefix of records at
        /// or below virtual position `through`, keeping links and the
        /// frontier. Admissibility was checked by the kernel before logging.
        pub fn forget_leaves(&mut self, through: Lsn) -> io::Result<()> {
            let Life::Live(state) = &self.meta else {
                return Err(invalid("LKKEEP06 forget on a copy that is not live"));
            };
            let cut_local = state.cut.saturating_sub(self.forgotten.entries) as usize;
            let mut at = self.first_position().0;
            let mut drop = 0;
            let mut frontier = self.forgotten.frontier.clone();
            let mut records = self.forgotten.records;
            let mut links = Vec::new();
            for (index, entry) in self.entries[..cut_local.min(self.entries.len())]
                .iter()
                .enumerate()
            {
                match entry {
                    Entry::Record(record) => {
                        if at + 1 > through.0 {
                            break;
                        }
                        at += 1;
                        records += 1;
                        frontier.push(
                            Leaf {
                                payload_sha256: record_leaf(record),
                            }
                            .hash(),
                        );
                    }
                    Entry::Link(link) => {
                        links.push((self.forgotten.entries + index as u64, link.clone()));
                    }
                }
                drop = index + 1;
            }
            // Links after the last dropped record stay in `entries`.
            while let Some((index, _)) = links.last() {
                if (*index - self.forgotten.entries) as usize >= drop {
                    links.pop();
                } else {
                    break;
                }
            }
            self.entries.drain(..drop);
            let packed = drop.min(self.packed.len());
            self.packed.drain(..packed);
            self.forgotten.entries += drop as u64;
            self.forgotten.records = records;
            self.forgotten.links.extend(links);
            self.forgotten.frontier = frontier;
            Ok(())
        }

        /// Extend the derived ledger when the committed cut grows. A later trim
        /// can run from the reserve without writing a leaf for every removed record.
        pub fn prepare_leaves(
            &self,
            stream: StreamId,
            delta: &Delta<Body>,
        ) -> io::Result<Option<LeafFill>> {
            let Life::Live(state) = &self.meta else {
                return Ok(None);
            };
            let base = state.genesis.base.0;
            let (start, entries, cut, floor) = match delta {
                Delta::Accept {
                    start,
                    entries,
                    cut,
                    floor,
                    ..
                } => (*start, entries.as_slice(), *cut, *floor),
                Delta::Trim { floor } => {
                    let head = self.committed_cut().0;
                    return if ledger_complete(head.0 + 1, floor.0) {
                        Ok(None)
                    } else {
                        Err(invalid("LKKEEP06 trim exceeds leaf coverage"))
                    };
                }
                _ => return Ok(None),
            };
            let local_start = start.saturating_sub(self.forgotten.entries) as usize;
            let head = self.committed_cut().0.0;
            let mut position = head + 1;
            let mut values = Vec::new();
            let skip = state.cut.saturating_sub(self.forgotten.entries) as usize;
            let take = cut.saturating_sub(self.forgotten.entries) as usize;
            for entry in self.entries[..local_start.min(self.entries.len())]
                .iter()
                .chain(entries)
                .take(take)
                .skip(skip)
            {
                if let Entry::Record(record) = entry {
                    values.push(record_leaf(record));
                    position += 1;
                }
            }
            if !ledger_complete(position, floor.0) {
                return Err(invalid("LKKEEP06 leaf gap below the planned floor"));
            }
            if values.is_empty() {
                return Ok(None);
            }
            // The ledger numbers leaves per segment tree, from 1.
            Ok(Some(LeafFill {
                stream,
                forgotten: self.forgotten.records,
                previous: head - base,
                values,
            }))
        }

        /// Retained committed leaves, after the forgotten prefix.
        pub fn retained_leaves(&self) -> impl Iterator<Item = Digest> + '_ {
            self.committed().iter().filter_map(|entry| match entry {
                Entry::Record(record) => Some(record_leaf(record)),
                Entry::Link(_) => None,
            })
        }

        pub fn material_complete(&self) -> bool {
            let Life::Live(state) = &self.meta else {
                return true;
            };
            let mut position = self.first_position().0 + 1;
            for entry in &self.entries {
                if let Entry::Record(record) = entry {
                    if !record_material_present(
                        position,
                        state.floor.0,
                        matches!(record, Record::Payload(_)),
                    ) {
                        return false;
                    }
                    position += 1;
                }
            }
            ledger_complete(position, state.floor.0)
        }

        /// The committed virtual head and committed link count.
        pub fn committed_cut(&self) -> (Lsn, LinkIndex) {
            let mut head = self.first_position().0;
            let mut links = self.forgotten.links.len() as u64;
            for entry in self.committed() {
                match entry {
                    Entry::Record(_) => head += 1,
                    Entry::Link(_) => links += 1,
                }
            }
            (Lsn(head), LinkIndex(links))
        }
    }

    pub(in crate::stream::keeper) fn record_leaf(record: &Record<Body>) -> Digest {
        match record {
            Record::Payload(body) => Leaf::new(&body.bytes, body.masking).payload_sha256,
            Record::Leaf(leaf) => *leaf,
        }
    }
}
#[cfg(not(verus_keep_ghost))]
pub(super) use keeper_kernel::{Images, StoredEntry, record_leaf};
