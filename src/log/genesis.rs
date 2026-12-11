use std::collections::HashSet;
use std::sync::Arc;

use logkeeper_contract::{
    DbRef, FeedKey, HeadVersion, KeeperId, Key32, LOG_FORMAT, Lsn, Predecessor, QUORUM, ReadResult,
    Refusal, SegmentGenesis, SegmentRef, Signer, chain_base,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest, seal_verifies};

use crate::writer::{MAX_PREDECESSORS, SealedPredecessor, WriterCore, WriterHandle, WriterTuning};

use super::{Log, random_nonce, refusal_error, segment_key_error};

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
        let issued_ms = (self.wall_clock)()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Refusal::Unreachable)?
            .as_millis()
            .max(1); // Zero is the keepers' initial genesis floor.
        let nonce = (issued_ms << 64) | u128::from(placement_nonce as u64);
        for attempt in 0..GENESIS_ATTEMPTS {
            // A fresh writer key and data key per attempt: an attempt that
            // loses leaves an orphan K_S, and that K_S must wrap a key that
            // never sealed anything (one data key per K_S, one K_S per data
            // key), so dropping the installed segment's K_S erases it.
            #[cfg(test)]
            let signer = match self.test_signer_seed {
                Some(seed) => Signer::from_seed(&seed),
                None => Signer::generate()?,
            };
            #[cfg(not(test))]
            let signer = Signer::generate()?;
            let data_key = Key32::random().map_err(|_| Refusal::Unreachable)?;
            let Some(members) = self
                .segments
                .io
                .keepers
                .lock()
                .choose(placement_nonce, &exclude)
            else {
                return Err(last_error);
            };
            let genesis = SegmentGenesis {
                domain: self.heads.domain.clone(),
                format: LOG_FORMAT,
                db: db.clone(),
                feed_key: feed_key.clone(),
                writer: self.key(),
                writer_node: self.segments.io.port.node(),
                segment_key: signer.public_key(),
                base,
                predecessor: predecessor.clone(),
                members: members.clone(),
                masking_base: masking,
                nonce,
            };
            let seg_id = genesis.id();
            let key_fut = self
                .segments
                .segment_keys
                .create(db, seg_id, expected, &data_key);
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
                        last_error = refusal_error(refusal);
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
                    return Err(key_res
                        .err()
                        .map_or(Refusal::Unreachable, segment_key_error));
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
        let config = self.config();
        let tuning = WriterTuning {
            call_timeout: config.call_timeout,
            retries: config.retries,
            segment_lifetime: config.segment_lifetime,
            max_segment_records: config.max_segment_records,
            pipeline_depth: config.pipeline_depth,
        };
        let id = segment.id;
        let writer = WriterCore::start(
            segment,
            signer,
            data_key,
            predecessors,
            self.segments.io.port.clone(),
            tuning,
        );
        if !self.segments.local.lock().install(id, &writer) {
            writer.mark(Refusal::Fenced);
            writer.halt();
        }
        WriterHandle::new(writer, Arc::new(self.clone()))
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
        let own = old_writer.and_then(WriterCore::predecessor_material);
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
        let replies = futures::future::join_all(segment.genesis.members.iter().map(|m| {
            self.call(
                m.keeper,
                SegRequest::Fence {
                    segment: segment.id,
                },
            )
        }))
        .await;
        for (member, response) in segment.genesis.members.iter().zip(replies) {
            if !matches!(&response, Ok(SegReply::State(state)) if state.is_fenced()) {
                eprintln!(
                    "logkeeper: could not fence unused segment {:?} at {:?}: {response:?}",
                    segment.id, member.keeper
                );
            }
        }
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
        fence.admits(
            old,
            *end,
            chain,
            logkeeper_contract::Admit::Fenced,
            self.verifier(),
        )?;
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
            if let Ok(SegReply::State(state)) = reply {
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
