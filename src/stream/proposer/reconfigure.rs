//! A learner's catch-up for writer-driven reconfiguration
//! (`writer-driven-endgame.md`, section 5.3, step 3).
//!
//! The learner holds the chain through the authority it joined with. The
//! catch-up syncs it from the floor to the committed head the lane started
//! at: the records come in chunks, the committed links it lacks travel before
//! the records they precede, and the leaves below the floor ride on leading
//! chunks so that the completing chunk installs them under the certified head
//! the learner holds. Its lane then receives every new entry.

use journal_contract::{Epoch, Lsn, StreamId};

use crate::stream::{
    timed::Entry,
    wire::{self, Leaf, Link, LinkIndex, Request, Retained},
};

/// Leaves per Sync chunk: well inside one frame.
pub(in crate::stream) const LEAVES_PER_SYNC: usize = 65_536;

/// The Sync chunks of one catch-up.
pub(in crate::stream) struct CatchUp {
    stream: StreamId,
    epoch: Epoch,
    retained: Retained,
    /// The committed head the learner is synced through.
    head: Lsn,
    /// The committed links from link 1.
    links: Vec<Link>,
    /// The newest link the learner holds or was sent.
    sent: LinkIndex,
    /// The learner's committed head before the catch-up.
    held_head: Lsn,
    /// The position of the next record to send.
    next: Lsn,
}

impl CatchUp {
    /// Sync a learner that holds links through `held` and records through
    /// `held_head` from `floor` through `head`. `links` are the committed
    /// links from link 1.
    pub(in crate::stream) fn new(
        stream: StreamId,
        epoch: Epoch,
        retained: Retained,
        head: Lsn,
        links: Vec<Link>,
        held: LinkIndex,
        held_head: Lsn,
    ) -> Self {
        Self {
            stream,
            epoch,
            retained,
            head,
            links,
            sent: held,
            held_head,
            next: retained.floor,
        }
    }

    /// The position of the next record to send.
    pub(in crate::stream) fn next(&self) -> Lsn {
        self.next
    }

    /// Whether every record through the head was sent.
    pub(in crate::stream) fn done(&self) -> bool {
        self.next > self.head
    }

    /// The committed link of the publication cut at `head`.
    fn cut(&self, head: Lsn) -> LinkIndex {
        self.links
            .iter()
            .filter(|link| link.at <= head)
            .map(|link| link.index)
            .max()
            .unwrap_or_default()
    }

    /// An incomplete chunk that carries only `leaves`, below the floor and
    /// before the completing chunk's, and the links before the next record.
    pub(in crate::stream) fn leaves(&mut self, leaves: Vec<Leaf>) -> Request {
        self.build(Vec::new(), leaves, false)
    }

    /// The next chunk: `records` from the next position, the links the
    /// learner lacks before each of them, and `leaves`. The completing chunk
    /// carries the records through the head and every remaining link, and
    /// installs the history.
    pub(in crate::stream) fn chunk(&mut self, records: Vec<Entry>, leaves: Vec<Leaf>) -> Request {
        self.build(records, leaves, true)
    }

    fn build(&mut self, records: Vec<Entry>, leaves: Vec<Leaf>, may_complete: bool) -> Request {
        let from = self.next;
        let mut cursor = Lsn(from.0 - 1);
        let mut entries = Vec::new();
        let mut run = Vec::new();
        let links = |sent: &mut LinkIndex, cursor: Lsn, entries: &mut Vec<wire::Entry>| {
            let held = *sent;
            for link in self.links.iter().filter(|link| link.index > held) {
                if link.at > cursor {
                    break;
                }
                entries.push(wire::Entry::Link(link.clone()));
                *sent = link.index;
            }
        };
        let mut sent = self.sent;
        links(&mut sent, cursor, &mut entries);
        for record in records {
            cursor = Lsn(cursor.0 + 1);
            match record {
                Entry::Ordinary(bytes) => run.push(bytes),
                Entry::Timed { evidence, payload } => {
                    if !run.is_empty() {
                        entries.push(wire::Entry::Records(std::mem::take(&mut run)));
                    }
                    entries.push(wire::Entry::Timed { evidence, payload });
                }
            }
            if self
                .links
                .iter()
                .any(|link| link.index > sent && link.at == cursor)
            {
                if !run.is_empty() {
                    entries.push(wire::Entry::Records(std::mem::take(&mut run)));
                }
                links(&mut sent, cursor, &mut entries);
            }
        }
        if !run.is_empty() {
            entries.push(wire::Entry::Records(run));
        }
        self.sent = sent;
        self.next = Lsn(cursor.0 + 1);
        let complete = may_complete && self.done();
        let head = if complete {
            self.head
        } else {
            Lsn(self.retained.floor.0 - 1).max(self.held_head)
        };
        Request::Sync {
            stream: self.stream,
            epoch: self.epoch,
            floor: self.retained.floor,
            bookmark: self.retained.bookmark,
            replay: self.retained.replay,
            from,
            entries,
            leaves,
            head,
            chain_head: self.cut(head),
            complete,
            certified: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use journal_contract::Identity;
    use journal_history::LinkKind;

    use super::*;

    fn seal(index: u64, at: u64) -> Link {
        Link {
            stream: StreamId(7),
            index: LinkIndex(index),
            previous: [0; 32],
            epoch: Epoch(index),
            at: Lsn(at),
            kind: LinkKind::Seal {
                proposal: 1,
                identity: Identity::from_static("urn:logkeeper:client:test"),
            },
        }
    }

    fn records(values: &[&'static str]) -> Vec<Entry> {
        values
            .iter()
            .map(|value| Entry::Ordinary(Bytes::from_static(value.as_bytes())))
            .collect()
    }

    #[test]
    fn links_travel_before_the_records_they_precede_and_the_last_chunk_installs() {
        // Link 1 at 0 is held from the join; links 2 at 1 and 3 at 3 are not.
        let links = vec![seal(1, 0), seal(2, 1), seal(3, 3)];
        let mut catch_up = CatchUp::new(
            StreamId(7),
            Epoch(3),
            Retained::unmarked(Lsn(1)),
            Lsn(3),
            links,
            LinkIndex(1),
            Lsn(0),
        );
        let Request::Sync {
            from,
            entries,
            head,
            chain_head,
            complete,
            ..
        } = catch_up.chunk(records(&["a", "b"]), Vec::new())
        else {
            unreachable!()
        };
        assert_eq!(
            (from, head, chain_head, complete),
            (Lsn(1), Lsn(0), LinkIndex(1), false)
        );
        assert_eq!(
            entries,
            [
                wire::Entry::Records(vec![Bytes::from_static(b"a")]),
                wire::Entry::Link(seal(2, 1)),
                wire::Entry::Records(vec![Bytes::from_static(b"b")]),
            ]
        );
        let Request::Sync {
            from,
            entries,
            head,
            chain_head,
            complete,
            ..
        } = catch_up.chunk(records(&["c"]), Vec::new())
        else {
            unreachable!()
        };
        assert_eq!(
            (from, head, chain_head, complete),
            (Lsn(3), Lsn(3), LinkIndex(3), true)
        );
        assert_eq!(
            entries,
            [
                wire::Entry::Records(vec![Bytes::from_static(b"c")]),
                wire::Entry::Link(seal(3, 3)),
            ]
        );
    }

    #[test]
    fn a_fully_trimmed_stream_installs_its_links_alone() {
        let links = vec![seal(1, 0), seal(2, 4)];
        let mut catch_up = CatchUp::new(
            StreamId(7),
            Epoch(2),
            Retained::unmarked(Lsn(5)),
            Lsn(4),
            links,
            LinkIndex(0),
            Lsn(0),
        );
        assert!(catch_up.done());
        let Request::Sync {
            from,
            entries,
            head,
            chain_head,
            complete,
            ..
        } = catch_up.chunk(Vec::new(), Vec::new())
        else {
            unreachable!()
        };
        assert_eq!(
            (from, head, chain_head, complete),
            (Lsn(5), Lsn(4), LinkIndex(2), true)
        );
        assert_eq!(
            entries,
            [wire::Entry::Link(seal(1, 0)), wire::Entry::Link(seal(2, 4))]
        );
    }
}
