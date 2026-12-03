//! Transport binding for the custody pass.

use std::{sync::Arc, time::Duration};

use bytes::Bytes;
use journal_history::{
    KeeperId, StreamId,
    attest::{Anchor, Authority, Leaf},
    kernel::{Ballot, Ensemble, Guard, IdentityId, Tenure},
};

use crate::stream::{
    kwire::{LIST_MAX, Reply, Request, Transport},
    proposer::{
        driver::{
            RPC_TIMEOUT,
            next::{
                KernelCalls, RepairProbe, RoundStop, discard_committed, discard_copy, drive_round,
                probe_copy,
            },
        },
        holder::{Holder, HolderEvent, Success},
        outcome::Failure,
        seal::{Seal, SealOutcome},
    },
    writer::session::AuthoritySource,
};

use super::{
    authority::Basis,
    custodian::Move,
    decide::SealResult,
    discovery::{CopyProbe, ListPage},
    pass::Repairer,
};

pub(super) struct Driver {
    transport: Arc<dyn Transport>,
    anchor: Arc<Anchor>,
    proofs: Arc<dyn AuthoritySource>,
}

pub(super) struct Election {
    stream: StreamId,
    seal: Seal<Bytes>,
    calls: Option<KernelCalls>,
}

pub(super) struct OpenCustody {
    stream: StreamId,
    holder: Holder<Bytes>,
    calls: KernelCalls,
}

impl Repairer {
    pub(crate) fn for_transport(
        transport: Arc<dyn Transport>,
        anchor: Arc<Anchor>,
        proofs: Arc<dyn AuthoritySource>,
        keepers: Vec<KeeperId>,
        lane_timeout: Duration,
        retries: u8,
    ) -> Self {
        Self::new(
            Driver {
                transport,
                anchor,
                proofs,
            },
            keepers,
            lane_timeout,
            retries,
        )
    }
}

impl OpenCustody {
    pub(super) fn ensemble(&self) -> &Ensemble {
        self.holder.ensemble()
    }
}

impl Driver {
    pub(super) fn identity(&self) -> IdentityId {
        self.transport.identity_id()
    }

    pub(super) fn election(&self, known: &Basis, ballot: Ballot) -> Election {
        let stream = known.chain().stream();
        // The keeper applies the genesis quiet interval to Custody promises.
        Election {
            stream,
            calls: Some(KernelCalls::new(self.transport.clone(), stream)),
            seal: Seal::new(known.known(), ballot, Guard::None, |bytes: &Bytes| {
                Leaf::new(bytes).payload_sha256
            }),
        }
    }

    pub(super) async fn seal(
        &self,
        election: &mut Election,
        ballot: Ballot,
    ) -> Result<OpenCustody, SealResult> {
        let mut calls = election.calls.take().ok_or(SealResult::Unavailable)?;
        let result = drive_round(&mut calls, |event| election.seal.advance(event)).await;
        match result {
            RoundStop::Resolved(SealOutcome::Sealed { holder, .. }) => Ok(OpenCustody {
                stream: election.stream,
                holder,
                calls,
            }),
            RoundStop::Resolved(SealOutcome::Refused(Failure::Fenced(ballot))) => {
                Err(SealResult::Fenced {
                    custody: ballot.tenure == Tenure::Custody,
                })
            }
            RoundStop::Resolved(SealOutcome::Refused(Failure::Active { .. })) => {
                Err(SealResult::Active)
            }
            RoundStop::Resolved(SealOutcome::Refused(Failure::Unauthorized)) => {
                Err(SealResult::Unauthorized)
            }
            RoundStop::Locate => match self
                .authority(election.stream)
                .await
                .and_then(|basis| basis.fencing_tenure(ballot))
            {
                Some(tenure) => Err(SealResult::Fenced {
                    custody: tenure == Tenure::Custody,
                }),
                None => Err(SealResult::Unavailable),
            },
            _ => {
                election.calls = Some(calls);
                Err(SealResult::Unavailable)
            }
        }
    }

    pub(super) async fn start_move(&self, open: &mut OpenCustody, target: Move) -> bool {
        let Ok(slot) = u8::try_from(target.slot) else {
            return false;
        };
        let mut start = Some(HolderEvent::StartMove {
            ticket: 1,
            slot,
            replacement: (target.member, target.zone),
            roster_at: target.roster_at,
        });
        // A successful Seal can leave Accepts in flight. Feed their replies
        // to the transferred Holder before starting a move, including a key
        // rotation whose incoming member already has a lane.
        let result = drive_round(&mut open.calls, |event| {
            let mut effects = open.holder.advance(HolderEvent::Round(event));
            if let Some(request) = start.take_if(|_| !open.holder.has_pending_send()) {
                effects.extend(open.holder.advance(request));
            }
            effects
        })
        .await;
        match result {
            RoundStop::Resolved(report) if matches!(report.result, Ok(Success::Moved(_))) => {
                // Let outstanding lanes publish the move's committed cut.
                drive_round(&mut open.calls, |event| {
                    open.holder.advance(HolderEvent::Round(event))
                })
                .await;
                true
            }
            _ => false,
        }
    }

    pub(super) async fn discard(&self, open: &mut OpenCustody, keeper: KeeperId) -> bool {
        discard_committed(self.transport.clone(), open.stream, keeper, &open.holder).await
    }

    pub(super) async fn discard_orphan(
        &self,
        known: &Basis,
        keeper: KeeperId,
        ballot: Ballot,
    ) -> bool {
        discard_copy(
            self.transport.clone(),
            known.chain().stream(),
            keeper,
            ballot,
        )
        .await
    }

    pub(super) async fn enrolled_keepers(&self) -> Vec<KeeperId> {
        let Ok(journal) = self.proofs.roster().await else {
            return Vec::new();
        };
        let proof = Authority {
            genesis: self.anchor.genesis().clone(),
            links: journal.links.clone(),
            journal,
        };
        let Ok(basis) = Basis::verify(&self.anchor, self.anchor.stream(), proof) else {
            return Vec::new();
        };
        let chain = basis.chain();
        chain
            .roster_at(chain.roster_end())
            .into_iter()
            .flatten()
            .map(|entry| entry.member.keeper)
            .collect()
    }

    pub(super) async fn list(
        &self,
        keeper: KeeperId,
        cursor: Option<StreamId>,
    ) -> Option<ListPage> {
        let request = Request::List {
            cursor,
            member: KeeperId(0),
            max: LIST_MAX,
        };
        let reply = tokio::time::timeout(RPC_TIMEOUT, self.transport.call(keeper, request)).await;
        let Ok(Ok(Reply::Listed(listed))) = reply else {
            return None;
        };
        let cap = LIST_MAX as usize;
        if listed.len() > cap {
            return None;
        }
        let next = if listed.len() == cap {
            listed.last().map(|copy| copy.stream)
        } else {
            None
        };
        Some(ListPage {
            streams: listed.into_iter().map(|copy| copy.stream).collect(),
            next,
        })
    }

    pub(super) async fn authority(&self, stream: StreamId) -> Option<Basis> {
        let proof = self.proofs.locate(stream).await.ok()?;
        Basis::verify(&self.anchor, stream, proof).ok()
    }

    pub(super) async fn probe(&self, keeper: KeeperId, stream: StreamId) -> CopyProbe {
        match probe_copy(self.transport.clone(), stream, keeper).await {
            RepairProbe::Live { promised, idle_ms } => CopyProbe::Live { promised, idle_ms },
            RepairProbe::Departed => CopyProbe::Departed,
            RepairProbe::Gone => CopyProbe::Gone,
            RepairProbe::Unavailable => CopyProbe::Silent,
        }
    }
}
