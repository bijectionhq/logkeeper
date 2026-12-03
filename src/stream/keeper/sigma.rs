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
#[cfg_attr(test, derive(Clone))]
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
    use bytes::Bytes;
    use journal_history::{
        Digest, LinkIndex, Lsn,
        attest::Leaf,
        kernel::{
            Entry, Genesis,
            authority::{cut_of, gov},
        },
    };

    use crate::stream::keeper::{
        chain::authenticated::Chain,
        kernel::{Delta, Life, LogEntry, LogView, Record},
        ledger::LeafFill,
        life::Image,
        plan::ledger_complete,
    };
    use crate::stream::{codec::invalid, kwire::Certified, wire::KeeperId};
    use std::{cell::RefCell, io};

    pub(in crate::stream::keeper) type StoredEntry = Entry<Record<Bytes>>;
    pub(in crate::stream::keeper) type Images = HashMap<StreamId, Image>;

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
        type Payload = Bytes;

        fn len(&self) -> u64 {
            self.image.entries.len() as u64
        }

        fn entry_at(&self, index: u64) -> Option<LogEntry<'_, Bytes>> {
            self.image.entries.as_slice().entry_at(index)
        }

        fn same_payload(&self, index: u64, bytes: &[u8]) -> bool {
            let Some(index) = usize::try_from(index).ok() else {
                return false;
            };
            match self.image.payload(index) {
                Ok(Some(old)) => old.as_ref() == bytes,
                Ok(None) => false,
                Err(error) => {
                    self.fault.replace(Some(error));
                    false
                }
            }
        }
    }

    impl Image {
        pub fn pack_view(&self) -> PackView<'_> {
            PackView {
                image: self,
                fault: RefCell::new(None),
            }
        }

        pub fn payload(&self, index: usize) -> io::Result<Option<Bytes>> {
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
                Life::Departed(_) => self.store.departed_genesis.as_ref(),
                Life::Absent | Life::Gone => None,
            }
        }

        pub fn committed(&self) -> &[StoredEntry] {
            match &self.meta {
                Life::Live(state) => &self.entries[..state.cut as usize],
                _ => &[],
            }
        }

        pub fn ensemble(&self) -> Vec<KeeperId> {
            let Life::Live(state) = &self.meta else {
                return Vec::new();
            };
            gov(&state.genesis, &self.entries, state.cut)
                .into_iter()
                .map(|(member, _)| member.keeper)
                .collect()
        }

        pub fn history_chain(&self) -> io::Result<Chain> {
            let Life::Live(state) = &self.meta else {
                return Err(invalid("copy has no committed log"));
            };
            let (head, cutting_link) = self.committed_cut();
            let links = self.committed().iter().filter_map(|entry| match entry {
                Entry::Link(link) => Some(link),
                Entry::Record(_) => None,
            });
            Chain::new(&state.genesis, links, head, cutting_link).map_err(io::Error::other)
        }

        pub fn apply(
            &mut self,
            delta: Delta<Bytes>,
            certified: Option<Certified>,
        ) -> io::Result<()> {
            match delta {
                Delta::None => return Ok(()),
                Delta::Join(state) => self.meta = Life::Live(state),
                Delta::Depart { chain, .. } => {
                    self.store.departed_genesis = self.genesis().cloned();
                    self.meta = Life::Departed(chain);
                    self.entries.clear();
                    self.packed.clear();
                }
                delta => {
                    let Life::Live(state) = &mut self.meta else {
                        unreachable!("kernel mutation requires a live copy")
                    };
                    match delta {
                        Delta::Promise(ballot) => state.promised = Some(ballot),
                        Delta::Accept {
                            start,
                            entries,
                            synced,
                            cut,
                            floor,
                        } => {
                            self.entries.truncate(start as usize);
                            self.entries.extend(entries);
                            self.packed.truncate(start as usize);
                            state.synced = synced;
                            state.cut = cut;
                            state.floor = floor;
                        }
                        Delta::Trim { floor } => state.floor = floor,
                        _ => unreachable!("handled above"),
                    };
                    let mut at = 0;
                    for (index, entry) in self.entries.iter_mut().enumerate() {
                        if let Entry::Record(record) = entry {
                            at += 1;
                            if at >= state.floor.0 {
                                break;
                            }
                            if let Some(extent) = self.packed.get_mut(index) {
                                *extent = None;
                            }
                            if let Record::Payload(bytes) = record {
                                *record = Record::Leaf(Leaf::new(bytes).payload_sha256);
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

        /// Extend the derived ledger when the committed cut grows. A later trim
        /// can run from the reserve without writing a leaf for every removed record.
        pub fn prepare_leaves(
            &self,
            stream: StreamId,
            delta: &Delta<Bytes>,
        ) -> io::Result<Option<LeafFill>> {
            let Life::Live(state) = &self.meta else {
                return Ok(None);
            };
            let (start, entries, cut, floor) = match delta {
                Delta::Accept {
                    start,
                    entries,
                    cut,
                    floor,
                    ..
                } => (*start as usize, entries.as_slice(), *cut, *floor),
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
            let head = self.committed_cut().0.0;
            let mut position = head + 1;
            let mut values = Vec::new();
            for entry in self.entries[..start]
                .iter()
                .chain(entries)
                .take(cut as usize)
                .skip(state.cut as usize)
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
            Ok(Some(LeafFill {
                stream,
                previous: head,
                values,
            }))
        }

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
            let mut position = 1;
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

        pub fn committed_cut(&self) -> (Lsn, LinkIndex) {
            let entries = self.committed();
            cut_of(entries, entries.len() as u64)
        }
    }

    pub(in crate::stream::keeper) fn record_leaf(record: &Record<Bytes>) -> Digest {
        match record {
            Record::Payload(bytes) => Leaf::new(bytes).payload_sha256,
            Record::Leaf(leaf) => *leaf,
        }
    }
}
#[cfg(not(verus_keep_ghost))]
pub(super) use keeper_kernel::{Images, StoredEntry, record_leaf};
