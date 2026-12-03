//! The verifying reader (AR1, AR4, AR5): repair, restore, forgetting and the
//! session's archive cut (`View.archived`).
//!
//! Nothing read from the archive is trusted (EA3). A leaves slice counts only
//! if its content matches its name's tag, it starts where the verified
//! prefix ends, its links chain from the verified link tip, and a
//! `Committed` certificate under the segment's members signs the Merkle root
//! of every leaf from the segment's base through the slice's end (A-keys(f)).
//! Among several objects for one range, the first that verifies wins, so a
//! squatter only costs reads.
//!
//! The segment genesis a verification starts from is the caller's: the
//! session's walk, a predecessor's verified `Extend`, or an authority proof.
//! A terminal verifies under that genesis's members; its `Extend` must
//! satisfy `extend_ok`, so `locate_from_archive` follows only segments the
//! previous segment's quorum named.

use std::io;

use bytes::Bytes;
use journal_history::attest::{Certificate, Leaf, Link as Envelope, verify_certificate};
use journal_history::kernel::{Genesis, LinkKind, authority};
use journal_history::{Digest, LinkIndex, Lsn, StreamId};

use super::frontier::Frontier;
use super::names::{
    SliceKind, content_tag, parse_slice, parse_terminal, slice_cursor, slice_prefix,
    terminal_prefix,
};
use super::object::{LeavesSlice, decode_leaves, decode_records, decode_terminal};
use super::plan::{SegmentCut, log_cut};
use super::{Archive, invalid};

/// A segment's verified archived prefix.
#[derive(Clone, Debug)]
pub(super) struct Cursor {
    genesis: Genesis,
    segment: StreamId,
    /// Leaves over `(base, through]` verified.
    through: Lsn,
    frontier: Frontier,
    /// `digests[i]` is link `i`'s digest; `digests[0]` the genesis digest.
    digests: Vec<Digest>,
    links: Vec<Envelope>,
    /// Highest link index bound by a verified certificate.
    links_certified: LinkIndex,
    /// Every verified leaf, when the caller restores (snapshot mode).
    leaves: Option<Vec<Leaf>>,
    certificate: Option<Certificate>,
}

impl Cursor {
    fn new(genesis: &Genesis, keep_leaves: bool) -> io::Result<Self> {
        let digest = genesis.digest().map_err(|_| invalid("unencodable genesis"))?;
        let segment = genesis
            .stream_id()
            .map_err(|_| invalid("unencodable genesis"))?;
        Ok(Self {
            genesis: genesis.clone(),
            segment,
            through: genesis.base,
            frontier: Frontier::default(),
            digests: vec![digest],
            links: Vec::new(),
            links_certified: LinkIndex(0),
            leaves: keep_leaves.then(Vec::new),
            certificate: None,
        })
    }

    /// Verifies `slice` as the next one and applies it; `false` leaves the
    /// cursor unchanged.
    fn advance(&mut self, slice: &LeavesSlice) -> bool {
        if slice.segment != self.segment
            || slice.from != self.through
            || slice.to <= slice.from
            || slice.leaves.len() as u64 != slice.to.0 - slice.from.0
        {
            return false;
        }
        let mut digests = Vec::with_capacity(slice.links.len());
        let mut tip = *self.digests.last().expect("genesis digest");
        let mut next = self.digests.len() as u64;
        for link in &slice.links {
            if link.stream != self.segment
                || link.index != LinkIndex(next)
                || link.previous != tip
                || link.entry.at < slice.from
                || link.entry.at >= slice.to
            {
                return false;
            }
            let Ok(digest) = link.digest() else {
                return false;
            };
            digests.push(digest);
            tip = digest;
            next += 1;
        }
        let mut frontier = self.frontier.clone();
        for leaf in &slice.leaves {
            frontier.push(leaf.hash());
        }
        let statement = slice.certificate.statement;
        // The certificate's link index covers at least every link before
        // the slice's last record; when it names a known link, its digest
        // must match.
        let last = next - 1;
        let links_ok = match statement.link.0.cmp(&last) {
            std::cmp::Ordering::Less => false,
            std::cmp::Ordering::Equal => {
                let known = self.digests.len() as u64;
                let digest = if last < known {
                    self.digests[last as usize]
                } else {
                    digests[(last - known) as usize]
                };
                statement.digest == digest
            }
            std::cmp::Ordering::Greater => true,
        };
        if statement.stream != self.segment
            || statement.size != slice.to.0
            || statement.root != frontier.root()
            || !links_ok
            || verify_certificate(&self.genesis.members, &statement, &slice.certificate.shares)
                .is_err()
        {
            return false;
        }
        self.through = slice.to;
        self.frontier = frontier;
        self.digests.extend(digests);
        self.links.extend(slice.links.iter().cloned());
        if statement.link.0 == last {
            self.links_certified = statement.link;
        }
        if let Some(leaves) = &mut self.leaves {
            leaves.extend_from_slice(&slice.leaves);
        }
        self.certificate = Some(slice.certificate.clone());
        true
    }
}

/// A segment's terminal, verified from the archive (AR5): a certificate of
/// the segment's members covers a link chain holding the terminal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VerifiedTerminal {
    segment: StreamId,
    at: Lsn,
    epoch: u64,
    next: Option<Genesis>,
    /// `End{dispose}`; `false` for an `Extend`.
    dispose: bool,
    certificate: Certificate,
}

impl VerifiedTerminal {
    pub fn segment(&self) -> StreamId {
        self.segment
    }

    /// The segment's virtual end.
    pub fn at(&self) -> Lsn {
        self.at
    }

    /// The epoch of the terminal link (`next.prev.epoch_floor` for an extend).
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// The successor named by a certified `Extend`; `None` for `End`.
    pub fn next(&self) -> Option<&Genesis> {
        self.next.as_ref()
    }

    pub fn ended(&self) -> bool {
        self.next.is_none()
    }

    /// The terminal is `End{dispose: true}`: the log's final deletion grant.
    pub fn disposes(&self) -> bool {
        self.next.is_none() && self.dispose
    }

    pub fn certificate(&self) -> &Certificate {
        &self.certificate
    }
}

/// A segment's verified archive: leaves `(base, through]`, the links seen,
/// and the terminal when archived.
#[derive(Clone, Debug)]
pub struct VerifiedSnapshot {
    genesis: Genesis,
    segment: StreamId,
    through: Lsn,
    root: Digest,
    leaves: Vec<Leaf>,
    links: Vec<Envelope>,
    certificate: Option<Certificate>,
    terminal: Option<VerifiedTerminal>,
}

impl VerifiedSnapshot {
    pub fn genesis(&self) -> &Genesis {
        &self.genesis
    }

    pub fn segment(&self) -> StreamId {
        self.segment
    }

    pub fn base(&self) -> Lsn {
        self.genesis.base
    }

    /// Highest verified position: the segment's archive cut.
    pub fn through(&self) -> Lsn {
        self.through
    }

    /// The segment tree root at `through`.
    pub fn root(&self) -> &Digest {
        &self.root
    }

    /// The leaf at virtual position `at`, if verified.
    pub fn leaf(&self, at: Lsn) -> Option<&Leaf> {
        let offset = at.0.checked_sub(self.genesis.base.0 + 1)?;
        self.leaves.get(usize::try_from(offset).ok()?)
    }

    pub fn leaves(&self) -> &[Leaf] {
        &self.leaves
    }

    pub fn links(&self) -> &[Envelope] {
        &self.links
    }

    /// The certificate of the last verified slice.
    pub fn certificate(&self) -> Option<&Certificate> {
        self.certificate.as_ref()
    }

    pub fn terminal(&self) -> Option<&VerifiedTerminal> {
        self.terminal.as_ref()
    }

    /// Whether the archive holds the whole segment: leaves through its end
    /// and its terminal.
    pub fn complete(&self) -> bool {
        self.terminal
            .as_ref()
            .is_some_and(|terminal| terminal.at == self.through)
    }
}

/// Where the archive's verified chain ends.
#[derive(Clone, Debug)]
pub struct Located {
    /// The first segment whose terminal is not archived, or the ended one.
    pub genesis: Genesis,
    pub segment: StreamId,
    /// Verified `Extend` hops followed from the start.
    pub hops: u64,
    /// The log's `End` is archived.
    pub ended: bool,
}

impl Archive {
    /// Verifies as many of `segment`'s leaves slices as chain from its base,
    /// keeping every leaf, then its terminal. For restore and repair.
    pub async fn verify_snapshot(
        &self,
        log: StreamId,
        segment: &Genesis,
    ) -> io::Result<VerifiedSnapshot> {
        let mut cursor = Cursor::new(segment, true)?;
        self.extend_cursor(log, &mut cursor).await?;
        let terminal = self.terminal(log, segment).await?;
        Ok(VerifiedSnapshot {
            genesis: cursor.genesis,
            segment: cursor.segment,
            through: cursor.through,
            root: cursor.frontier.root(),
            leaves: cursor.leaves.unwrap_or_default(),
            links: cursor.links,
            certificate: cursor.certificate,
            terminal,
        })
    }

    /// Reads verified records `from..` (at most `max`) of a snapshot's
    /// segment: each record's digest must equal the verified leaf.
    pub async fn read_records(
        &self,
        log: StreamId,
        snapshot: &VerifiedSnapshot,
        from: Lsn,
        max: usize,
    ) -> io::Result<Vec<(Lsn, Bytes)>> {
        let segment = snapshot.segment;
        let prefix = slice_prefix(log, segment, SliceKind::Records);
        let mut out: Vec<(Lsn, Bytes)> = Vec::new();
        let mut next = from;
        // A slice holding `next` starts below it: scan from the base.
        // Records slices are log-wide; this segment's are those it names.
        let keys = self.store.list(&prefix).await?;
        let mut names: Vec<_> = keys
            .iter()
            .filter_map(|key| {
                parse_slice(log, segment, SliceKind::Records, key).map(|name| (name, key))
            })
            .filter(|(name, _)| name.segment == segment && name.to >= from)
            .collect();
        names.sort_by(|(a, _), (b, _)| a.from.cmp(&b.from).then(b.to.cmp(&a.to)));
        for (name, key) in names {
            if out.len() >= max || next > snapshot.through {
                break;
            }
            if name.from >= next || name.to < next {
                continue;
            }
            let Some(bytes) = self.store.get(key).await? else {
                continue;
            };
            let Some((slice, content)) = decode_records(&bytes) else {
                continue;
            };
            if content_tag(&content) != name.tag || slice.segment != segment {
                continue;
            }
            for (at, data) in slice.records {
                if at < next {
                    continue;
                }
                if at != next
                    || out.len() >= max
                    || snapshot.leaf(at) != Some(&Leaf::new(&data))
                {
                    break;
                }
                out.push((at, data));
                next = Lsn(next.0 + 1);
            }
        }
        Ok(out)
    }

    /// `segment`'s terminal from the archive, verified under its members
    /// (AR5). `None` if no terminal object verifies.
    pub async fn terminal(
        &self,
        log: StreamId,
        segment: &Genesis,
    ) -> io::Result<Option<VerifiedTerminal>> {
        Ok(self
            .find_terminal(log, segment)
            .await?
            .map(|(_, terminal)| terminal))
    }

    /// The first terminal object of `segment` that verifies, with its key.
    pub(super) async fn find_terminal(
        &self,
        log: StreamId,
        segment: &Genesis,
    ) -> io::Result<Option<(String, VerifiedTerminal)>> {
        let id = segment
            .stream_id()
            .map_err(|_| invalid("unencodable genesis"))?;
        for key in self.store.list(&terminal_prefix(log, id)).await? {
            let Some(tag) = parse_terminal(log, id, &key) else {
                continue;
            };
            let Some(bytes) = self.store.get(&key).await? else {
                continue;
            };
            let Some((object, content)) = decode_terminal(&bytes) else {
                continue;
            };
            if content_tag(&content) != tag {
                continue;
            }
            if let Some(terminal) =
                verify_terminal(segment, id, object.at, &object.links, &object.certificate)
            {
                return Ok(Some((key, terminal)));
            }
        }
        Ok(None)
    }

    /// Follows verified archived terminals forward from `start` (AR5): the
    /// crypto walk, used only when every hint names a forgotten segment.
    /// The result is a location, not a witness: the walker still observes it
    /// at its keepers.
    pub async fn locate_from_archive(&self, log: StreamId, start: &Genesis) -> io::Result<Located> {
        let mut genesis = start.clone();
        let mut hops = 0;
        loop {
            let segment = genesis
                .stream_id()
                .map_err(|_| invalid("unencodable genesis"))?;
            match self.terminal(log, &genesis).await? {
                Some(terminal) => match terminal.next {
                    Some(next) => {
                        genesis = next;
                        hops += 1;
                    }
                    None => {
                        return Ok(Located {
                            genesis,
                            segment,
                            hops,
                            ended: true,
                        });
                    }
                },
                None => {
                    return Ok(Located {
                        genesis,
                        segment,
                        hops,
                        ended: false,
                    });
                }
            }
        }
    }

    /// The virtual log's archive cut for `View.archived`: `segments` are the
    /// session's known unforgotten segments in ascending base, the first
    /// one's predecessors being archived (forgotten or confirmed). Monotone
    /// per log; verification is incremental across calls.
    pub async fn archived_through(&self, log: StreamId, segments: &[Genesis]) -> io::Result<Lsn> {
        let mut cuts = Vec::with_capacity(segments.len());
        for (index, genesis) in segments.iter().enumerate() {
            let id = genesis
                .stream_id()
                .map_err(|_| invalid("unencodable genesis"))?;
            let cached = self.state.lock().cursors.get(&id).cloned();
            let mut cursor = match cached {
                Some(cursor) => cursor,
                None => Cursor::new(genesis, false)?,
            };
            self.extend_cursor(log, &mut cursor).await?;
            let end = segments.get(index + 1).map(|next| next.base);
            let archived = cursor.through;
            self.state.lock().cursors.insert(id, cursor);
            cuts.push(SegmentCut {
                base: genesis.base,
                end,
                archived,
            });
            if end.is_none_or(|end| archived < end) {
                break;
            }
        }
        let cut = log_cut(&cuts);
        let mut state = self.state.lock();
        let entry = state.log_cuts.entry(log).or_insert(Lsn(0));
        *entry = (*entry).max(cut);
        Ok(*entry)
    }

    /// Verifies and applies every leaves slice chaining from the cursor.
    async fn extend_cursor(&self, log: StreamId, cursor: &mut Cursor) -> io::Result<()> {
        let segment = cursor.segment;
        let prefix = slice_prefix(log, segment, SliceKind::Leaves);
        let keys = self
            .store
            .list_after(&prefix, &slice_cursor(log, segment, SliceKind::Leaves, cursor.through))
            .await?;
        let mut names: Vec<_> = keys
            .iter()
            .filter_map(|key| {
                parse_slice(log, segment, SliceKind::Leaves, key).map(|name| (name, key))
            })
            .collect();
        names.sort_by(|(a, _), (b, _)| a.from.cmp(&b.from).then(b.to.cmp(&a.to)));
        loop {
            let mut advanced = false;
            let through = cursor.through;
            for (name, key) in names.iter().filter(|(name, _)| name.from == through) {
                let Some(bytes) = self.store.get(key).await? else {
                    continue;
                };
                let Some((slice, content)) = decode_leaves(&bytes) else {
                    continue;
                };
                if content_tag(&content) != name.tag || slice.to != name.to {
                    continue;
                }
                if cursor.advance(&slice) {
                    advanced = true;
                    break;
                }
            }
            if !advanced {
                return Ok(());
            }
        }
    }
}

/// AR5's check on one terminal object.
fn verify_terminal(
    genesis: &Genesis,
    segment: StreamId,
    at: Lsn,
    links: &[Envelope],
    certificate: &Certificate,
) -> Option<VerifiedTerminal> {
    let last = links.last()?;
    for pair in links.windows(2) {
        if pair[1].index.0 != pair[0].index.0 + 1 || pair[1].previous != pair[0].digest().ok()? {
            return None;
        }
    }
    if links
        .iter()
        .any(|link| link.stream != segment || link.entry.at != at)
    {
        return None;
    }
    let statement = certificate.statement;
    if statement.stream != segment
        || statement.size != at.0
        || statement.link != last.index
        || statement.digest != last.digest().ok()?
        || verify_certificate(&genesis.members, &statement, &certificate.shares).is_err()
    {
        return None;
    }
    let terminal = links
        .iter()
        .find(|link| matches!(link.entry.kind, LinkKind::Extend { .. } | LinkKind::End { .. }))?;
    let (next, dispose) = match &terminal.entry.kind {
        LinkKind::Extend { next } => {
            if !authority::extend_ok(genesis, segment, &terminal.entry, next) {
                return None;
            }
            (Some((**next).clone()), false)
        }
        LinkKind::End { dispose } => (None, *dispose),
        LinkKind::Seal { .. } | LinkKind::Release { .. } | LinkKind::Config { .. } => return None,
    };
    Some(VerifiedTerminal {
        segment,
        at,
        epoch: terminal.entry.epoch,
        next,
        dispose,
        certificate: certificate.clone(),
    })
}
