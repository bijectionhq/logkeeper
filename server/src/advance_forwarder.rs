use logkeeper_proto::{OwnerReply, OwnerRequest};
use std::sync::Arc;

use logkeeper_contract::{
    AdvanceStream, KeeperId, MAX_ADVANCES, OwnerCursor, OwnerReadError, RangeTraffic, SourceMarker,
};
use logkeeper_keeper::{SegmentStore, SourceCut, SourcePage};
use logkeeper_net::{ConnectionFailure, Transport, TransportError, call};
use logkeeper_proto::{OwnerMutation, SegRefusal, SegReply, SegRequest};

/// Progress after a bounded source-forwarding turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AdvanceDelivery {
    Numbering,
    Backfilling,
    WatermarkDelivered,
}

/// One source's forwarding path for a shard at a fixed membership snapshot.
/// The transport uses the source keeper certificate. Each owner has an
/// independent turn, so one unavailable replica cannot hold the others.
pub(crate) struct AdvanceForwarder {
    pub(crate) metrics: Arc<crate::metrics::ForwardingMetrics>,
    store: Arc<SegmentStore>,
    transport: Arc<dyn Transport>,
    stream: AdvanceStream,
    view: u64,
    owners: Vec<KeeperId>,
}

impl AdvanceForwarder {
    pub fn new(
        store: Arc<SegmentStore>,
        metrics: Arc<crate::metrics::ForwardingMetrics>,
        transport: Arc<dyn Transport>,
        stream: AdvanceStream,
        view: u64,
        membership: &[KeeperId],
    ) -> Self {
        let owners = stream.owners(membership);
        Self {
            store,
            metrics,
            transport,
            stream,
            view,
            owners,
        }
    }

    pub fn owners(&self) -> &[KeeperId] {
        &self.owners
    }

    pub(crate) fn stream(&self) -> &AdvanceStream {
        &self.stream
    }

    /// Drive one owner toward a fixed cut. Retrying starts from the owner's
    /// durable source high water, including after a lost acknowledgement.
    /// The caller can drive the three owners concurrently, one turn per owner.
    pub async fn forward(
        &self,
        owner: KeeperId,
        cut: &SourceCut,
    ) -> Result<AdvanceDelivery, OwnerReadError> {
        if !self.owners.contains(&owner) {
            return Err(OwnerReadError::Invalid);
        }
        let store = Arc::clone(&self.store);
        let stream = self.stream.clone();
        let cut = cut.clone();
        let window =
            tokio::task::spawn_blocking(move || store.prepare_source_backfill(&stream, &cut))
                .await
                .map_err(|_| OwnerReadError::Unavailable)?
                .map_err(store_refusal)?;
        let Some(window) = window else {
            return Ok(AdvanceDelivery::Numbering);
        };
        let mut position = window.floor;
        let through = window.watermark.through.sequence;
        let floor = position.sequence;
        let source = position.source;
        position.sequence = self
            .send(
                owner,
                OwnerMutation::Backfill {
                    source,
                    floor,
                    through,
                },
            )
            .await?;
        if position.sequence < floor {
            return Err(OwnerReadError::Invalid);
        }
        if position.sequence > through {
            if let Some(marker) = window
                .marker
                .filter(|marker| marker.sequence == position.sequence)
            {
                self.send_boundary(owner, marker).await?;
                return Ok(AdvanceDelivery::WatermarkDelivered);
            }
            // A newer cut reached this owner during the turn.
            return Err(OwnerReadError::Busy);
        }
        if position.sequence < through {
            let limit = (through - position.sequence).min(u64::from(MAX_ADVANCES)) as usize;
            let store = Arc::clone(&self.store);
            let page = tokio::task::spawn_blocking(move || {
                store.source_advances(&position.stream, Some(&position), limit)
            })
            .await
            .map_err(|_| OwnerReadError::Unavailable)?
            .map_err(store_refusal)?;
            let SourcePage::Entries { entries, next } = page else {
                return Err(OwnerReadError::Busy);
            };
            for entry in entries {
                if self.send(owner, OwnerMutation::Forward(entry)).await? == 0 {
                    return Err(OwnerReadError::Invalid);
                }
            }
            if next.sequence < through {
                return Ok(AdvanceDelivery::Backfilling);
            }
        }
        let at_us = window.watermark.at_us;
        if self
            .send(
                owner,
                OwnerMutation::Watermark {
                    source,
                    through,
                    at_us,
                },
            )
            .await?
            != through
        {
            return Err(OwnerReadError::Invalid);
        }
        if let Some(marker) = window.marker {
            self.send_boundary(owner, marker).await?;
        }
        Ok(AdvanceDelivery::WatermarkDelivered)
    }

    pub(crate) async fn send_boundary(
        &self,
        owner: KeeperId,
        marker: SourceMarker,
    ) -> Result<(), OwnerReadError> {
        let sequence = marker.sequence;
        if self.send(owner, OwnerMutation::Boundary(marker)).await? == sequence {
            Ok(())
        } else {
            Err(OwnerReadError::Invalid)
        }
    }

    pub(crate) async fn start_cursor(
        &self,
        owner: KeeperId,
    ) -> Result<OwnerCursor, OwnerReadError> {
        let request = SegRequest::Owner(OwnerRequest::Apply {
            stream: self.stream.clone(),
            epoch: self.view,
            mutation: OwnerMutation::Origin,
        });
        match call(self.transport.as_ref(), owner, &request).await {
            Ok(SegReply::Owner(OwnerReply::Tail(cursor)))
                if cursor.stream == self.stream && cursor.owner == owner && cursor.seq == 0 =>
            {
                Ok(cursor)
            }
            Ok(SegReply::Refused(SegRefusal::Busy)) => Err(OwnerReadError::Busy),
            Ok(SegReply::Refused(SegRefusal::PeerExpired | SegRefusal::Stopping)) => {
                Err(OwnerReadError::Unavailable)
            }
            Ok(_) => Err(OwnerReadError::Invalid),
            Err(_) => Err(OwnerReadError::Unavailable),
        }
    }

    pub(crate) async fn traffic(&self, owner: KeeperId) -> Result<RangeTraffic, OwnerReadError> {
        let request = SegRequest::Owner(OwnerRequest::Apply {
            stream: self.stream.clone(),
            epoch: self.view,
            mutation: OwnerMutation::Load,
        });
        match call(self.transport.as_ref(), owner, &request).await {
            Ok(SegReply::Owner(OwnerReply::Load(load))) => Ok(load),
            Ok(SegReply::Refused(SegRefusal::Busy)) => Err(OwnerReadError::Busy),
            Ok(SegReply::Refused(SegRefusal::PeerExpired | SegRefusal::Stopping)) => {
                Err(OwnerReadError::Unavailable)
            }
            Ok(_) => Err(OwnerReadError::Invalid),
            Err(_) => Err(OwnerReadError::Unavailable),
        }
    }

    pub(crate) async fn finish(
        &self,
        owner: KeeperId,
        transition: u64,
        cursors: Vec<OwnerCursor>,
    ) -> Result<(), OwnerReadError> {
        self.send(
            owner,
            OwnerMutation::Starts {
                transition,
                cursors,
            },
        )
        .await
        .map(drop)
    }

    pub(crate) async fn request_catchup(
        &self,
        member: KeeperId,
        generation: u128,
    ) -> Result<(), OwnerReadError> {
        if self
            .send(member, OwnerMutation::Catchup { generation })
            .await?
            == 0
        {
            Ok(())
        } else {
            Err(OwnerReadError::Invalid)
        }
    }

    /// Replicate one local checkpoint to one other owner. Keep its returned
    /// position for that replica alone. Retry from the first checkpoint if
    /// the replica lost its base.
    pub async fn replicate_checkpoint(
        &self,
        owner: KeeperId,
        after: Option<&OwnerCursor>,
    ) -> Result<Option<OwnerCursor>, OwnerReadError> {
        let issuer = KeeperId(self.transport.node_id().0);
        if owner == issuer || !self.owners.contains(&issuer) || !self.owners.contains(&owner) {
            return Err(OwnerReadError::Invalid);
        }
        let store = Arc::clone(&self.store);
        let stream = self.stream.clone();
        let after = after.cloned();
        let checkpoint = tokio::task::spawn_blocking(move || {
            store.next_owner_checkpoint(stream, after.as_ref())
        })
        .await
        .map_err(|_| OwnerReadError::Unavailable)?
        .map_err(store_refusal)?;
        let Some((checkpoint, retired_before)) = checkpoint else {
            return Ok(None);
        };
        let position = checkpoint.position.clone();
        if self
            .send(
                owner,
                OwnerMutation::Replicate {
                    checkpoint,
                    retired_before,
                },
            )
            .await?
            != position.seq
        {
            return Err(OwnerReadError::Invalid);
        }
        Ok(Some(position))
    }

    pub(crate) async fn hand_off_checkpoint(
        &self,
        owner: KeeperId,
        predecessor: u64,
        after: Option<&OwnerCursor>,
    ) -> Result<Option<OwnerCursor>, OwnerReadError> {
        let store = self.store.clone();
        let stream = self.stream.clone();
        let after = after.cloned();
        let checkpoint = tokio::task::spawn_blocking(move || {
            store.next_carried_checkpoint(stream, after.as_ref())
        })
        .await
        .map_err(|_| OwnerReadError::Unavailable)?
        .map_err(store_refusal)?;
        let Some((checkpoint, retired_before)) = checkpoint else {
            return Ok(None);
        };
        let position = checkpoint.position.clone();
        if self
            .send(
                owner,
                OwnerMutation::Relay {
                    predecessor,
                    checkpoint,
                    retired_before,
                },
            )
            .await?
            != position.seq
        {
            return Err(OwnerReadError::Invalid);
        }
        Ok(Some(position))
    }

    async fn send(&self, owner: KeeperId, mutation: OwnerMutation) -> Result<u64, OwnerReadError> {
        let request = SegRequest::Owner(OwnerRequest::Apply {
            stream: self.stream.clone(),
            epoch: self.view,
            mutation,
        });
        match call(self.transport.as_ref(), owner, &request).await {
            Ok(SegReply::Owner(OwnerReply::Applied { seq })) => Ok(seq),
            Ok(SegReply::Refused(SegRefusal::Busy)) => Err(OwnerReadError::Busy),
            Ok(SegReply::Refused(SegRefusal::PeerExpired | SegRefusal::Stopping)) => {
                Err(OwnerReadError::Unavailable)
            }
            Ok(_) | Err(TransportError::Protocol(_)) => Err(OwnerReadError::Invalid),
            Err(TransportError::Unreachable { attempted })
                if attempted
                    .iter()
                    .any(|(_, failure)| matches!(failure, ConnectionFailure::Protocol(_))) =>
            {
                Err(OwnerReadError::Invalid)
            }
            Err(_) => Err(OwnerReadError::Unavailable),
        }
    }
}

fn store_refusal(error: logkeeper_keeper::AdvanceStoreError) -> OwnerReadError {
    use logkeeper_keeper::AdvanceStoreError;
    match error {
        AdvanceStoreError::Busy(_) => OwnerReadError::Busy,
        AdvanceStoreError::Invalid(_) => OwnerReadError::Invalid,
        AdvanceStoreError::Io(error) => {
            eprintln!("logkeeper keeper: forwarding store I/O failed: {error}");
            OwnerReadError::Unavailable
        }
    }
}
