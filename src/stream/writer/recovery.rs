//! Drive election and recovery transfers for the writer.

use journal_contract::{Epoch, JournalError, Lsn, Result, StreamId};

use crate::stream::proposer::{
    driver,
    recovery::{Adoption, CloseIntent, Election, SyncLane, floor_reply, floor_request, recover_request},
};
use crate::stream::wire::Transport;

pub(super) use crate::stream::proposer::recovery::{Chosen, Recovery};

use super::{Io, KeeperId, LinkIndex, Reply, SealIntent, Stream};
use crate::stream::{
    timed::Entry,
    wire::{self, Retained},
};

/// Elect the history to adopt at `epoch`, learn its links, and promise every
/// ensemble those links name (section 5.5), re-ranking as promises arrive.
pub(super) async fn choose(io: &Io, stream: &Stream, epoch: Epoch, intent: SealIntent) -> Result<Chosen> {
    let chain_head = stream.chain_head();
    let election = Election::new(
        stream.id,
        stream.ensemble(),
        epoch,
        io.transport.identity().clone(),
        io.proposal,
        chain_head,
    ).managed(!matches!(intent, SealIntent::Legacy));
    let mut recovery =
        match driver::run(&*io.transport, election.clone(), Some(driver::RPC_TIMEOUT)).await? {
            Chosen::History(recovery) => recovery,
            stale => return Ok(stale),
        };
    // Each pass promises a newly named ensemble, and names come from links,
    // so the loop ends.
    let mut asked: Vec<KeeperId> = stream.ensemble().to_vec();
    loop {
        let (links, tip) = adopted(io, &recovery, stream).await?;
        let adoption = match intent {
            SealIntent::Close(selection) => Adoption::PreserveMode(selection.matches(recovery.tail(), recovery.retained.floor)
                .then_some(CloseIntent { destination: selection.destination })),
            SealIntent::Settle => Adoption::PreserveMode(None),
            SealIntent::Managed => Adoption::Stabilize,
            SealIntent::Legacy => Adoption::LegacySeal,
        };
        recovery.adopt(links, tip, adoption)?;
        let named = recovery.named(stream.ensemble());
        if recovery.quorate(&named) {
            return Ok(Chosen::History(recovery));
        }
        let missing: Vec<KeeperId> = named
            .iter()
            .flatten()
            .copied()
            .filter(|keeper| !asked.contains(keeper))
            .collect();
        if missing.is_empty() {
            return Err(JournalError::Unavailable);
        }
        let mut views = recovery.views().to_vec();
        for keeper in missing {
            asked.push(keeper);
            let request = recovery.election().seal_request();
            let reply =
                tokio::time::timeout(driver::RPC_TIMEOUT, io.transport.call(keeper, request))
                    .await
                    .unwrap_or(Err(wire::TransportError::TimedOut));
            if let Ok(view) = recovery.election().sealed(reply) {
                views.push((keeper, view));
            }
        }
        recovery = Recovery::choose(recovery.election().clone(), views)?;
    }
}

/// The chosen history's links and the digest of its chain tail. Committed
/// links are the same on every keeper that committed them, so they come from
/// `Chain` on the source or on another promised member; uncommitted ones lie at
/// or after the source's head, so a `Recover` from there returns them. Links
/// must chain by digest from the stream's genesis.
async fn adopted(
    io: &Io,
    recovery: &Recovery,
    known: &Stream,
) -> Result<(Vec<wire::Link>, wire::Digest)> {
    let election = recovery.election();
    let source = recovery.source();
    let history = recovery.history();
    let stream = election.stream();
    let committed = history.chain_head.0.min(history.chain_tail.0) as usize;
    // The links this writer already holds, checked from the genesis it verified.
    let held = known.known_links();
    let genesis = known
        .chain
        .as_ref()
        .and_then(|chain| chain.at(LinkIndex(0)))
        .map(|state| state.digest);
    if let Some(genesis) = genesis
        && held.len() >= committed
    {
        let mut tip = genesis;
        let mut chain = Vec::with_capacity(committed);
        for link in held.into_iter().take(committed) {
            if !follows(&link, stream, chain.len(), &tip) {
                break;
            }
            tip = link.digest();
            chain.push(link);
        }
        if chain.len() == committed {
            return uncommitted(io, recovery, chain, tip).await;
        }
    }
    let mut asked = vec![source];
    asked.extend(
        recovery
            .views()
            .iter()
            .map(|(keeper, _)| *keeper)
            .filter(|keeper| *keeper != source),
    );
    let mut start = None;
    for keeper in asked {
        let Ok(Reply::Chain { genesis, links, .. }) = io
            .call(
                keeper,
                wire::Request::Chain {
                    stream,
                    from: LinkIndex(0),
                },
            )
            .await
        else {
            continue;
        };
        if genesis.stream_id() != stream || links.len() < committed {
            continue;
        }
        let mut tip: wire::Digest = sha2::Digest::finalize(sha2::Digest::chain_update(
            <sha2::Sha256 as sha2::Digest>::new(),
            genesis.as_bytes(),
        ))
        .into();
        let mut chain = Vec::with_capacity(committed);
        for link in links.into_iter().take(committed).map(|link| link.link) {
            if !follows(&link, stream, chain.len(), &tip) {
                break;
            }
            tip = link.digest();
            chain.push(link);
        }
        if chain.len() == committed {
            start = Some((chain, tip));
            break;
        }
    }
    let (chain, tip) = start.ok_or(JournalError::Unavailable)?;
    uncommitted(io, recovery, chain, tip).await
}

/// The chosen history's links after its committed ones, from its source.
async fn uncommitted(
    io: &Io,
    recovery: &Recovery,
    mut chain: Vec<wire::Link>,
    mut tip: wire::Digest,
) -> Result<(Vec<wire::Link>, wire::Digest)> {
    let election = recovery.election();
    let source = recovery.source();
    let history = recovery.history();
    let stream = election.stream();
    let mut from = history.head.max(history.floor);
    while (chain.len() as u64) < history.chain_tail.0 {
        let Reply::Entries { entries, .. } = io
            .call(
                source,
                recover_request(stream, election.epoch(), from, PAGE),
            )
            .await?
        else {
            return Err(JournalError::Unavailable);
        };
        let mut records = 0;
        for entry in entries {
            match entry {
                wire::Entry::Link(link) if link.index.0 == chain.len() as u64 + 1 => {
                    if !follows(&link, stream, chain.len(), &tip) {
                        return Err(JournalError::Unavailable);
                    }
                    tip = link.digest();
                    chain.push(link);
                }
                wire::Entry::Link(_) => {}
                wire::Entry::Records(run) => records += run.len() as u64,
                wire::Entry::Timed { .. } => records += 1,
            }
        }
        if records == 0 {
            break;
        }
        from = Lsn(from.0 + records);
    }
    Ok((chain, tip))
}

/// Whether `link` is link `held + 1` of `stream`, after the link with digest `tip`.
fn follows(link: &wire::Link, stream: StreamId, held: usize, tip: &wire::Digest) -> bool {
    link.stream == stream && link.index.0 == held as u64 + 1 && link.previous == *tip
}

/// Records per `Recover` page while learning uncommitted links.
const PAGE: u32 = 1024;

pub(super) async fn sync(
    io: &Io,
    recovery: &Recovery,
    keepers: [KeeperId; 3],
    keeper: KeeperId,
    retained: Retained,
) -> Result<Lsn> {
    driver::run(
        &*io.transport,
        SyncLane::new(recovery, keepers, keeper, retained)?,
        Some(driver::RPC_TIMEOUT),
    )
    .await
}

pub(super) async fn install_floor(
    io: &Io,
    keeper: KeeperId,
    stream: StreamId,
    epoch: Epoch,
    retained: Retained,
) -> Result<Lsn> {
    floor_reply(
        io.call(keeper, floor_request(stream, epoch, retained))
            .await?,
        retained.floor,
    )
}

pub(super) async fn fetch_run(
    io: &Io,
    keeper: KeeperId,
    stream: StreamId,
    epoch: Epoch,
    from: Lsn,
    max: u32,
) -> Result<Vec<Entry>> {
    match io
        .call(keeper, recover_request(stream, epoch, from, max))
        .await?
    {
        // A page of committed records, or one timed record. Lanes carry no
        // links: a seal installs them.
        Reply::Entries { entries, .. } if max != 0 => {
            let mut records = Vec::new();
            for entry in entries {
                match entry {
                    wire::Entry::Records(run) => {
                        records.extend(run.into_iter().map(Entry::Ordinary));
                    }
                    wire::Entry::Timed { evidence, payload } if records.is_empty() => {
                        if evidence.origin.original.at != from
                            || !evidence.origin.original.matches(&payload)
                        {
                            return Err(JournalError::Unavailable);
                        }
                        return Ok(vec![Entry::Timed { evidence, payload }]);
                    }
                    wire::Entry::Timed { .. } => break,
                    wire::Entry::Link(_) => {}
                }
            }
            if records.is_empty() || records.len() > max as usize {
                return Err(JournalError::Unavailable);
            }
            Ok(records)
        }
        _ => Err(JournalError::Unavailable),
    }
}
