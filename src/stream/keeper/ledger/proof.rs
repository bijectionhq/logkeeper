//! A proof reads the durable leaf prefix and hashes only the subtrees the
//! reply needs. The WAL loop advances it a slice at a time.

use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    ops::Range,
    path::PathBuf,
};

use journal_history::{
    Leaf, TreeHead,
    merkle::{Frontier, consistency_ranges, inclusion_ranges},
};

use super::{
    Ledger, RECORD_BYTES, certified_suffix, decode_leaf, file_name, invalid, leaf_of, read_leaves,
};
use crate::stream::{
    keeper::state::{ExtentReader, Stream},
    wire::{Digest, Lsn, Refusal, Reply, Request, StreamId},
};

const LEAVES_PER_SLICE: u64 = 256;
// A single record can exceed this budget, up to the keeper's configured limit.
const RETAINED_BYTES_PER_SLICE: usize = 256 * 1024;

#[derive(Clone, Copy)]
pub(in crate::stream::keeper) enum ProofQuery {
    Path { at: Lsn, size: Lsn },
    Consistency { earlier: Lsn, later: Lsn },
}

impl ProofQuery {
    pub(in crate::stream::keeper) fn of(request: &Request) -> Option<(StreamId, Self)> {
        match *request {
            Request::Path { stream, at, size } => Some((stream, Self::Path { at, size })),
            Request::Consistency {
                stream,
                earlier,
                later,
            } => Some((stream, Self::Consistency { earlier, later })),
            _ => None,
        }
    }

    fn ranges(self) -> Option<(u64, Vec<Range<u64>>)> {
        match self {
            Self::Path { at, size } => Some((size.0, inclusion_ranges(at, size.0).ok()?)),
            Self::Consistency { earlier, later } => {
                Some((later.0, consistency_ranges(earlier.0, later.0).ok()?))
            }
        }
    }
}

/// A read-only snapshot of the cuts the request may use. Between slices the
/// ledger can grow and retained committed records can move into it on trim.
/// A suffix beyond the published head is usable only if it hashes to the
/// exact certificate observed when the request was admitted.
pub(in crate::stream::keeper) struct Proof {
    pub stream: StreamId,
    query: ProofQuery,
    target: Option<u64>,
    head: u64,
    floor: u64,
    certified: Option<TreeHead>,
    certification: Frontier,
    path: PathBuf,
    stored: Option<u64>,
    disk_through: u64,
    through: u64,
    scanned: u64,
    subtrees: Subtrees,
    leaf: Option<Leaf>,
    earlier: Frontier,
}

impl Ledger {
    pub(in crate::stream::keeper) fn proof(
        &self,
        stream: StreamId,
        state: Option<&Stream>,
        query: ProofQuery,
    ) -> Result<Proof, Refusal> {
        let state = live(state)?;
        let head = state.view.head.0;
        let (requested, ranges) = match query.ranges() {
            Some((size, ranges)) => (Some(size), ranges),
            None => (None, Vec::new()),
        };
        // A cut within the local head does not need the suffix. AboveHead
        // refusals, including malformed cuts, report the last provable head.
        let certified = requested
            .is_none_or(|size| size > head)
            .then(|| certified_suffix(stream, state))
            .flatten();
        if certified.is_none() && requested.is_none_or(|size| size > head) {
            return Err(Refusal::AboveHead { head: Lsn(head) });
        }
        let provable = certified.map_or(head, |certified| certified.size);
        let target = requested.filter(|&size| size <= provable);
        let file = self.files.get(&stream);
        let stored = file.map(|file| file.ingested.min(head));
        // When only the certified head is needed for a refusal, the current
        // committed frontier can supply the prefix without reading it again.
        let certification = file
            .filter(|file| file.ingested == head && target.is_none())
            .map(|file| file.frontiers.history.clone())
            .unwrap_or_default();
        let scanned = match (target, query) {
            (None, _) => certification.size(),
            (
                Some(size),
                ProofQuery::Consistency {
                    earlier: Lsn(0), ..
                },
            ) if certified.is_none() => stored.unwrap_or(0).min(size),
            (Some(_), _) => 0,
        };
        Ok(Proof {
            stream,
            query,
            target,
            head,
            floor: state.view.floor.0,
            certified,
            certification,
            path: self.directory.join(file_name(stream, "leaves")),
            stored,
            disk_through: stored.unwrap_or(head),
            through: certified.map(|head| head.size).or(target).unwrap_or(0),
            scanned,
            subtrees: Subtrees::new(if target.is_some() { ranges } else { Vec::new() }),
            leaf: None,
            earlier: Frontier::default(),
        })
    }
}

impl Proof {
    /// Return None when another slice is needed. Open the leaf file for one
    /// slice at a time so a pending proof cannot pin files across erasure.
    pub(in crate::stream::keeper) fn advance(
        &mut self,
        state: Option<&Stream>,
        reader: &mut ExtentReader,
    ) -> io::Result<Option<Reply>> {
        let state = match live(state) {
            Ok(state) => state,
            Err(refusal) => return Ok(Some(Reply::Refused(refusal))),
        };
        let mut disk = if self.scanned < self.through.min(self.disk_through) {
            self.open_leaves()?
        } else {
            None
        };
        let end = self
            .through
            .min(self.scanned.saturating_add(LEAVES_PER_SLICE));
        let mut retained_bytes = 0;
        while self.scanned < end {
            let at = self.scanned + 1;
            let leaf = match disk.as_mut().filter(|_| at <= self.disk_through) {
                Some(file) => self.next_stored(file, at)?,
                None => None,
            };
            let leaf = if let Some(leaf) = leaf {
                leaf
            } else if at < self.floor {
                return Ok(Some(self.reply()));
            } else if let Some(record) = state.record(Lsn(at)) {
                let bytes = record.len();
                if retained_bytes != 0 && retained_bytes + bytes > RETAINED_BYTES_PER_SLICE {
                    break;
                }
                retained_bytes += bytes.max(1);
                match leaf_of(state, self.stream, Lsn(at), reader) {
                    Ok(leaf) if leaf.valid() => leaf,
                    Ok(_) => return Err(invalid("invalid leaf derived from retained record")),
                    Err(_) if at > self.head => return Ok(Some(self.reply())),
                    Err(error) => return Err(error),
                }
            } else if at > self.head {
                return Ok(Some(self.reply()));
            } else if Lsn(at) < state.view.floor {
                // A concurrent trim can move a leaf that was retained when
                // the proof started. Sync may skip it, in which case retry.
                read_leaves(&self.path, self.stream, at, at)?
                    .pop()
                    .ok_or_else(|| invalid("missing history leaf after trim"))?
            } else {
                return Err(invalid("missing retained record for its leaf"));
            };
            self.push(leaf);
        }
        Ok((self.scanned == self.through).then(|| self.reply()))
    }

    fn open_leaves(&mut self) -> io::Result<Option<BufReader<File>>> {
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if self.stored.is_none() && error.kind() == io::ErrorKind::NotFound => {
                self.disk_through = 0;
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        let offset = self
            .scanned
            .checked_mul(RECORD_BYTES as u64)
            .ok_or_else(|| invalid("invalid history ledger offset"))?;
        file.seek(SeekFrom::Start(offset))?;
        Ok(Some(BufReader::new(file)))
    }

    fn next_stored(&mut self, file: &mut BufReader<File>, at: u64) -> io::Result<Option<Leaf>> {
        let mut bytes = [0; RECORD_BYTES];
        let leaf = match file.read_exact(&mut bytes) {
            Ok(()) => decode_leaf(self.stream, &bytes).filter(|leaf| leaf.at.0 == at),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof && self.stored.is_none() => {
                None
            }
            Err(error) => return Err(error),
        };
        if leaf.is_none() {
            if self.stored.is_some() {
                return Err(invalid("damaged history ledger"));
            }
            // Same recovery rule as load: a damaged suffix can be derived
            // again from retained records, or remains a gap below the floor.
            self.disk_through = at - 1;
        }
        Ok(leaf)
    }

    fn push(&mut self, leaf: Leaf) {
        let index = self.scanned;
        self.scanned += 1;
        if self.target.is_some()
            && matches!(self.query, ProofQuery::Path { at, .. } if at == leaf.at)
        {
            self.leaf = Some(leaf);
        }
        let earlier = self.target.is_some()
            && matches!(self.query, ProofQuery::Consistency { earlier, .. } if leaf.at <= earlier);
        let certify = self.certified.is_some() && leaf.at.0 > self.certification.size();
        let subtree = self.subtrees.contains(index);
        if earlier || certify || subtree {
            let hash = leaf.hash();
            if earlier {
                self.earlier.push(hash);
            }
            if certify {
                self.certification.push(hash);
            }
            if subtree {
                self.subtrees.push(index, hash);
            }
        }
    }

    fn reply(&mut self) -> Reply {
        let head = self
            .certified
            .filter(|head| {
                self.certification.size() == head.size && self.certification.root() == head.root
            })
            .map_or(self.head, |head| head.size);
        let Some(size) = self.target.filter(|&size| size <= head) else {
            return Reply::Refused(Refusal::AboveHead { head: Lsn(head) });
        };
        if size > self.scanned {
            return Reply::Refused(Refusal::Gap {
                head: Lsn(self.scanned),
            });
        }
        let path = std::mem::take(&mut self.subtrees.roots);
        match self.query {
            ProofQuery::Path { .. } => Reply::Path {
                leaf: self.leaf.expect("proof scanned through the requested leaf"),
                path,
            },
            ProofQuery::Consistency { .. } => Reply::Consistency {
                root: self.earlier.root(),
                path,
            },
        }
    }
}

fn live(state: Option<&Stream>) -> Result<&Stream, Refusal> {
    let state = state.ok_or(Refusal::NotFound)?;
    if state.deleted {
        return Err(Refusal::Deleted);
    }
    if state.departed {
        return Err(Refusal::Departed);
    }
    Ok(state)
}

/// Siblings are disjoint. Hash one at a time in leaf order, then return
/// their roots in proof order. Memory is bounded by the height of the tree.
struct Subtrees {
    ranges: std::vec::IntoIter<(usize, Range<u64>)>,
    current: Option<(usize, Range<u64>)>,
    frontier: Frontier,
    roots: Vec<Digest>,
}

impl Subtrees {
    fn new(ranges: Vec<Range<u64>>) -> Self {
        let roots = vec![[0; 32]; ranges.len()];
        let mut sorted: Vec<_> = ranges.into_iter().enumerate().collect();
        sorted.sort_unstable_by_key(|(_, range)| range.start);
        let mut ranges = sorted.into_iter();
        let current = ranges.next();
        Self {
            ranges,
            current,
            frontier: Frontier::default(),
            roots,
        }
    }

    fn contains(&self, index: u64) -> bool {
        self.current
            .as_ref()
            .is_some_and(|(_, range)| range.contains(&index))
    }

    fn push(&mut self, index: u64, hash: Digest) {
        let (out, range) = self.current.as_ref().expect("active proof subtree");
        self.frontier.push(hash);
        if index + 1 == range.end {
            self.roots[*out] = std::mem::take(&mut self.frontier).root();
            self.current = self.ranges.next();
        }
    }
}
