//! Offline operations on a stopped keeper's data directory: `logkeeper keeper
//! inspect`, `verify` and `forget` (`writer-driven-endgame.md`, sections 9
//! and 12.2).
//!
//! Each one opens the media as the keeper does at startup: it takes the
//! directory lock, so it refuses a running keeper, and replays the WAL over
//! the last checkpoint, which checks every frame's checksum. Opening can
//! finish a cleanup an interrupted checkpoint left, exactly as a restart
//! would. Only `forget` changes stream state.

use std::{collections::HashMap, fmt, io, path::Path};

use journal_history::{Certificate, Ensemble, LinkKind, Statement};
use serde::Serialize;

use super::{
    chain::Chain,
    ledger::{self, Ledger},
    state::Stream,
    wal::Wal,
};
use crate::stream::wire::{KeeperId, LinkIndex, Lsn, StreamId};

/// A copy's role on this keeper, derived from its chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// In the ensemble governing the next entry.
    Member,
    /// A copy outside that ensemble that still serves.
    Learner,
    /// A `Discard` dropped the records; only the chain remains.
    Departed,
    /// `forget` dropped a lost stream's records while this keeper was still
    /// a member; only the chain remains.
    Lost,
    /// A `Delete` link committed; only the chain remains.
    Deleted,
}

/// One stream on the keeper.
#[derive(Clone, Debug, Serialize)]
pub struct StreamSummary {
    pub stream: String,
    pub role: Role,
    /// Whether this is the journal stream, whose chain is the roster.
    pub journal: bool,
    pub promised: Option<u64>,
    pub synced: Option<u64>,
    pub floor: u64,
    pub head: u64,
    pub tail: u64,
    pub chain_head: u64,
    pub chain_tail: u64,
    /// The size of the stored certified head.
    pub certified: Option<u64>,
    /// The ensemble governing the next entry.
    pub ensemble: Vec<String>,
}

/// One link of a chain.
#[derive(Clone, Debug, Serialize)]
pub struct LinkSummary {
    pub index: u64,
    pub kind: String,
    pub epoch: u64,
    pub at: u64,
    /// Keepers whose shares this keeper holds for the link.
    pub shares: Vec<String>,
}

/// The stored certified head.
#[derive(Clone, Debug, Serialize)]
pub struct CertifiedSummary {
    pub size: u64,
    pub root: String,
    pub link: u64,
    pub signers: Vec<String>,
}

/// One stream in full.
#[derive(Clone, Debug, Serialize)]
pub struct StreamDetail {
    pub summary: StreamSummary,
    pub genesis: String,
    pub links: Vec<LinkSummary>,
    /// Whether the ledger holds every leaf through the head.
    pub ledger_complete: bool,
    pub certified: Option<CertifiedSummary>,
}

/// `keeper inspect`.
#[derive(Clone, Debug, Serialize)]
pub struct Inspection {
    pub keeper: String,
    pub streams: Vec<StreamSummary>,
    /// The one stream asked for with `--stream`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<StreamDetail>,
}

/// One problem `keeper verify` found.
#[derive(Clone, Debug, Serialize)]
pub struct Problem {
    pub stream: Option<String>,
    pub problem: String,
}

/// `keeper verify`.
#[derive(Clone, Debug, Serialize)]
pub struct Verification {
    pub keeper: String,
    pub ok: bool,
    pub streams: usize,
    pub records: u64,
    pub certified_heads: usize,
    pub links: usize,
    pub problems: Vec<Problem>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn stream_name(stream: StreamId) -> String {
    format!("{:032x}", stream.0)
}

fn keeper_name(keeper: KeeperId) -> String {
    uuid::Uuid::from_u128(keeper.0).to_string()
}

/// Parse a stream ID as 32 hexadecimal digits or a UUID.
pub fn parse_stream(text: &str) -> io::Result<StreamId> {
    let digits: String = text.chars().filter(|c| *c != '-').collect();
    if digits.len() != 32 {
        return Err(invalid("a stream ID has 32 hexadecimal digits"));
    }
    u128::from_str_radix(&digits, 16)
        .map(StreamId)
        .map_err(|_| invalid("a stream ID has 32 hexadecimal digits"))
}

fn open(data: &Path, keeper: KeeperId) -> io::Result<(Wal, HashMap<StreamId, Stream>)> {
    if !data.join("KEEPER").exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no keeper data in this directory",
        ));
    }
    Wal::open(data, keeper)
}

/// Observe exact retained leaves from the stopped media, including the
/// durable tail that a prospective seal may still have to adopt.
#[cfg(test)]
pub(super) fn retained_leaves(
    data: &Path,
    keeper: KeeperId,
    stream: StreamId,
    positions: &[Lsn],
) -> io::Result<Option<Vec<Option<journal_history::Leaf>>>> {
    let (mut wal, streams) = open(data, keeper)?;
    let Some(state) = streams
        .get(&stream)
        .filter(|state| matches!(role(keeper, state), Role::Member))
    else {
        return Ok(None);
    };
    positions
        .iter()
        .map(|&at| {
            state
                .record(at)
                .map(|_| ledger::leaf_of(state, stream, at, &mut wal.reader))
                .transpose()
        })
        .collect::<io::Result<_>>()
        .map(Some)
}

fn tip(state: &Stream) -> Option<(&Chain, Ensemble)> {
    let chain = state.chain.as_ref()?;
    Some((chain, chain.ensemble(chain.tail())))
}

fn role(keeper: KeeperId, state: &Stream) -> Role {
    let member = tip(state)
        .is_none_or(|(_, ensemble)| ensemble.iter().any(|member| member.keeper == keeper));
    if state.deleted {
        Role::Deleted
    } else if state.lost(keeper) {
        Role::Lost
    } else if state.departed {
        Role::Departed
    } else if member {
        Role::Member
    } else {
        Role::Learner
    }
}

fn summary(keeper: KeeperId, id: StreamId, state: &Stream) -> StreamSummary {
    let view = &state.view;
    StreamSummary {
        stream: stream_name(id),
        role: role(keeper, state),
        journal: state.chain.as_ref().is_some_and(Chain::journal),
        promised: view.promised.as_ref().map(|(epoch, _, _)| epoch.0),
        synced: view.synced.map(|epoch| epoch.0),
        floor: view.floor.0,
        head: view.head.0,
        tail: view.tail.0,
        chain_head: view.chain_head.0,
        chain_tail: view.chain_tail.0,
        certified: certified_head(view.certified.as_ref()).map(|head| head.size),
        ensemble: tip(state)
            .map(|(_, ensemble)| ensemble.iter().map(|m| keeper_name(m.keeper)).collect())
            .unwrap_or_default(),
    }
}

fn certified_head(certificate: Option<&Certificate>) -> Option<&journal_history::TreeHead> {
    certificate.and_then(|certificate| certificate.statement.head())
}

fn kind(kind: &LinkKind) -> String {
    match kind {
        LinkKind::Seal { identity, .. } => format!("seal by {}", identity.as_str()),
        LinkKind::Stabilize { identity, .. } => format!("stabilize by {}", identity.as_str()),
        LinkKind::Grant(transition) => format!("grant operation {:032x}", transition.operation),
        LinkKind::Reconfigure { slot, member, .. } => {
            format!("reconfigure slot {slot} to {}", keeper_name(member.keeper))
        }
        LinkKind::Close { identity, floor, .. } => format!("close by {} at floor {}", identity.as_str(), floor.0),
        LinkKind::Delete => "delete".to_owned(),
        LinkKind::Enroll { member, zone } => {
            format!("enroll {} in {zone}", keeper_name(member.keeper))
        }
        LinkKind::Retire { keeper } => format!("retire {}", keeper_name(*keeper)),
    }
}

/// Streams with their view, role and chain tip; with `stream`, also its
/// chain, ledger and certified head.
pub fn inspect(data: &Path, keeper: KeeperId, stream: Option<StreamId>) -> io::Result<Inspection> {
    let (_wal, streams) = open(data, keeper)?;
    let mut summaries: Vec<_> = streams
        .iter()
        .map(|(&id, state)| summary(keeper, id, state))
        .collect();
    summaries.sort_by(|a, b| a.stream.cmp(&b.stream));
    let detail = match stream {
        None => None,
        Some(id) => {
            let state = streams
                .get(&id)
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such stream"))?;
            let mut ledger = Ledger::open(data)?;
            let links = state
                .chain
                .as_ref()
                .map(|chain| {
                    chain
                        .links()
                        .iter()
                        .map(|link| LinkSummary {
                            index: link.link.index.0,
                            kind: kind(&link.link.kind),
                            epoch: link.link.epoch.0,
                            at: link.link.at.0,
                            shares: link.shares.iter().map(|s| keeper_name(s.keeper)).collect(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            let certified = state.view.certified.as_ref().and_then(|certificate| {
                let head = certificate.statement.head()?;
                Some(CertifiedSummary {
                    size: head.size,
                    root: hex(&head.root),
                    link: head.link.0,
                    signers: certificate
                        .shares
                        .iter()
                        .map(|share| keeper_name(share.keeper))
                        .collect(),
                })
            });
            Some(StreamDetail {
                summary: summary(keeper, id, state),
                genesis: state
                    .chain
                    .as_ref()
                    .map(|chain| hex(chain.genesis().as_bytes()))
                    .unwrap_or_default(),
                links,
                ledger_complete: ledger.complete(id, state)?,
                certified,
            })
        }
    };
    Ok(Inspection {
        keeper: keeper_name(keeper),
        streams: summaries,
        stream: detail,
    })
}

/// Checks the media: the WAL and checkpoint by opening them, every retained
/// record by reading it from its pack, the ledger root at each stored
/// certified head, and every share this keeper holds for a head or a link
/// against the key its chain names.
pub fn verify(data: &Path, keeper: KeeperId) -> io::Result<Verification> {
    let mut report = Verification {
        keeper: keeper_name(keeper),
        ok: true,
        streams: 0,
        records: 0,
        certified_heads: 0,
        links: 0,
        problems: Vec::new(),
    };
    let (mut wal, streams) = match open(data, keeper) {
        Ok(opened) => opened,
        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
            report.ok = false;
            report.problems.push(Problem {
                stream: None,
                problem: format!("the WAL or checkpoint does not open: {error}"),
            });
            return Ok(report);
        }
        Err(error) => return Err(error),
    };
    let mut ledger = Ledger::open(data)?;
    let mut ids: Vec<_> = streams.keys().copied().collect();
    ids.sort();
    for id in ids {
        let state = &streams[&id];
        report.streams += 1;
        let mut problem = |problem: String| {
            report.problems.push(Problem {
                stream: Some(stream_name(id)),
                problem,
            })
        };
        let reader = &mut wal.reader;
        let live = !state.deleted && !state.departed;
        let mut ledger_ok = live;
        if live {
            if let Err(error) = ledger.audit_frontier(id) {
                problem(format!("the history frontier does not verify: {error}"));
                ledger_ok = false;
            }
            for at in state.view.floor.0..=state.view.tail.0 {
                if at == 0 {
                    continue;
                }
                match ledger::leaf_of(state, id, Lsn(at), reader) {
                    Ok(_) => report.records += 1,
                    Err(error) => problem(format!("record {at} does not read back: {error}")),
                }
            }
        }
        let Some(chain) = state.chain.as_ref() else {
            continue;
        };
        for link in chain.links() {
            report.links += 1;
            let statement = link.link.commit();
            let before = chain.ensemble(LinkIndex(link.link.index.0 - 1));
            let after = chain.ensemble(link.link.index);
            for share in &link.shares {
                let valid = before.iter().chain(after.iter()).any(|member| {
                    member.keeper == share.keeper && share.verify(&statement, &member.key).is_ok()
                });
                if !valid {
                    problem(format!(
                        "link {} holds a share of {} that does not verify",
                        link.link.index.0,
                        keeper_name(share.keeper)
                    ));
                }
            }
        }
        let Some(certificate) = state.view.certified.as_ref() else {
            continue;
        };
        report.certified_heads += 1;
        let Statement::Head(head) = &certificate.statement else {
            problem("the stored certified head is not a tree head".to_owned());
            continue;
        };
        if head.stream != id || head.link > chain.tail() {
            problem("the stored certified head names another stream or link".to_owned());
            continue;
        }
        let ensemble = chain.ensemble(head.link);
        let mut signers = Vec::new();
        for share in &certificate.shares {
            let valid = ensemble.iter().any(|member| {
                member.keeper == share.keeper
                    && share.verify(&certificate.statement, &member.key).is_ok()
            });
            if valid {
                if !signers.contains(&share.keeper) {
                    signers.push(share.keeper);
                }
            } else {
                problem(format!(
                    "the certified head holds a share of {} that does not verify",
                    keeper_name(share.keeper)
                ));
            }
        }
        if signers.len() < journal_history::CERTIFICATE_SIGNERS {
            problem("the stored certified head lacks a majority of valid shares".to_owned());
        }
        if chain.digest(head.link) != Some(head.digest) {
            problem("the certified head's link digest differs from the chain".to_owned());
        }
        if !ledger_ok {
            continue;
        }
        ledger.ingest(id, state, reader, u64::MAX)?;
        if head.size <= state.view.head.0 {
            match ledger.root(id, state, head.size)? {
                Some(root) if root == head.root => {}
                Some(_) => problem(format!(
                    "the ledger root at {} differs from the certified head",
                    head.size
                )),
                // A gap below the floor: the ledger holds no root to compare.
                None => {}
            }
        } else if head.size <= state.view.tail.0
            && ledger.above_head(id, state, reader)?.is_empty()
            && ledger.complete(id, state)?
        {
            problem(format!(
                "the records through {} do not match the certified head",
                head.size
            ));
        }
    }
    report.ok = report.problems.is_empty();
    Ok(report)
}

/// Drops a lost stream's records and leaves on this survivor and keeps its
/// chain (section 9): run it after the consumer salvaged the stream. The
/// copy then refuses everything but chain reads, and `inspect` shows it
/// `lost`. Returns the dropped record count.
pub fn forget(data: &Path, keeper: KeeperId, stream: StreamId) -> io::Result<u64> {
    let (mut wal, mut streams) = open(data, keeper)?;
    let state = streams
        .get_mut(&stream)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such stream"))?;
    match role(keeper, state) {
        Role::Member | Role::Learner => {}
        role => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("the copy is already {role:?}; nothing to forget"),
            ));
        }
    }
    let dropped = state.records.len() as u64;
    state.departed = true;
    state.records.clear();
    state.staging = None;
    state.bytes = 0;
    state.view.promised = None;
    state.view.synced = None;
    state.view.floor = Lsn(state.view.tail.0 + 1);
    state.view.bookmark = None;
    state.view.replay = None;
    wal.dirty.insert(stream);
    persist(&mut wal, &streams, true)?;
    Ledger::open(data)?.remove(stream);
    Ok(dropped)
}

/// Replaces `stream`'s stored certified head with an invalid one, a size
/// beyond it under a wrong root with the old shares, as a keeper would store
/// a forged piggyback without verifying it (H9).
#[cfg(feature = "testing")]
pub(crate) fn forge_certified(data: &Path, keeper: KeeperId, stream: StreamId) -> io::Result<()> {
    let (mut wal, mut streams) = open(data, keeper)?;
    let state = streams
        .get_mut(&stream)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such stream"))?;
    let forged = match state.view.certified.clone() {
        Some(mut certificate) => {
            if let Statement::Head(head) = &mut certificate.statement {
                head.size += 1;
                head.root[0] ^= 0xff;
            }
            certificate
        }
        None => Certificate {
            statement: Statement::Head(journal_history::TreeHead {
                stream,
                size: state.view.tail.0 + 1,
                root: [0xa5; 32],
                link: state.view.chain_head,
                digest: [0; 32],
            }),
            shares: Vec::new(),
        },
    };
    state.view.certified = Some(forged);
    wal.dirty.insert(stream);
    persist(&mut wal, &streams, false)
}

/// Checkpoints the dirty streams, erasing dropped records when `erase`.
fn persist(wal: &mut Wal, streams: &HashMap<StreamId, Stream>, erase: bool) -> io::Result<()> {
    if wal.rotating() {
        wal.finish_rotation()?;
    }
    wal.start_rotation(streams, erase)?;
    wal.finish_rotation()
}

impl fmt::Display for Inspection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "keeper {}: {} streams", self.keeper, self.streams.len())?;
        for stream in &self.streams {
            writeln!(
                f,
                "{} {:?}{} promised={} head={} tail={} floor={} chain={}/{} certified={} ensemble={}",
                stream.stream,
                stream.role,
                if stream.journal { " journal" } else { "" },
                stream.promised.map_or("-".to_owned(), |e| e.to_string()),
                stream.head,
                stream.tail,
                stream.floor,
                stream.chain_head,
                stream.chain_tail,
                stream.certified.map_or("-".to_owned(), |s| s.to_string()),
                stream.ensemble.join(","),
            )?;
        }
        if let Some(detail) = &self.stream {
            writeln!(f, "stream {}", detail.summary.stream)?;
            writeln!(f, "  genesis {}", detail.genesis)?;
            for link in &detail.links {
                writeln!(
                    f,
                    "  link {} epoch={} at={} {} shares={}",
                    link.index,
                    link.epoch,
                    link.at,
                    link.kind,
                    link.shares.join(",")
                )?;
            }
            writeln!(f, "  ledger complete: {}", detail.ledger_complete)?;
            match &detail.certified {
                Some(head) => writeln!(
                    f,
                    "  certified head size={} root={} link={} signers={}",
                    head.size,
                    head.root,
                    head.link,
                    head.signers.join(",")
                )?,
                None => writeln!(f, "  certified head: none")?,
            }
        }
        Ok(())
    }
}

impl fmt::Display for Verification {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "keeper {}: {} streams, {} records, {} certified heads, {} links: {}",
            self.keeper,
            self.streams,
            self.records,
            self.certified_heads,
            self.links,
            if self.ok { "ok" } else { "FAILED" }
        )?;
        for problem in &self.problems {
            writeln!(
                f,
                "  {}: {}",
                problem.stream.as_deref().unwrap_or("media"),
                problem.problem
            )?;
        }
        Ok(())
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
