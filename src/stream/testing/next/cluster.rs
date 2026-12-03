//! The fixture lifecycle over real kernel keepers.

use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use bytes::Bytes;
use futures::{StreamExt, stream::FuturesUnordered};
use journal_contract::next::{
    Epoch, Genesis, Guard, Identity, Journal, JournalError, Lsn, Mode, Reader, StreamId,
};
use journal_history::{
    JournalId, KeeperId, LinkIndex, Signer,
    attest::{
        Anchor, Authority, Certificate, RosterEntry, RosterRecord, VerifiedChain, VerifiedCut,
        VerifiedPage,
    },
    kernel::{Genesis as KernelGenesis, Member, Params, Tenure},
    stamp::{Stamp, VerifiedStamps, verify_stamps},
};

use super::super::pki::derive_id;
use super::backend::Backend;
use super::faults::{Faults, Faulty};
use super::media::{Media, Slot};
use super::options::Options;
use crate::stream::{
    journal::verify_possession,
    keeper::engine::KernelKeeper,
    kwire::{Reply, Request, Transport},
    placement::{MemberStatus, due},
    proposer::{
        driver::{
            RPC_TIMEOUT,
            next::{RepairProbe, probe_copy},
        },
        watch,
    },
    repair::pass::{Repairer, Result as RepairResult},
    testing::dst::Io,
    transport::{Credentials, identity_id, named_url},
    writer::{session::Writer, verify as proof_reader},
};

/// The writer the harness uses for setup.
pub const HARNESS_WRITER: &str = "urn:logkeeper:client:kernel-harness";
/// The separate credential used only for guarded custody moves.
pub const HARNESS_REPAIRER: &str = "urn:logkeeper:client:kernel-harness-repair";
const MOVE_WRITER: &str = "urn:logkeeper:client:kernel-harness-move";

/// Real next keepers on persistent media, with socketless or loopback RPCs.
pub struct Cluster {
    options: Options,
    backend: Backend,
    media: Media,
    slots: Vec<Slot>,
    members: Vec<RosterEntry>,
    anchor: Arc<Anchor>,
    params: Params,
    roster_at: Lsn,
    faults: Arc<Faults>,
    scheduled: Option<Io>,
    proposals: AtomicU64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncedCopy {
    pub keeper: KeeperId,
    pub zone: String,
    pub stream: StreamId,
    pub at: Lsn,
    pub bytes: Bytes,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StampWitness {
    pub roster_at: Lsn,
    pub stamps: Vec<Stamp>,
    pub verified: VerifiedStamps,
}

impl Cluster {
    pub async fn start(options: Options) -> io::Result<Self> {
        Self::launch(options, true, None).await
    }

    pub async fn in_memory(options: Options) -> io::Result<Self> {
        Self::launch(options, false, None).await
    }

    /// Run socketless signed keepers on the caller's packet and WAL queue.
    pub async fn scheduled(options: Options, io: Io) -> io::Result<Self> {
        Self::launch(options, false, Some(io)).await
    }

    async fn launch(mut options: Options, tls: bool, scheduled: Option<Io>) -> io::Result<Self> {
        let params = options.params()?;
        let count = options
            .keepers
            .checked_add(options.spares)
            .ok_or_else(|| invalid("too many keepers"))?;
        options.principals.writers.push(HARNESS_WRITER.to_owned());
        options.principals.writers.push(MOVE_WRITER.to_owned());
        options
            .principals
            .repairers
            .push(HARNESS_REPAIRER.to_owned());
        let media = Media::open(options.directory.as_deref())?;
        let slots = media.load_slots()?.unwrap_or_else(|| {
            (0..count)
                .map(|index| {
                    Slot::new(
                        index,
                        0,
                        options.zones[index % options.zones.len()].clone(),
                        options.seed,
                    )
                })
                .collect()
        });
        if slots.len() != count {
            return Err(invalid(
                "persistent keeper count differs from the configuration",
            ));
        }
        media.save_slots(&slots)?;
        let members = slots
            .iter()
            .map(|slot| slot.roster_entry(&media, options.seed, options.timed))
            .collect::<io::Result<Vec<_>>>()?;
        let anchor_path = media.path().join("anchor");
        let anchor = match fs::read(&anchor_path) {
            Ok(bytes) => Anchor::decode(&bytes).map_err(other)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut journal_options = options.clone();
                // The system's roster records have their own limits. Small
                // conformance payload fixtures still need to enroll spares.
                journal_options.limits = Default::default();
                let journal = JournalId(derive_id(options.seed, "next/journal"));
                let anchor = Anchor::new(
                    journal,
                    journal_options.params()?,
                    members[..options.keepers].to_vec(),
                )
                .map_err(other)?;
                fs::write(anchor_path, anchor.bytes())?;
                anchor
            }
            Err(error) => return Err(error),
        };
        let faults: Arc<Faults> = Arc::default();
        let backend = Backend::new(
            &media,
            tls,
            &options.principals,
            faults.clone(),
            scheduled.clone(),
        )?;
        let mut cluster = Self {
            options,
            media,
            slots,
            members,
            backend,
            anchor: Arc::new(anchor),
            params,
            roster_at: Lsn(0),
            faults,
            scheduled,
            proposals: AtomicU64::new(0),
        };
        let started = async {
            for index in 0..cluster.slots.len() {
                if !cluster.slots[index].lost {
                    cluster.boot(index).await?;
                }
            }
            cluster.save_routes()?;
            if cluster.options.initialize {
                cluster.initialize().await?;
            }
            Ok(())
        }
        .await;
        if let Err(error) = started {
            let _ = cluster.shutdown().await;
            return Err(error);
        }
        Ok(cluster)
    }

    async fn boot(&mut self, index: usize) -> io::Result<()> {
        let slot = &mut self.slots[index];
        let entry = self.members[index].clone();
        self.backend.boot(&self.media, slot, entry).await?;
        self.media.save_slots(&self.slots)
    }

    async fn initialize(&mut self) -> io::Result<()> {
        let writer = self.journal(HARNESS_WRITER)?;
        let stream = writer
            .create(contract_genesis(self.anchor.genesis()))
            .await
            .map_err(other)?;
        let head = writer
            .head(stream, Mode::Acknowledged)
            .await
            .map_err(other)?
            .head;
        let mut enrolled = self
            .anchor
            .initial()
            .iter()
            .map(|entry| entry.member.keeper)
            .collect::<std::collections::HashSet<_>>();
        let mut from = Lsn(1);
        while from <= head {
            let page = writer
                .read(stream, from, 128, Duration::ZERO)
                .await
                .map_err(other)?;
            if page.records.is_empty() {
                return Err(other("journal roster is incomplete"));
            }
            for (at, record) in page.records {
                if at > head {
                    break;
                }
                match RosterRecord::decode(&record).map_err(other)? {
                    RosterRecord::Enroll(entry) | RosterRecord::Rotate(entry) => {
                        enrolled.insert(entry.member.keeper);
                    }
                    RosterRecord::Retire(keeper) => {
                        enrolled.remove(&keeper);
                    }
                }
                from = Lsn(at.0 + 1);
            }
        }
        self.roster_at = head;
        for keeper in self.ids() {
            if self.backend.running(keeper) && !enrolled.contains(&keeper) {
                let entry = self.enrollment(keeper).await?;
                self.append_roster([RosterRecord::Enroll(entry)]).await?;
            }
        }
        Ok(())
    }

    async fn enrollment(&self, keeper: KeeperId) -> io::Result<RosterEntry> {
        let transport = self.transport(HARNESS_WRITER)?;
        let Reply::Enrollment { entry, possession } = transport
            .call(keeper, Request::Enrollment)
            .await
            .map_err(other_debug)?
        else {
            return Err(other("keeper did not serve enrollment"));
        };
        if entry.member.keeper != keeper
            || !verify_possession(keeper, &entry.member.key, &possession)
        {
            return Err(other("keeper enrollment possession check failed"));
        }
        Ok(entry)
    }

    async fn append_roster(
        &mut self,
        records: impl IntoIterator<Item = RosterRecord>,
    ) -> io::Result<()> {
        let writer = self.journal(HARNESS_WRITER)?;
        let stream = self.anchor.stream();
        let epoch = self.next_epoch(stream).await?;
        let mut head = writer
            .seal(stream, epoch, Guard::None)
            .await
            .map_err(other)?;
        for record in records {
            let at = Lsn(head
                .0
                .checked_add(1)
                .ok_or_else(|| other("journal is full"))?);
            head = writer
                .append(
                    stream,
                    epoch,
                    at,
                    vec![Bytes::from(record.bytes().map_err(other)?)],
                )
                .await
                .map_err(other)?;
        }
        self.roster_at = head;
        Ok(())
    }

    pub fn url(&self) -> String {
        let endpoints: Vec<_> = self
            .slots
            .iter()
            .filter(|slot| !slot.lost)
            .map(|slot| (slot.keeper, self.backend.address(slot)))
            .collect();
        named_url(&endpoints)
    }

    pub fn credentials(&self, principal: &str) -> io::Result<Credentials> {
        self.backend.credentials(principal)
    }

    pub fn anchor(&self) -> &Anchor {
        &self.anchor
    }

    pub fn anchor_file(&self) -> PathBuf {
        self.media.path().join("anchor")
    }

    pub fn ids(&self) -> Vec<KeeperId> {
        self.slots.iter().map(|slot| slot.keeper).collect()
    }

    pub fn keepers(&self) -> Vec<KeeperId> {
        self.slots[..self.options.keepers]
            .iter()
            .map(|slot| slot.keeper)
            .collect()
    }

    pub fn spares(&self) -> Vec<KeeperId> {
        self.slots[self.options.keepers..]
            .iter()
            .map(|slot| slot.keeper)
            .collect()
    }

    pub fn params(&self) -> Params {
        self.params
    }

    pub fn store_identity(&self, keeper: KeeperId) -> io::Result<Vec<u8>> {
        let slot = &self.slots[self.index(keeper)?];
        fs::read(slot.identity(&self.media).join("store_id"))
    }

    /// A canonical genesis under the fixture's current roster snapshot.
    pub fn genesis(&self, nonce: u128) -> Genesis {
        let initial = self.anchor.genesis();
        let members = self.members[..self.options.keepers]
            .iter()
            .map(|entry| (entry.member, entry.zone.clone()))
            .collect();
        contract_genesis(&KernelGenesis {
            journal: initial.journal,
            creator: identity_id(&Identity::from_static(HARNESS_WRITER)),
            nonce,
            roster_at: self.roster_at,
            params: self.params,
            members,
        })
    }

    pub fn transport(&self, principal: &str) -> io::Result<Arc<dyn Transport>> {
        let transport = self.backend.transport(principal)?;
        Ok(Arc::new(Faulty {
            principal: principal.to_owned(),
            transport,
            faults: self.faults.clone(),
            scheduled: self.scheduled.clone(),
        }))
    }

    pub fn journal(&self, principal: &str) -> io::Result<Writer> {
        let transport = self.transport(principal)?;
        let proofs = self.backend.proofs(self.anchor.clone(), transport);
        let Some(seed) = self
            .options
            .seed
            .filter(|_| self.options.directory.is_none())
        else {
            return Ok(Writer::new(proofs.clone(), self.anchor.clone(), proofs));
        };
        let counter = self
            .proposals
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |counter| {
                counter.checked_add(1)
            })
            .map_err(|_| other("fixture proposal sequence exhausted"))?;
        let proposal = derive_id(Some(seed), &format!("next/proposal/{principal}/{counter}"));
        Ok(Writer::with_proposal(
            proofs.clone(),
            self.anchor.clone(),
            proofs,
            proposal,
        ))
    }

    pub fn reader(&self, principal: &str) -> io::Result<impl Reader + use<>> {
        self.journal(principal)
    }

    pub async fn stop(&mut self, keeper: KeeperId) -> io::Result<()> {
        self.index(keeper)?;
        self.backend.stop(keeper).await
    }

    pub async fn restart(&mut self, keeper: KeeperId) -> io::Result<()> {
        let index = self.index(keeper)?;
        if self.slots[index].lost {
            return Err(invalid("a lost keeper must receive a new identity"));
        }
        self.boot(index).await?;
        self.save_routes()
    }

    pub async fn wipe(&mut self, keeper: KeeperId) -> io::Result<KeeperId> {
        let index = self.index(keeper)?;
        self.stop(keeper).await?;
        let current = &self.slots[index];
        let generation = current
            .generation
            .checked_add(1)
            .ok_or_else(|| other("keeper generation exhausted"))?;
        erase(&self.media.keeper(keeper))?;
        self.backend.remove(keeper);
        self.slots[index] = Slot::new(index, generation, current.zone.clone(), self.options.seed);
        self.members[index] =
            self.slots[index].roster_entry(&self.media, self.options.seed, self.options.timed)?;
        self.boot(index).await?;
        self.save_routes()?;
        let fresh = self.slots[index].keeper;
        if self.options.initialize {
            let entry = self.enrollment(fresh).await?;
            self.append_roster([RosterRecord::Retire(keeper), RosterRecord::Enroll(entry)])
                .await?;
        }
        Ok(fresh)
    }

    pub fn partition(&self, principal: &str, keeper: KeeperId) {
        self.faults
            .partition(identity_id(&Identity::from(principal)), keeper);
    }

    /// Mount a new history key under the same KeeperId and retain old signers.
    pub async fn rotate_history_key(&mut self, keeper: KeeperId) -> io::Result<()> {
        let index = self.index(keeper)?;
        if self.slots[index].lost {
            return Err(invalid("a lost keeper must receive a new identity"));
        }
        self.stop(keeper).await?;
        let mut slot = self.slots[index].clone();
        slot.history_generation = slot
            .history_generation
            .checked_add(1)
            .ok_or_else(|| other("key generation exhausted"))?;
        slot.provision_history_key(&self.media, self.options.seed)?;
        self.members[index] =
            slot.roster_entry(&self.media, self.options.seed, self.options.timed)?;
        self.slots[index] = slot;
        self.boot(index).await?;
        self.save_routes()?;
        if self.options.initialize {
            let entry = self.enrollment(keeper).await?;
            self.append_roster([RosterRecord::Rotate(entry)]).await?;
        }
        Ok(())
    }

    pub fn heal(&self) {
        self.faults.heal();
    }

    pub fn slow(&self, keeper: KeeperId, delay: Duration) {
        self.faults.slow(keeper, delay);
    }

    pub async fn move_stream(&self, stream: StreamId) -> io::Result<Epoch> {
        self.move_with_tenure(stream, MOVE_WRITER, Tenure::Writer)
            .await
    }

    /// Run one guarded repair pass and return the streams it restored.
    pub async fn repair_now(&self, lost: KeeperId) -> io::Result<Vec<StreamId>> {
        let transport = self.transport(HARNESS_REPAIRER)?;
        let proofs = self.backend.proofs(self.anchor.clone(), transport);
        let mut keepers = self.ids();
        keepers.push(lost);
        let repairer = Repairer::for_transport(
            proofs.clone(),
            self.anchor.clone(),
            proofs,
            keepers,
            Duration::ZERO,
            2,
        );
        Ok(repairer
            .pass()
            .await
            .results
            .into_iter()
            .filter_map(|(stream, result)| {
                matches!(result, RepairResult::Restored { .. }).then_some(stream)
            })
            .collect())
    }

    pub async fn move_stream_custody(&self, stream: StreamId) -> io::Result<Epoch> {
        let writer = self.journal(HARNESS_REPAIRER)?;
        let quiet = writer
            .verified_chain(stream)
            .await
            .map_err(other)?
            .params()
            .quiet_ms;
        tokio::time::sleep(Duration::from_millis(quiet)).await;
        self.move_with_tenure(stream, HARNESS_REPAIRER, Tenure::Custody)
            .await
    }

    async fn move_with_tenure(
        &self,
        stream: StreamId,
        principal: &str,
        tenure: Tenure,
    ) -> io::Result<Epoch> {
        let mover = self.journal(principal)?;
        let basis = mover.verified_chain(stream).await.map_err(other)?;
        self.move_controls(&basis).await?;
        let epoch = self.next_epoch(stream).await?;
        let retry_until = tokio::time::Instant::now() + RPC_TIMEOUT;
        loop {
            match mover
                .seal_with_tenure(stream, epoch, tenure, Guard::None)
                .await
            {
                Ok(_) => break,
                Err(JournalError::Unavailable | JournalError::Active { .. })
                    if tenure == Tenure::Custody && tokio::time::Instant::now() < retry_until =>
                {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(error) => return Err(other(error)),
            }
        }
        self.move_active(&mover, stream).await?;
        Ok(epoch)
    }

    pub(crate) async fn move_active(&self, writer: &Writer, stream: StreamId) -> io::Result<()> {
        let chain = writer.verified_chain(stream).await.map_err(other)?;
        let (status, unavailable) = self.move_controls(&chain).await?;
        if writer
            .watch(&chain, &status, &unavailable, 0)
            .await
            .map_err(other)?
        {
            return Ok(());
        }
        Err(other("stream placement changed before the move"))
    }

    async fn move_controls(
        &self,
        chain: &VerifiedChain,
    ) -> io::Result<(Vec<MemberStatus>, Vec<KeeperId>)> {
        let transport = self.transport(HARNESS_WRITER)?;
        let watch::Snapshot {
            mut status,
            unavailable,
        } = watch::sample(&transport, chain, &Default::default()).await;
        if due(&status, 0).is_some() {
            return if Writer::can_move(chain, &status, &unavailable).map_err(other)? {
                Ok((status, unavailable))
            } else {
                Err(other("no enrolled spare can replace the missing member"))
            };
        }
        for slot in 0..status.len() {
            status[slot] = MemberStatus::NotFound;
            if Writer::can_move(chain, &status, &unavailable).map_err(other)? {
                return Ok((status, unavailable));
            }
            status[slot] = MemberStatus::Healthy;
        }
        Err(other("no enrolled spare can replace an ensemble member"))
    }

    async fn next_epoch(&self, stream: StreamId) -> io::Result<Epoch> {
        let transport = self.transport(HARNESS_WRITER)?;
        let mut replies = FuturesUnordered::new();
        for keeper in self.ids() {
            replies.push(probe_copy(transport.clone(), stream, keeper));
        }
        let mut highest = 0;
        while let Some(reply) = replies.next().await {
            if let RepairProbe::Live {
                promised: Some(ballot),
                ..
            } = reply
            {
                highest = highest.max(ballot.epoch);
            }
        }
        highest
            .checked_add(1)
            .map(Epoch)
            .ok_or_else(|| other("epoch exhausted"))
    }

    pub fn shift_timed_clock(&self, keeper: KeeperId, micros: i64) -> io::Result<()> {
        let clock = self.backend.clock(keeper)?;
        if !clock.shift(micros) {
            return Err(invalid("stamp clock offset overflow"));
        }
        Ok(())
    }

    pub fn late_stamp(&self, keeper: KeeperId, cutoff_micros: i64) -> io::Result<()> {
        self.backend.clock(keeper)?.late_stamp(cutoff_micros);
        Ok(())
    }

    pub async fn stamp(&self, keeper: KeeperId, challenge: [u8; 32]) -> io::Result<Stamp> {
        match self
            .transport(HARNESS_WRITER)?
            .call(keeper, Request::Stamp { challenge })
            .await
            .map_err(other_debug)?
        {
            Reply::Stamp(stamp) => Ok(stamp),
            _ => Err(other("keeper did not serve a stamp")),
        }
    }

    /// Collect real stamps against a verified stream and return its roster coordinate.
    pub async fn stamp_witness(
        &self,
        stream: StreamId,
        challenge: [u8; 32],
    ) -> io::Result<StampWitness> {
        let writer = self.journal(HARNESS_WRITER)?;
        let chain = writer.verified_chain(stream).await.map_err(other)?;
        let pending = chain
            .ensemble()
            .iter()
            .map(|(member, _)| async move {
                let stamp = self.stamp(member.keeper, challenge).await?;
                if stamp.keeper != member.keeper {
                    return Err(invalid("stamp response names another keeper"));
                }
                Ok(stamp)
            })
            .collect::<FuturesUnordered<_>>();
        let mut stamps = pending
            .filter_map(|result| async { result.ok() })
            .collect::<Vec<_>>()
            .await;
        stamps.sort_unstable_by_key(|stamp| stamp.keeper);
        let verified = verify_stamps(&chain, &challenge, &stamps).map_err(other)?;
        Ok(StampWitness {
            roster_at: chain.roster_end(),
            stamps,
            verified,
        })
    }

    /// Bytes present at this position after WAL sync, including stopped media.
    /// Call immediately when the journal returns an append acknowledgement.
    pub fn synced_copies(&self, stream: StreamId, at: Lsn) -> io::Result<Vec<SyncedCopy>> {
        let records = self.backend.synced_records_at(stream, at)?;
        Ok(self
            .slots
            .iter()
            .filter_map(|slot| {
                records.get(&slot.keeper).map(|bytes| SyncedCopy {
                    keeper: slot.keeper,
                    zone: slot.zone.clone(),
                    stream,
                    at,
                    bytes: bytes.clone(),
                })
            })
            .collect())
    }

    pub fn foreign_anchor(&self) -> Anchor {
        let initial = self
            .anchor
            .initial()
            .iter()
            .map(|entry| {
                let (signer, _) = Signer::generate();
                RosterEntry {
                    member: Member {
                        keeper: KeeperId(derive_id(None, "next/foreign/keeper")),
                        key: signer.public_key(),
                    },
                    zone: entry.zone.clone(),
                    attestation: None,
                }
            })
            .collect();
        Anchor::new(
            JournalId(derive_id(None, "next/foreign/journal")),
            self.anchor.genesis().params,
            initial,
        )
        .expect("the source anchor establishes valid domains")
    }

    pub async fn lose(&mut self, keepers: &[KeeperId]) -> io::Result<()> {
        for &keeper in keepers {
            let index = self.index(keeper)?;
            self.stop(keeper).await?;
            erase(&self.slots[index].data(&self.media))?;
            self.backend.remove(keeper);
            self.slots[index].lost = true;
        }
        self.save_routes()
    }

    /// Append records while withholding this stream's certificate stores until `heal`.
    pub async fn uncertified_tail(&self, stream: StreamId, records: u64) -> io::Result<Lsn> {
        let writer = self.journal(HARNESS_WRITER)?;
        if records == 0 {
            return writer
                .head(stream, Mode::Acknowledged)
                .await
                .map(|view| view.head)
                .map_err(other);
        }
        self.faults.suppress_store(stream);
        let epoch = self.next_epoch(stream).await?;
        let mut last = writer
            .seal(stream, epoch, Guard::None)
            .await
            .map_err(other)?;
        for _ in 0..records {
            let at = Lsn(last
                .0
                .checked_add(1)
                .ok_or_else(|| other("stream is full"))?);
            last = writer
                .append(stream, epoch, at, vec![Bytes::from_static(b"x")])
                .await
                .map_err(other)?;
        }
        tokio::time::timeout(RPC_TIMEOUT * 2, async {
            while self.faults.suppressed_through(stream) < Some(last) {
                // Publish again under the same ballot after fetching the proof
                // so the keeper takes the actual certificate store path.
                if writer.verified_chain(stream).await.is_ok() {
                    let _ = writer.seal(stream, epoch, Guard::None).await;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| other("the uncertified tail never reached the certificate store"))?;
        Ok(last)
    }

    /// Alter the selected keeper's stored signature, preserving its statement.
    pub async fn forge_certified_head(
        &mut self,
        keeper: KeeperId,
        stream: StreamId,
    ) -> io::Result<()> {
        let index = self.index(keeper)?;
        let running = self.backend.running(keeper);
        if running {
            self.stop(keeper).await?;
        }
        let slot = &self.slots[index];
        let forged = KernelKeeper::forge_certified_head(
            &slot.identity(&self.media),
            &slot.data(&self.media),
            keeper,
            stream,
        )
        .await;
        if running {
            let restarted = self.restart(keeper).await;
            forged.and(restarted)
        } else {
            forged
        }
    }

    /// Fetch and authenticate the selected survivor's stored cut, even after quorum loss.
    pub async fn stored_cut(
        &self,
        keeper: KeeperId,
        stream: StreamId,
        authority: &Authority,
    ) -> io::Result<VerifiedCut> {
        let (_, survivor) = self.verified_survivor(keeper, stream, authority).await?;
        Ok(survivor.cut().clone())
    }

    pub async fn salvage_read(
        &self,
        keeper: KeeperId,
        stream: StreamId,
        authority: &Authority,
        from: Lsn,
        max: u32,
    ) -> io::Result<VerifiedPage> {
        let (reader, survivor) = self.verified_survivor(keeper, stream, authority).await?;
        let archive = reader.salvage_archive(&survivor).await.map_err(other)?;
        reader
            .salvage_read(&survivor, &archive, from, max)
            .await
            .map_err(other)
    }

    async fn verified_survivor(
        &self,
        keeper: KeeperId,
        stream: StreamId,
        authority: &Authority,
    ) -> io::Result<(proof_reader::Reader, proof_reader::Survivor)> {
        let reader =
            proof_reader::Reader::new(self.anchor.clone(), self.transport(HARNESS_WRITER)?);
        let head = self.stored_certificate(keeper, stream).await?;
        let survivor = reader
            .survivor(keeper, stream, authority.clone(), head)
            .map_err(other)?;
        Ok((reader, survivor))
    }

    pub(in crate::stream::testing) async fn stored_certificate(
        &self,
        keeper: KeeperId,
        stream: StreamId,
    ) -> io::Result<Certificate> {
        let reply = self
            .transport(HARNESS_WRITER)?
            .call(
                keeper,
                Request::Chain {
                    stream,
                    from: LinkIndex(0),
                },
            )
            .await
            .map_err(other_debug)?;
        let Reply::Chain {
            certified: Some(head),
            ..
        } = reply
        else {
            return Err(other("keeper has no stored certified head"));
        };
        Ok(head)
    }

    pub async fn shutdown(&mut self) -> io::Result<()> {
        let mut stopped = Ok(());
        for keeper in self.ids() {
            stopped = stopped.and(self.stop(keeper).await);
        }
        stopped
    }

    fn index(&self, keeper: KeeperId) -> io::Result<usize> {
        self.slots
            .iter()
            .position(|slot| slot.keeper == keeper)
            .ok_or_else(|| invalid("unknown keeper"))
    }

    fn save_routes(&self) -> io::Result<()> {
        self.media.save_slots(&self.slots)?;
        fs::write(self.media.path().join("url"), self.url() + "\n")
    }
}

fn contract_genesis(genesis: &KernelGenesis) -> Genesis {
    Genesis::new(Bytes::from(
        genesis.bytes().expect("validated keeper fixture"),
    ))
}

fn erase(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn other(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

fn other_debug(error: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("{error:?}"))
}
