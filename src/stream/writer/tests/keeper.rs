//! In-memory transport and deterministic fault gates around the real keeper reducer.
//!
//! The fixture also emulates what the endgame keeper adds (P2): it serves the
//! journal chain and each stream's chain, and, when enabled, answers with the
//! keeper's share of its committed head whenever a request moved that head.

use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
    time::Duration,
};

use journal_contract::{BoxFuture, Genesis, Identity, StreamId};
use journal_history::{
    Anchor, CertifiedLink, Enrolled, JournalChain, JournalId, LinkKind, Member, Signer, TreeHead,
    next_link, sign_round,
};
use parking_lot::Mutex;
use tokio::sync::{Semaphore, watch};

use crate::stream::{
    keeper::{Limits, memory::Memory},
    wire::{KeeperId, LinkIndex, Refusal, Reply, Request, StreamView, Transport, TransportError},
};

/// History keys of keepers 1 to 6: the keys the in-memory keepers sign with.
static SIGNERS: LazyLock<Vec<Signer>> = LazyLock::new(|| {
    (1..=6)
        .map(|id| crate::stream::keeper::test_signer(KeeperId(id)))
        .collect()
});

/// Zones of keepers 1 to 6: keeper 4 spares zone c and keeper 5 zone a.
/// Keeper 6, in zone c, enrolls only when a test enrolls it.
const ZONES: [&str; 6] = ["a", "b", "c", "c", "a", "c"];

pub(super) fn signer(keeper: KeeperId) -> &'static Signer {
    &SIGNERS[slot(keeper)]
}

pub(super) fn member(keeper: KeeperId) -> Member {
    Member {
        keeper,
        key: signer(keeper).public_key(),
        attestation: None,
    }
}

fn enrolled(keeper: KeeperId) -> Enrolled {
    Enrolled {
        member: member(keeper),
        zone: ZONES[slot(keeper)].to_owned(),
    }
}

/// The journal anchor: keepers 1, 2 and 3 form the first journal ensemble.
pub(super) static ANCHOR: LazyLock<Anchor> = LazyLock::new(|| {
    Anchor::new(JournalId(1), [1, 2, 3].map(|id| enrolled(KeeperId(id)))).unwrap()
});

/// Certify `link` as two members of the ensemble before it would.
pub(super) fn certify(link: journal_history::Link, signers: [KeeperId; 2]) -> CertifiedLink {
    let statement = link.commit();
    CertifiedLink {
        link,
        shares: signers
            .map(|keeper| sign_round(signer(keeper), keeper, &[statement.clone()]).remove(0))
            .to_vec(),
    }
}

/// The journal chain: enrollments of keepers 4 and 5, certified by keepers 1 and 2.
pub(super) static JOURNAL: LazyLock<Vec<CertifiedLink>> = LazyLock::new(|| {
    let mut chain = JournalChain::new(&ANCHOR);
    [4, 5]
        .map(|id| {
            let kind = LinkKind::Enroll {
                member: member(KeeperId(id)),
                zone: ZONES[id as usize - 1].to_owned(),
            };
            let link = next_link(
                &chain.chain().checkpoint(),
                journal_contract::Epoch(0),
                journal_contract::Lsn(0),
                kind,
            );
            let certified = certify(link, [KeeperId(1), KeeperId(2)]);
            chain.extend(&certified).unwrap();
            certified
        })
        .to_vec()
});

/// The roster link at which every test keeper is enrolled.
pub(super) const ROSTER: LinkIndex = LinkIndex(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Create,
    Seal,
    Sync,
    Recover,
    Join,
    Append,
    Publish,
    Trim,
    MarkReplay,
    Check,
    HeadShare,
    Poll,
    Read,
    List,
    Chain,
}

impl Kind {
    fn of(request: &Request) -> Self {
        match request {
            Request::Create { .. } => Self::Create,
            Request::Seal { .. } | Request::Prepare { .. } => Self::Seal,
            Request::Sync { .. } => Self::Sync,
            Request::Recover { .. } => Self::Recover,
            Request::Join { .. } => Self::Join,
            Request::Append { entries, .. } if entries.is_empty() => Self::Publish,
            Request::Append { .. } => Self::Append,
            Request::Trim { .. } => Self::Trim,
            Request::MarkReplay { .. } => Self::MarkReplay,
            Request::Check { .. } => Self::Check,
            Request::HeadShare { .. } => Self::HeadShare,
            Request::FinishPublication { .. } => Self::Publish,
            Request::Read { wait_ms, .. } if *wait_ms > 0 => Self::Poll,
            Request::Read { .. } => Self::Read,
            Request::List { .. } => Self::List,
            Request::Chain { .. } => Self::Chain,
            Request::StageOriginal { .. }
            | Request::SampleClock { .. }
            | Request::Leaves { .. }
            | Request::Path { .. }
            | Request::Consistency { .. }
            | Request::Discard { .. }
            | Request::Damaged { .. }
            | Request::Restore { .. }
            | Request::Enrollment => {
                unreachable!("this fixture exercises ordinary operations")
            }
            Request::Envelope(_) => unreachable!("the writer issues single requests"),
        }
    }
}

pub(super) const KEEPERS: [KeeperId; 4] = [KeeperId(1), KeeperId(2), KeeperId(3), KeeperId(4)];

#[derive(Clone)]
pub(super) enum Fault {
    LoseReply,
    DelayRequest(Arc<Gate>),
    HoldReply(Arc<Gate>),
    /// Hold the request before the keeper applies it, then deliver it and its reply.
    HoldRequest(Arc<Gate>),
    /// Refuse the request as stale with these links, without applying it.
    Stale(Vec<CertifiedLink>),
}

pub(super) struct Gate {
    reached: Semaphore,
    released: Semaphore,
}

impl Gate {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            reached: Semaphore::new(0),
            released: Semaphore::new(0),
        })
    }

    pub(super) async fn reached(&self) {
        self.reached.acquire().await.unwrap().forget();
    }

    pub(super) fn release(&self) {
        self.released.add_permits(1);
    }
}

pub(super) struct Network {
    state: Mutex<State>,
    change: watch::Sender<()>,
    limits: Limits,
}

struct State {
    keepers: Vec<Memory>,
    /// The journal chain served for the anchor, unless the keepers serve it.
    journal: Option<Vec<CertifiedLink>>,
    down: Vec<bool>,
    faults: BTreeMap<(KeeperId, Kind), Fault>,
    calls: Vec<(KeeperId, Kind)>,
    /// The genesis each keeper created each stream from.
    geneses: BTreeMap<(KeeperId, StreamId), Genesis>,
    /// Certified links each stream's chain serves after its genesis.
    links: BTreeMap<(KeeperId, StreamId), Vec<CertifiedLink>>,
    /// Whether keepers answer with shares of their committed heads.
    shares: bool,
    /// The newest certified head piggybacked to each keeper for each stream.
    certified: BTreeMap<(KeeperId, StreamId), TreeHead>,
    /// How many requests carried a certified head.
    piggybacks: usize,
}

pub(super) struct Client {
    network: Arc<Network>,
    identity: Identity,
}

impl Default for Network {
    fn default() -> Self {
        Self::new(4, 64, 192)
    }
}

impl Network {
    pub(super) fn new(keepers: usize, max_record_bytes: u32, stream_quota_bytes: u64) -> Self {
        Self {
            state: Mutex::new(State {
                keepers: (0..keepers).map(|_| Memory::default()).collect(),
                journal: Some(JOURNAL.clone()),
                down: vec![false; keepers],
                faults: BTreeMap::new(),
                calls: Vec::new(),
                geneses: BTreeMap::new(),
                links: BTreeMap::new(),
                shares: false,
                certified: BTreeMap::new(),
                piggybacks: 0,
            }),
            change: watch::channel(()).0,
            limits: Limits {
                max_record_bytes,
                stream_quota_bytes,
                ..Limits::default()
            },
        }
    }

    pub(super) fn client(self: &Arc<Self>, id: u128) -> Arc<Client> {
        self.connect(Identity::from(format!("urn:logkeeper:client:{id}")))
    }

    pub(super) fn connect(self: &Arc<Self>, identity: Identity) -> Arc<Client> {
        Arc::new(Client {
            network: self.clone(),
            identity,
        })
    }

    pub(super) fn down(&self, keeper: KeeperId, down: bool) {
        self.state.lock().down[slot(keeper)] = down;
    }

    pub(super) fn fault(&self, keeper: KeeperId, kind: Kind, fault: Fault) {
        self.state.lock().faults.insert((keeper, kind), fault);
    }

    pub(super) fn calls(&self, kind: Kind) -> Vec<KeeperId> {
        self.state
            .lock()
            .calls
            .iter()
            .filter_map(|&(keeper, seen)| (kind == seen).then_some(keeper))
            .collect()
    }

    /// Keepers answer with the share of their committed head that the
    /// endgame keeper's round signature gives.
    pub(super) fn with_shares(self) -> Self {
        self.state.lock().shares = true;
        self
    }

    /// Let the keepers serve the journal stream themselves.
    pub(super) fn with_journal_stream(self) -> Self {
        self.state.lock().journal = None;
        self
    }

    /// Enroll `member` in `zone`, or rotate its key, in the served journal.
    pub(super) fn enroll(&self, member: Member, zone: &str) {
        let mut state = self.state.lock();
        let journal = state
            .journal
            .as_mut()
            .expect("the network serves the journal");
        let mut chain = JournalChain::new(&ANCHOR);
        for link in journal.iter() {
            chain.extend(link).expect("the served journal verifies");
        }
        let link = next_link(
            &chain.chain().checkpoint(),
            journal_contract::Epoch(0),
            journal_contract::Lsn(0),
            LinkKind::Enroll {
                member,
                zone: zone.to_owned(),
            },
        );
        journal.push(certify(link, [KeeperId(1), KeeperId(2)]));
    }

    /// Give `keeper` the newer history key `signer`, keeping its old one.
    pub(super) fn rekey(&self, keeper: KeeperId, signer: Signer) {
        let history = crate::stream::keeper::History::new(
            vec![crate::stream::keeper::test_signer(keeper), signer],
            None,
        )
        .expect("two history keys");
        self.state.lock().keepers[slot(keeper)].set_history(history);
    }

    pub(super) fn install_attestation(&self, keeper: KeeperId, key: [u8; 32]) {
        let history = crate::stream::keeper::History::new(
            vec![crate::stream::keeper::test_signer(keeper)],
            Some(key),
        )
        .expect("one history key and a separate attestation key");
        self.state.lock().keepers[slot(keeper)].set_history(history);
    }

    /// Serve these certified links after the stream's genesis.
    pub(super) fn serve_links(
        &self,
        keeper: KeeperId,
        stream: StreamId,
        links: Vec<CertifiedLink>,
    ) {
        self.state.lock().links.insert((keeper, stream), links);
    }

    /// The newest certified head piggybacked to `keeper` for `stream`.
    pub(super) fn certified(&self, keeper: KeeperId, stream: StreamId) -> Option<TreeHead> {
        self.state.lock().certified.get(&(keeper, stream)).copied()
    }

    pub(super) fn piggybacks(&self) -> usize {
        self.state.lock().piggybacks
    }

    pub(super) fn view(&self, keeper: KeeperId, stream: StreamId) -> Option<StreamView> {
        self.state.lock().keepers[slot(keeper)]
            .view(stream)
            .cloned()
    }

    /// The ensemble `keeper`'s copy of `stream` names after its chain tail.
    pub(super) fn ensemble(&self, keeper: KeeperId, stream: StreamId) -> Option<[KeeperId; 3]> {
        self.state.lock().keepers[slot(keeper)].ensemble(stream)
    }

    pub(super) async fn until(&self, predicate: impl Fn() -> bool) {
        let mut change = self.change.subscribe();
        tokio::time::timeout(Duration::from_secs(1), async {
            while !predicate() {
                change.changed().await.unwrap();
            }
        })
        .await
        .expect("keeper witness was unreachable");
    }
}

impl Transport for Client {
    fn identity(&self) -> &Identity {
        &self.identity
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            let network = &self.network;
            let kind = Kind::of(&request);
            let held = {
                let mut state = network.state.lock();
                let hold = matches!(
                    state.faults.get(&(keeper, kind)),
                    Some(Fault::HoldRequest(_))
                ) && !state.down[slot(keeper)];
                if hold {
                    state.faults.remove(&(keeper, kind))
                } else {
                    None
                }
            };
            if let Some(Fault::HoldRequest(gate)) = held {
                gate.reached.add_permits(1);
                gate.released.acquire().await.unwrap().forget();
            }
            let mut change = network.change.subscribe();
            let apply = |state: &mut State| {
                state.keepers[slot(keeper)].call(
                    keeper,
                    &self.identity,
                    request.clone(),
                    &network.limits,
                )
            };
            let (mut reply, fault) = {
                let mut state = network.state.lock();
                if slot(keeper) >= state.keepers.len() {
                    return Err(TransportError::Unreachable);
                }
                state.calls.push((keeper, kind));
                if state.down[slot(keeper)] {
                    return Err(TransportError::Unreachable);
                }
                let fault = state.faults.remove(&(keeper, kind));
                if let Some(Fault::Stale(links)) = fault {
                    return Ok(Reply::Refused(Refusal::Stale { links }));
                }
                record_piggyback(&mut state, keeper, &request);
                if let Some(Fault::DelayRequest(gate)) = fault {
                    let network = Arc::clone(network);
                    let identity = self.identity.clone();
                    tokio::spawn(async move {
                        gate.reached.add_permits(1);
                        gate.released.acquire().await.unwrap().forget();
                        let mut state = network.state.lock();
                        state.keepers[slot(keeper)].call(
                            keeper,
                            &identity,
                            request,
                            &network.limits,
                        );
                        network.change.send_replace(());
                    });
                    return Err(TransportError::TimedOut);
                }
                let before = stream_of(&request)
                    .and_then(|stream| state.keepers[slot(keeper)].view(stream))
                    .map(|view| view.head);
                let reply = apply(&mut state);
                (emulate(&mut state, keeper, &request, reply, before), fault)
            };
            if let Request::Read {
                from, wait_ms, max, ..
            } = request
            {
                if wait_ms > 0 && max != 0 {
                    let deadline =
                        tokio::time::Instant::now() + Duration::from_millis(wait_ms.into());
                    while matches!(reply, Reply::Records { head, .. } if head < from) {
                        let woke = tokio::time::timeout_at(deadline, change.changed())
                            .await
                            .is_ok();
                        reply = apply(&mut network.state.lock());
                        if !woke {
                            break;
                        }
                    }
                }
            } else if !matches!(kind, Kind::Check | Kind::Recover) {
                network.change.send_replace(());
            }
            match fault {
                Some(Fault::LoseReply) => Err(TransportError::TimedOut),
                Some(Fault::DelayRequest(_)) => unreachable!("delayed before delivery"),
                Some(Fault::HoldRequest(_)) => unreachable!("held before delivery"),
                Some(Fault::Stale(_)) => unreachable!("refused before delivery"),
                Some(Fault::HoldReply(gate)) => {
                    gate.reached.add_permits(1);
                    gate.released.acquire().await.unwrap().forget();
                    Ok(reply)
                }
                None => Ok(reply),
            }
        })
    }
}

fn slot(keeper: KeeperId) -> usize {
    usize::try_from(keeper.0).unwrap() - 1
}

fn stream_of(request: &Request) -> Option<StreamId> {
    match request {
        Request::Seal { stream, .. }
        | Request::Prepare { stream, .. }
        | Request::Sync { stream, .. }
        | Request::Append { stream, .. } => Some(*stream),
        _ => None,
    }
}

fn record_piggyback(state: &mut State, keeper: KeeperId, request: &Request) {
    let (Request::Seal { stream, certified, .. }
    | Request::Prepare { stream, certified, .. }
    | Request::Sync {
        stream, certified, ..
    }
    | Request::Append {
        stream, certified, ..
    }) = request
    else {
        return;
    };
    if let Some(head) = certified.as_ref().and_then(|c| c.head.statement.head()) {
        state.piggybacks += 1;
        state.certified.insert((keeper, *stream), *head);
    }
}

/// Add what the test serves beyond the keepers: the journal chain, injected
/// links, and keepers that send no shares.
fn emulate(
    state: &mut State,
    keeper: KeeperId,
    request: &Request,
    mut reply: Reply,
    before: Option<journal_contract::Lsn>,
) -> Reply {
    match (request, &reply) {
        (Request::Create { genesis, .. }, Reply::Created) => {
            state
                .geneses
                .insert((keeper, genesis.stream_id()), genesis.clone());
        }
        (Request::Chain { stream, from }, _)
            if *stream == ANCHOR.stream() && state.journal.is_some() =>
        {
            return Reply::Chain {
                genesis: ANCHOR.genesis().clone(),
                roster: Vec::new(),
                links: state
                    .journal
                    .iter()
                    .flatten()
                    .filter(|link| link.link.index >= *from)
                    .cloned()
                    .collect(),
            };
        }
        // Links a test serves in place of the keeper's own chain.
        (Request::Chain { stream, from }, _) if state.links.contains_key(&(keeper, *stream)) => {
            if let Some(genesis) = state.geneses.get(&(keeper, *stream)) {
                return Reply::Chain {
                    genesis: genesis.clone(),
                    roster: Vec::new(),
                    links: state
                        .links
                        .get(&(keeper, *stream))
                        .into_iter()
                        .flatten()
                        .filter(|link| link.link.index >= *from)
                        .cloned()
                        .collect(),
                };
            }
        }
        _ => {}
    }
    // The keepers sign their committed heads; a network without shares
    // stands for keepers that send none.
    if !state.shares
        && let Reply::Sealed { shares, .. }
        | Reply::Synced { shares, .. }
        | Reply::Appended { shares, .. } = &mut reply
    {
        shares.clear();
    }
    let _ = before;
    reply
}
