//! The act port: the only place the reconciler has an effect (R5).
//!
//! It runs one [`Act`] at a time under the reconciler's `steward`
//! certificate (OD-SP11): `urn:logkeeper:role:steward` in the cell, with the
//! keeper pool as its pool and the journal it serves. That role lets keepers
//! admit
//!
//! - `Custody` claims on any segment whose genesis lies in the cell, whose
//!   `Extend` must keep both scopes, the journal, the parameters, the
//!   durability and the config (P1, OD-SP5);
//! - a `Writer` claim on the journal's own log, whose writer scope is the
//!   keeper pool's, for roster records and roster snapshots;
//! - `RaiseCreateFloor` and `Forget` on the journal's keepers.
//!
//! It never claims a `Writer` tenure on a database log, appends data, trims,
//! ends, removes or destroys anything. Every tenure it claims it releases
//! (`release(None)`), so a waking holder's claim is granted at once.

use std::{collections::BTreeSet, io, sync::Arc, time::Duration};

use bytes::Bytes;
use futures::{StreamExt, future::join_all, stream};
use journal_contract::{Epoch, Journal, JournalError, Mode, Reader};
use journal_history::{
    KeeperId, Lsn, StreamId,
    attest::{RosterEntry, RosterRecord},
    kernel::{Ballot, Tenure},
};
use parking_lot::Mutex;

use crate::stream::{
    archive::Archive,
    journal::kernel::enrolled as enrollment,
    kwire::{Request, Transport},
    placement::SegmentStatus,
    writer::{Keepers, Sealed, successor_genesis},
};

use super::{
    fleet::{Fleet, FleetAction, Inventory, keeper_name},
    keepers::{self, Health},
    plan::{self, Act, Candidate, Cause, Claim, Move, Probe, Purpose, Sweep},
};

/// Keepers called at once by one act.
const FANOUT: usize = 32;
/// Claim attempts on the journal log before a snapshot check gives up.
const JOURNAL_CLAIMS: usize = 8;
/// Records a drill reads back from the archive and checks against leaves.
const DRILL_RECORDS: usize = 16;
/// How long a `Shed` mark asks a live writer to move a hot segment. The
/// keeper keeps it in memory only; the next sweep renews what it still wants.
const SHED_MS: u64 = 60_000;

/// What the custody path did to one log.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Outcome {
    Moved,
    /// Nothing to do: terminal, ended, or already healthy.
    Settled,
    /// A writer, an addressee or another steward holds it.
    Held,
    Unreachable,
    Degraded,
    Failed,
}

/// What an archive drill found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Verdict {
    Passed,
    /// The archive holds bytes that do not verify: an alarm.
    Failed,
    /// The archive or the keepers could not be read; try another round.
    Unavailable,
}

pub(crate) struct Steward {
    transport: Arc<dyn Transport>,
    keepers: Arc<Keepers>,
    fleet: Arc<dyn Fleet>,
    archive: Option<Archive>,
    health: Arc<Health>,
    silent_after: Duration,
    /// Keepers whose possession check failed definitely: a hint the roster
    /// class reads to abandon their launch.
    possession_failed: Mutex<BTreeSet<KeeperId>>,
}

impl Steward {
    pub(crate) fn new(
        transport: Arc<dyn Transport>,
        keepers: Arc<Keepers>,
        fleet: Arc<dyn Fleet>,
        archive: Option<Archive>,
        health: Arc<Health>,
        silent_after: Duration,
    ) -> Self {
        Self {
            transport,
            keepers,
            fleet,
            archive,
            health,
            silent_after,
            possession_failed: Mutex::default(),
        }
    }

    pub(crate) fn transport(&self) -> &Arc<dyn Transport> {
        &self.transport
    }

    pub(crate) fn keepers(&self) -> &Arc<Keepers> {
        &self.keepers
    }

    pub(crate) fn health(&self) -> &Arc<Health> {
        &self.health
    }

    pub(crate) fn possession_failed(&self, keeper: KeeperId) -> bool {
        self.possession_failed.lock().contains(&keeper)
    }

    pub(crate) fn forget_possession(&self, known: &BTreeSet<KeeperId>) {
        self.possession_failed.lock().retain(|keeper| known.contains(keeper));
    }

    // ---- roster and deploy ----------------------------------------------

    /// Run one roster or deploy act. `Snapshot`, custody and drill acts have
    /// their own entry points.
    pub(crate) async fn act(&self, act: &Act, inventory: &Inventory) -> io::Result<()> {
        let transport = &*self.transport;
        match act {
            Act::Register { instance, keeper } => {
                let address = inventory
                    .instances
                    .iter()
                    .find(|fleet| &fleet.instance.id == instance)
                    .and_then(|fleet| fleet.address.clone())
                    .ok_or_else(|| io::Error::other("the instance has no address yet"))?;
                self.fleet
                    .act(FleetAction::Register {
                        keeper: keeper_name(*keeper),
                        address,
                    })
                    .await
            }
            Act::Deregister { keeper } => {
                self.fleet
                    .act(FleetAction::Deregister {
                        keeper: keeper_name(*keeper),
                    })
                    .await
            }
            Act::Enroll { keeper } => match enrollment(transport, *keeper).await {
                Ok(entry) => self
                    .keepers
                    .change_roster(RosterRecord::Enroll(entry))
                    .await
                    .map(drop),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::InvalidData | io::ErrorKind::PermissionDenied
                    ) =>
                {
                    self.possession_failed.lock().insert(*keeper);
                    Err(error)
                }
                Err(error) => Err(error),
            },
            Act::CompleteLaunch { instance, proceed } => {
                self.fleet
                    .act(FleetAction::CompleteLaunch {
                        instance: instance.clone(),
                        proceed: *proceed,
                    })
                    .await
            }
            Act::Retire { keeper } => {
                let at = self
                    .keepers
                    .change_roster(RosterRecord::Retire(*keeper))
                    .await?;
                // Best effort: the plan raises it again until it holds.
                keepers::raise_floor(transport, *keeper, at).await;
                Ok(())
            }
            Act::RaiseFloor { keeper, to } => keepers::raise_floor(transport, *keeper, *to)
                .await
                .map(drop)
                .ok_or_else(|| io::Error::other("the keeper did not raise its floor")),
            Act::Forget { keeper } => {
                let listed = keepers::list(transport, *keeper, KeeperId(0))
                    .await
                    .ok_or_else(|| io::Error::other("the keeper's listing did not complete"))?;
                stream::iter(listed.into_iter().filter(|copy| copy.live))
                    .for_each_concurrent(FANOUT, |copy| async move {
                        keepers::forget(transport, *keeper, copy.segment).await;
                    })
                    .await;
                Ok(())
            }
            Act::Heartbeat { instance } => {
                self.fleet
                    .act(FleetAction::Heartbeat {
                        instance: instance.clone(),
                    })
                    .await
            }
            Act::Terminate { instance, replace } => {
                self.fleet
                    .act(FleetAction::Terminate {
                        instance: instance.clone(),
                        replace: *replace,
                    })
                    .await
            }
            Act::CompleteTerminate { instance } => {
                self.fleet
                    .act(FleetAction::CompleteTerminate {
                        instance: instance.clone(),
                    })
                    .await
            }
            Act::SetDesired { zone, desired } => {
                self.fleet
                    .act(FleetAction::SetDesired {
                        zone: zone.clone(),
                        desired: *desired,
                    })
                    .await
            }
            Act::Pin { instance, version } => {
                // The plan pins only while no keeper is in flight. Re-read the
                // pins just before writing, so two replicas that disagree on
                // the partition narrow to one restart at a time.
                let fresh = self.fleet.inventory().await?;
                let in_flight = fresh.instances.iter().any(|fleet| {
                    fleet.instance.id != *instance
                        && fleet
                            .instance
                            .pinned
                            .as_ref()
                            .is_some_and(|pinned| fleet.instance.running.as_ref() != Some(pinned))
                });
                if in_flight {
                    return Err(io::Error::other("another keeper is restarting"));
                }
                self.fleet
                    .act(FleetAction::Pin {
                        instance: instance.clone(),
                        version: version.clone(),
                    })
                    .await
            }
            Act::Snapshot | Act::Extend { .. } | Act::Verify { .. } => Err(
                io::Error::new(io::ErrorKind::InvalidInput, "not a roster or deploy act"),
            ),
        }
    }

    // ---- roster snapshot ---------------------------------------------------

    /// `Act::Snapshot`: claim a `Writer` tenure on the journal's own log and,
    /// if at least `every` roster records follow the newest snapshot, append
    /// the folded roster (in keeper order) as a `Snapshot` record at the
    /// head. The journal log stays one segment: AR5 binds every data
    /// segment to a roster proved from the anchor's own certified log
    /// (`JournalProof`), which an `Extend` would end. Returns whether a
    /// snapshot was written. Nothing is trimmed.
    ///
    /// After the release it points `archive/<journal log>/snapshot/<at>` at
    /// the newest snapshot, new or not (SPEC §5.11): create-only, so a
    /// crash between the append and the pointer is repaired by the next
    /// check. Pointers are hints a reader verifies; a failed pointer write
    /// costs readers a longer fold, never a wrong roster.
    pub(crate) async fn snapshot(&self, every: u64) -> io::Result<bool> {
        let journal = self.keepers.journal();
        let log = self
            .keepers
            .journal_log(journal)
            .ok_or_else(|| io::Error::other("no anchor for this journal"))?;
        let (ballot, sealed) = self.claim_journal(log).await?;
        let epoch = Epoch(ballot.epoch);
        let result = async {
            if sealed.ended {
                return Ok((false, Lsn(0)));
            }
            let roster = self
                .keepers
                .journal_roster(journal, true)
                .await
                .map_err(io::Error::other)?;
            if roster.at != sealed.head {
                return Err(io::Error::other(JournalError::Unavailable));
            }
            if !plan::snapshot_due(roster.snapshot_at, sealed.head, every) {
                return Ok((false, roster.snapshot_at));
            }
            let at = Lsn(sealed
                .head
                .0
                .checked_add(1)
                .ok_or_else(|| io::Error::other("journal roster is full"))?);
            let mut entries = roster.entries;
            entries.sort_by_key(|entry| entry.member.keeper);
            let record = RosterRecord::Snapshot(entries);
            let bytes = Bytes::from(record.bytes().map_err(io::Error::other)?);
            Journal::append(&*self.keepers, log, epoch, at, vec![bytes])
                .await
                .map_err(io::Error::other)?;
            Ok((true, at))
        }
        .await;
        let _ = Journal::release(&*self.keepers, log, epoch, None).await;
        let (written, newest) = result?;
        if newest > Lsn(0)
            && let Some(archive) = &self.archive
        {
            // Best effort: the next check writes it again.
            let _ = archive.point_snapshot(log, newest).await;
        }
        Ok(written)
    }

    /// A `Writer` claim on the journal log at an epoch above every one seen.
    async fn claim_journal(&self, log: StreamId) -> io::Result<(Ballot, Sealed)> {
        let view = Reader::head(&*self.keepers, log, Mode::Acknowledged)
            .await
            .map_err(io::Error::other)?;
        let mut last = view.epoch.unwrap_or(Epoch(0));
        for _ in 0..JOURNAL_CLAIMS {
            let epoch = Epoch(
                last.0
                    .checked_add(1)
                    .ok_or_else(|| io::Error::other("journal epoch is exhausted"))?,
            );
            let ballot = self.keepers.ballot(epoch, Tenure::Writer);
            match self.keepers.chain_claim(log, ballot).await {
                Ok(sealed) => return Ok((ballot, sealed)),
                Err(JournalError::Fenced { current, .. }) => last = current.max(epoch),
                Err(error) => return Err(io::Error::other(error)),
            }
        }
        Err(io::Error::other(JournalError::Unavailable))
    }

    // ---- custody and drill extends ------------------------------------------

    /// Steward `claim(Custody)` on the log `candidate.segment` belongs to,
    /// extend its tail away from every due member (or, for a drill, onto the
    /// same members) with scopes, parameters and durability unchanged, then
    /// `release(None)`.
    pub(crate) async fn custody(
        &self,
        candidate: &Candidate,
        purpose: Purpose,
        roster_end: Lsn,
        roster: &[RosterEntry],
    ) -> Outcome {
        let transport = &*self.transport;
        let Some(genesis) = keepers::genesis(transport, &candidate.ask, candidate.segment).await else {
            return Outcome::Unreachable;
        };
        let log = genesis.log_id();
        let quiet_ms = genesis.params.quiet_ms;
        // `head_lin`: a log released to nobody is claimable at once; an
        // ended one needs nothing. A failed read decides nothing: the probes
        // and the keepers do.
        let released = match Reader::head(&*self.keepers, log, Mode::Linearizable).await {
            Ok(view) if view.ended => return Outcome::Settled,
            Ok(view) => view.released && view.released_to.is_none(),
            Err(JournalError::Ended { .. }) => return Outcome::Settled,
            Err(_) => false,
        };
        let probes: Vec<Probe> = join_all(
            candidate
                .ask
                .iter()
                .map(|&keeper| keepers::observe(transport, keeper, candidate.segment)),
        )
        .await;
        let epoch = match plan::claim(genesis.params.n, &probes, quiet_ms, released, purpose) {
            Claim::Terminal => return Outcome::Settled,
            Claim::Active => {
                self.shed(candidate, purpose).await;
                return Outcome::Held;
            }
            Claim::Unreachable => return Outcome::Unreachable,
            Claim::Exhausted => return Outcome::Failed,
            Claim::At { epoch } => epoch,
        };
        // The session's ballot carries this process's tenure key and the
        // node id of its steward certificate (`holder_node`).
        let ballot = self.keepers.ballot(Epoch(epoch), Tenure::Custody);
        let sealed = match self.keepers.chain_claim(log, ballot).await {
            Ok(sealed) => sealed,
            Err(JournalError::Fenced { .. } | JournalError::Active { .. }) => {
                self.shed(candidate, purpose).await;
                return Outcome::Held;
            }
            Err(JournalError::Ended { .. }) => return Outcome::Settled,
            Err(_) => return Outcome::Unreachable,
        };
        let outcome = self
            .extend_claimed(log, ballot, &sealed, purpose, roster_end, roster)
            .await;
        // A custody tenure holds nothing: release it to nobody, so the next
        // claimer (a waking holder) is granted at once.
        let _ = Journal::release(&*self.keepers, log, Epoch(ballot.epoch), None).await;
        outcome
    }

    /// A hot segment under a live writer cannot be claimed: mark it shed on
    /// the overloaded keeper, whose `Observed.overloaded` the writer's
    /// placement watch reads as `Due::Overloaded` and extends away from
    /// (SPEC §5.6). Best effort; the next sweep renews it.
    async fn shed(&self, candidate: &Candidate, purpose: Purpose) {
        let Purpose::Repair(Sweep {
            keeper,
            cause: Cause::Overloaded { .. },
        }) = purpose
        else {
            return;
        };
        let request = Request::Shed {
            stream: candidate.segment,
            for_ms: SHED_MS,
        };
        let _ = self.transport.call(keeper, request).await;
    }

    async fn extend_claimed(
        &self,
        log: StreamId,
        ballot: Ballot,
        sealed: &Sealed,
        purpose: Purpose,
        roster_end: Lsn,
        roster: &[RosterEntry],
    ) -> Outcome {
        let transport = &*self.transport;
        // The tail may be a later segment than the candidate: judge it by
        // its own members.
        let tail = &sealed.tail;
        let tail_id = sealed.tail_id;
        let observed: Vec<(KeeperId, Probe)> = join_all(tail.members.iter().map(|(member, _)| async move {
            (member.keeper, keepers::observe(transport, member.keeper, tail_id).await)
        }))
        .await;
        let probe_of = |keeper: KeeperId| {
            observed
                .iter()
                .find(|(observed, _)| *observed == keeper)
                .map(|(_, probe)| *probe)
        };
        let Purpose::Repair(sweep) = purpose;
        let sweep = Some(sweep);
        let mut overloaded = self.health.overloaded();
        if let Some(sweep) = sweep
            && matches!(sweep.cause, Cause::Overloaded { .. })
        {
            overloaded.insert(sweep.keeper);
        }
        let silent_after_ms = u64::try_from(self.silent_after.as_millis()).unwrap_or(u64::MAX);
        let status = SegmentStatus::assess(
            tail,
            roster,
            |keeper| match probe_of(keeper) {
                Some(Probe::Live { .. }) => Some(true),
                Some(Probe::Absent) => Some(false),
                Some(Probe::Silent) | None => None,
            },
            |keeper| match sweep {
                // The roster class declared the keeper lost: it is due now.
                Some(Sweep { keeper: lost, cause: Cause::Lost }) if keeper == lost => silent_after_ms,
                _ => self.health.silent_for_ms(keeper),
            },
            &overloaded,
            silent_after_ms,
        );
        // Never place onto a keeper that is overloaded or not answering.
        let exclude: Vec<KeeperId> = overloaded
            .iter()
            .copied()
            .chain(
                roster
                    .iter()
                    .map(|entry| entry.member.keeper)
                    .filter(|&keeper| self.health.silent_for_ms(keeper) > 0),
            )
            .collect();

        match plan::after_seal(roster, log, tail, sealed.ended, &status, &exclude, purpose) {
            Move::Ended | Move::Healthy => Outcome::Settled,
            Move::NoMajority => Outcome::Unreachable,
            Move::Degraded => Outcome::Degraded,
            Move::Extend(members) => {
                let next = successor_genesis(
                    tail,
                    tail_id,
                    sealed.head,
                    ballot.epoch,
                    members,
                    roster_end,
                    tail.journal,
                    tail.writer_scope.clone(),
                    tail.reader_scope.clone(),
                    uuid::Uuid::new_v4().as_u128(),
                );
                if !plan::custody_preserves(tail, &next) {
                    return Outcome::Failed;
                }
                match self.keepers.extend_to(log, ballot, next).await {
                    Ok(_) => Outcome::Moved,
                    Err(JournalError::Fenced { .. } | JournalError::Active { .. }) => Outcome::Held,
                    Err(_) => Outcome::Failed,
                }
            }
        }
    }

    // ---- archive drill -------------------------------------------------------

    /// `Act::Verify`: verify the candidate segment's archived leaves and
    /// terminal from its base (`verify_snapshot`), then read back a sample of
    /// its archived records, each checked against its verified leaf.
    /// Read-only.
    pub(crate) async fn verify(&self, candidate: &Candidate) -> Verdict {
        let Some(archive) = &self.archive else {
            return Verdict::Unavailable;
        };
        let Some(genesis) = keepers::genesis(&*self.transport, &candidate.ask, candidate.segment).await
        else {
            return Verdict::Unavailable;
        };
        let log = genesis.log_id();
        let snapshot = match archive.verify_snapshot(log, &genesis).await {
            Ok(snapshot) => snapshot,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => return Verdict::Failed,
            Err(_) => return Verdict::Unavailable,
        };
        if snapshot.through() <= snapshot.base() {
            return Verdict::Passed;
        }
        let from = Lsn(snapshot.base().0 + 1);
        match archive.read_records(log, &snapshot, from, DRILL_RECORDS).await {
            Ok(_) => Verdict::Passed,
            Err(error) if error.kind() == io::ErrorKind::InvalidData => Verdict::Failed,
            Err(_) => Verdict::Unavailable,
        }
    }
}
