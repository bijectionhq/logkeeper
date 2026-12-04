use std::collections::HashSet;
use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration;

use logkeeper_contract::{
    DbRef, FeedKey, HeadVersion, KeeperId, Key32, LOG_FORMAT, Lsn, Predecessor, QUORUM, ReadResult, Refusal,
    SegmentGenesis, SegmentRef, Signer, chain_base,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest, seal_verifies};
use parking_lot::Mutex;
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::port::{KeeperPort, PortError};
use crate::writer::{
    Job, MAX_PREDECESSORS, SealedPredecessor, Secrets, WriterCore, WriterHandle,
    WriterState,
};

use super::{Log, LogConfig, random_nonce, refusal_error, segment_key_error};

/// Genesis rounds before a seal settles for two live members of three.
const GENESIS_ATTEMPTS: usize = 4;

impl Log {
    /// Generates a fresh segment writer key and data key `K_S`, and writes
    /// `K_S` create-only to the key home **in parallel** with keeper genesis
    /// (`IDEAL.md` §0.1), at `keys/<domain>/db/<db>/seg/<segment>` (SCALE-v1
    /// S4). The key records `expected`, the head version the seal's CAS
    /// expects (KS-ORPHAN-v1), so a later collector can decide it after a
    /// crash from the key home alone.
    pub(super) async fn prepare(
        &self,
        db: &DbRef,
        feed_key: &FeedKey,
        expected: HeadVersion,
        base: Lsn,
        predecessor: Predecessor,
        masking: Lsn,
    ) -> ReadResult<(SegmentRef, Signer, Key32)> {
        // Every refusal here is definite in itself; `seal` turns an
        // `Unreachable` after a genesis request into `Unknown`.
        let mut exclude = HashSet::new();
        let mut last_error = Refusal::Unreachable;
        let placement_nonce = random_nonce();
        let issued_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Refusal::Unreachable)?
            .as_millis();
        let nonce = (issued_ms << 64) | u128::from(placement_nonce as u64);
        for attempt in 0..GENESIS_ATTEMPTS {
            // A fresh writer key and data key per attempt: an attempt that
            // loses leaves an orphan K_S, and that K_S must wrap a key that
            // never sealed anything (one data key per K_S, one K_S per data
            // key), so dropping the installed segment's K_S erases it.
            let signer = Signer::generate();
            let data_key = Key32::random().map_err(|_| Refusal::Unreachable)?;
            let Some(members) = self.inner.keepers.lock().choose(placement_nonce, &exclude) else {
                return Err(last_error);
            };
            let genesis = SegmentGenesis {
                format: LOG_FORMAT,
                db: db.clone(),
                feed_key: feed_key.clone(),
                writer: self.key(),
                writer_node: self.inner.port.node(),
                segment_key: signer.public_key(),
                base,
                predecessor: predecessor.clone(),
                members: members.clone(),
                masking_base: masking,
                nonce,
            };
            let seg_id = genesis.id();
            let key_fut = self.inner.segment_keys.create(db, seg_id, expected, &data_key);
            let keepers_fut = futures::future::join_all(members.iter().map(|m| {
                self.call(
                    m.keeper,
                    SegRequest::Genesis {
                        genesis: genesis.clone(),
                    },
                )
            }));
            let (key_res, replies) = tokio::join!(key_fut, keepers_fut);
            let mut created = 0;
            for (member, reply) in members.iter().zip(replies) {
                match reply {
                    Ok(SegReply::Created) => created += 1,
                    Ok(SegReply::Refused(SegRefusal::NotInScope)) => {
                        if key_res.is_ok() {
                            self.record_orphan(db, seg_id, genesis.base);
                        }
                        return Err(Refusal::NotInScope);
                    }
                    Ok(SegReply::Refused(refusal)) => {
                        last_error = refusal_error(refusal, None);
                        exclude.insert(member.keeper);
                    }
                    _ => {
                        exclude.insert(member.keeper);
                    }
                }
            }
            match law::genesis_step(
                key_res.is_ok(),
                created,
                members.len(),
                attempt + 1 == GENESIS_ATTEMPTS,
                QUORUM,
            ) {
                law::GenesisStep::Ready => {
                    return Ok((SegmentRef::new(genesis), signer, data_key));
                }
                law::GenesisStep::KeyFailed => {
                    let seg_ref = SegmentRef::new(genesis);
                    self.fence_unused(&seg_ref).await;
                    return Err(key_res.err().map_or(Refusal::Unreachable, segment_key_error));
                }
                law::GenesisStep::Retry => {}
            }
            if key_res.is_ok() {
                self.record_orphan(db, seg_id, genesis.base);
            }
        }
        Err(last_error)
    }

    pub(super) fn install(
        &self,
        segment: SegmentRef,
        signer: Signer,
        data_key: Key32,
        predecessors: Vec<SealedPredecessor>,
    ) -> WriterHandle {
        let stop = CancellationToken::new();
        let lanes = segment
            .genesis
            .members
            .iter()
            .map(|member| {
                let (tx, rx) = mpsc::unbounded_channel::<Job>();
                tokio::spawn(lane(
                    self.inner.port.clone(),
                    self.inner.config.clone(),
                    member.keeper,
                    rx,
                    stop.clone(),
                ));
                tx
            })
            .collect();
        let pred_end = segment.genesis.predecessor_end();
        let now = Instant::now();
        let writer = Arc::new(WriterCore {
            segment: segment.clone(),
            secrets: Mutex::new(Some(Secrets {
                signer: Arc::new(signer),
                data_key,
                predecessors,
            })),
            created_at: now,
            state: Mutex::new(WriterState {
                next: segment.genesis.base,
                chain: chain_base(segment.id),
                previous_last: pred_end,
                previous: chain_base(segment.id),
                commit: pred_end,
                broken: None,
                beaconed: pred_end,
                last_activity: now,
                ends: Arc::default(),
                encryptions: 0,
            }),
            lanes,
            notify: Notify::new(),
            stop,
            degraded: AtomicBool::new(false),
        });
        tokio::spawn(beacons(writer.clone(), self.inner.config.clone()));
        self.inner
            .writers
            .lock()
            .insert(segment.id, Arc::downgrade(&writer));
        WriterHandle {
            host: Arc::new(self.clone()),
            core: writer,
        }
    }

    /// The sealed predecessors of a just-installed segment, newest first: the
    /// one it continues (`old`, with its link's end, chain and quorum fence
    /// certificate), then — if this process wrote `old` — the ones `old`'s
    /// writer remembered, else a best-effort walk of the older links. At most
    /// [`MAX_PREDECESSORS`]; the walk stops at the first unreachable segment.
    pub(super) async fn sealed_predecessors(
        &self,
        installed: &SegmentRef,
        old: Option<&SegmentRef>,
        old_writer: Option<&WriterCore>,
    ) -> Vec<SealedPredecessor> {
        let Some(old) = old else {
            return Vec::new();
        };
        let entry = |segment: &SegmentRef, link: &Predecessor| match link {
            Predecessor::Segment {
                id,
                end,
                chain,
                fence,
                ..
            } if *id == segment.id => Some(SealedPredecessor {
                segment: segment.clone(),
                end: *end,
                chain: *chain,
                fence: fence.clone(),
                own: None,
            }),
            _ => None,
        };
        let Some(mut first) = entry(old, &installed.genesis.predecessor) else {
            return Vec::new();
        };
        let mut predecessors = Vec::new();
        // The old writer's keys, while its handle lives (a self-seal).
        let own = old_writer.and_then(|writer| {
            let secrets = writer.secrets.lock();
            secrets.as_ref().map(|secrets| {
                (
                    secrets.signer.clone(),
                    writer.state.lock().ends.clone(),
                    secrets.predecessors.clone(),
                )
            })
        });
        if let Some((signer, ends, older)) = own {
            first.own = Some((signer, ends));
            predecessors.push(first);
            predecessors.extend(older);
        } else {
            predecessors.push(first);
            let mut cursor = old.clone();
            while predecessors.len() < MAX_PREDECESSORS {
                let Ok(Some(older)) = self.predecessor(&cursor).await else {
                    break;
                };
                let Some(next) = entry(&older, &cursor.genesis.predecessor) else {
                    break;
                };
                predecessors.push(next);
                cursor = older;
            }
        }
        predecessors.truncate(MAX_PREDECESSORS);
        predecessors
    }

    /// Fences an unused prepared segment's keepers without touching `K_S`.
    /// Called only when the Hot CAS definitely did not succeed (never on an
    /// ambiguous CAS).
    pub(super) async fn fence_unused(&self, segment: &SegmentRef) {
        let _ = futures::future::join_all(segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Fence {
                    segment: segment.id,
                },
            )
        }))
        .await;
    }

    /// [`Self::admit`] alone, for the integration test that hands a new
    /// writer forged successors (`tests/log/genesis.rs`). Only under the
    /// off-by-default `testing` feature, which `logkeeper-testkit` turns on in
    /// test builds; no production build has it.
    #[cfg(feature = "testing")]
    #[doc(hidden)]
    pub async fn admit_successor(
        &self,
        genesis: &SegmentGenesis,
        old: &SegmentRef,
    ) -> ReadResult<()> {
        self.admit(genesis, old).await
    }

    pub(super) async fn admit(&self, genesis: &SegmentGenesis, old: &SegmentRef) -> ReadResult<()> {
        let Predecessor::Segment {
            id,
            end,
            chain,
            seal,
            fence,
            ..
        } = &genesis.predecessor
        else {
            return Ok(());
        };
        if *id != old.id {
            return Err(Refusal::Corrupted);
        }
        fence.admits(old, *end, chain, false, self.verifier())?;
        let bound = match seal {
            None => *end == old.genesis.predecessor_end() && *chain == chain_base(old.id),
            Some(seal) => {
                seal.last == *end
                    && seal.chain == *chain
                    && seal_verifies(&old.genesis, old.id, seal)
            }
        };
        if !bound {
            return Err(Refusal::Corrupted);
        }
        let replies = futures::future::join_all(
            old.genesis
                .members
                .iter()
                .map(|m| self.call(m.keeper, SegRequest::Query { segment: old.id })),
        )
        .await;
        let mut answered = 0;
        let mut signed = Lsn(0);
        for reply in replies {
            if let Ok(SegReply::State(state) | SegReply::Fenced(state)) = reply {
                answered += 1;
                if let Some(seal) = state.signed
                    && seal_verifies(&old.genesis, old.id, &seal)
                {
                    signed = signed.max(seal.commit);
                }
            }
        }
        if answered < QUORUM {
            return Err(Refusal::Unreachable);
        }
        if signed > *end {
            return Err(Refusal::Corrupted);
        }
        Ok(())
    }
}

async fn lane(
    port: Arc<dyn KeeperPort>,
    config: LogConfig,
    keeper: KeeperId,
    mut jobs: mpsc::UnboundedReceiver<Job>,
    stop: CancellationToken,
) {
    loop {
        let (request, reply) = tokio::select! {
            _ = stop.cancelled() => return,
            job = jobs.recv() => match job { Some(job) => job, None => return },
        };
        let mut outcome = Err(PortError::Unreachable);
        for attempt in 0..=config.retries {
            outcome =
                match tokio::time::timeout(config.call_timeout, port.call(keeper, request.clone()))
                    .await
                {
                    Ok(reply) => reply,
                    Err(_) => Err(PortError::TimedOut),
                };
            match &outcome {
                Ok(_) => break,
                Err(_) if matches!(request, SegRequest::Beacon { .. }) => break,
                Err(_) if attempt < config.retries => {
                    tokio::time::sleep(Duration::from_millis(5 << attempt)).await;
                }
                Err(_) => {}
            }
        }
        let _ = reply.send(outcome);
    }
}

async fn beacons(writer: Arc<WriterCore>, config: LogConfig) {
    loop {
        let idle_at = writer.state.lock().last_activity + config.beacon_interval;
        let notified = tokio::select! {
            _ = writer.stop.cancelled() => return,
            _ = writer.notify.notified() => true,
            _ = tokio::time::sleep_until(idle_at) => false,
        };
        if notified {
            tokio::time::sleep(config.beacon_delay).await;
        }
        let strong = &writer;
        // The handle dropped: no key signs any more.
        let Some(signer) = strong.signer() else {
            return;
        };
        let request = {
            let mut state = strong.state.lock();
            let now = Instant::now();
            if strong.created_at.elapsed() >= config.segment_lifetime {
                state.broken = Some(Refusal::Expired);
                return;
            }
            let due = state.commit > state.beaconed
                || now >= state.last_activity + config.beacon_interval;
            if state.broken.is_some() {
                return;
            }
            if !due {
                continue;
            }
            state.beaconed = state.commit;
            state.last_activity = now;
            SegRequest::Beacon {
                segment: strong.segment.id,
                // HEADS-v1 H1: the last batch end re-signed from `ends`, its
                // span and `previous` kept (the empty beacon before any
                // batch): a keeper refuses any other `previous` at that end.
                seal: state.beacon_end().seal(&signer, strong.segment.id, state.commit),
            }
        };
        for receiver in strong.send(&request) {
            let watch = Arc::downgrade(strong);
            tokio::spawn(async move {
                let error = match receiver.await {
                    Ok(Ok(SegReply::Refused(SegRefusal::Fenced))) => Refusal::Fenced,
                    Ok(Ok(SegReply::Refused(SegRefusal::Expired | SegRefusal::NotFound))) => {
                        Refusal::Expired
                    }
                    // HEADS-v1, "Equivocation reaches the writer": another
                    // holder of the writer key signed a disagreeing seal.
                    // The capability is compromised: its next append
                    // refuses `Fenced` before sending, and it reseals.
                    Ok(Ok(SegReply::Refused(SegRefusal::Equivocated { .. }))) => Refusal::Fenced,
                    _ => return,
                };
                if let Some(writer) = watch.upgrade() {
                    writer.mark(error);
                }
            });
        }
    }
}
