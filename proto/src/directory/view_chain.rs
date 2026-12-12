//! The pool directory's create-only change records and compare-and-set head.

use bytes::Bytes;
use logkeeper_contract::{AdvanceStream, IdentitySigner, IdentityVerifier, KeeperId, Scope};

use crate::directory::view::codec::{decode_head, encode_head};
use crate::directory::view::{
    SNAPSHOT_INTERVAL, SignedView, ViewChanges, ViewDelta, ViewLink, ViewSnapshot, directory_prefix,
};
use crate::directory::view_lease::LeaseDirectory;
use crate::objects::{Condition, Objects, RegisterError, Tag, TaggedObject};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewUpdate {
    Unchanged,
    Advanced,
    CatchingUp,
}

/// A connected reader of one scope's directory. An unchanged head costs one
/// conditional read. Each turn applies at most one snapshot interval's deltas.
/// A live follower applies changes in order, even when a newer snapshot exists.
pub struct ViewFollower {
    scope: Scope,
    prefix: String,
    tip: ViewLink,
    snapshot: ViewLink,
    view: ViewSnapshot,
    tag: Option<Tag>,
    predecessor: Option<(ViewLink, ViewSnapshot)>,
}

impl ViewFollower {
    pub fn new(scope: Scope) -> Self {
        let prefix = directory_prefix(&scope);
        Self {
            scope,
            prefix,
            tip: ViewLink::default(),
            snapshot: ViewLink::default(),
            view: ViewSnapshot::default(),
            tag: None,
            predecessor: None,
        }
    }

    pub fn position(&self) -> ViewLink {
        self.tip
    }
    pub fn current(&self) -> &ViewSnapshot {
        &self.view
    }

    pub fn predecessor(&self) -> Option<(ViewLink, &ViewSnapshot)> {
        self.predecessor.as_ref().map(|(link, view)| (*link, view))
    }

    pub async fn refresh(
        &mut self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
    ) -> Result<ViewUpdate, RegisterError> {
        self.refresh_observing(objects, verifier, |_| {}).await
    }

    /// Run the local observer before making a verified view prefix current.
    pub async fn refresh_observing(
        &mut self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        before_apply: impl FnOnce(&ViewSnapshot) + Send,
    ) -> Result<ViewUpdate, RegisterError> {
        let (bytes, tag) = match objects
            .get_if_changed(&self.head_key(), self.tag.as_ref())
            .await?
        {
            TaggedObject::Unchanged if self.tag.is_some() => return Ok(ViewUpdate::Unchanged),
            TaggedObject::Missing if self.tip.epoch == 0 => return Ok(ViewUpdate::Unchanged),
            TaggedObject::Changed(bytes, tag) => (bytes, tag),
            _ => return Err(invalid("view head disappeared")),
        };
        let (target, anchor) = decode_head(&bytes)
            .ok_or_else(|| invalid("unsupported or invalid view head format"))?;
        if target.epoch < self.tip.epoch || (target.epoch == self.tip.epoch && target != self.tip) {
            return Err(invalid("view head regressed or changed at a fixed epoch"));
        }
        if target == self.tip {
            if anchor != self.snapshot {
                return Err(invalid("view snapshot pointer changed"));
            }
            self.tag = Some(tag);
            return Ok(ViewUpdate::Unchanged);
        }

        let mut tip = self.tip;
        let mut snapshot = self.snapshot;
        let mut view = self.view.clone();
        if tip.epoch == 0 && anchor.epoch != 0 {
            let base = self.read(objects, verifier, anchor.epoch).await?;
            if base.link() != anchor {
                return Err(invalid("invalid view snapshot digest"));
            }
            view = base
                .delta()
                .snapshot
                .clone()
                .ok_or_else(|| invalid("view snapshot is absent"))?;
            tip = anchor;
            snapshot = anchor;
        }
        let mut predecessor = None;
        let until = target
            .epoch
            .min(tip.epoch.saturating_add(SNAPSHOT_INTERVAL));
        while tip.epoch < until {
            let signed = self.read(objects, verifier, tip.epoch + 1).await?;
            let next = apply(&view, tip, &signed)?;
            self.verify_membership(objects, verifier, signed.delta())
                .await?;
            predecessor = Some((tip, std::mem::replace(&mut view, next)));
            tip = signed.link();
            if signed.delta().snapshot.is_some() {
                snapshot = tip;
            }
        }
        let caught_up = tip.epoch == target.epoch;
        if caught_up && (tip != target || snapshot != anchor) {
            return Err(invalid("view head does not match the immutable chain"));
        }
        before_apply(&view);
        self.install(tip, snapshot, view, caught_up.then_some(tag));
        self.predecessor = predecessor;
        Ok(if caught_up {
            ViewUpdate::Advanced
        } else {
            ViewUpdate::CatchingUp
        })
    }

    /// Propose the successor of an explicit base. Repeat the same base and
    /// change to settle a prior attempt. If another
    /// proposer wrote that immutable object, validate and help publish it.
    /// A retry never overwrites a winning delta or skips a predecessor.
    pub async fn propose(
        &mut self,
        objects: &dyn Objects,
        signer: &dyn IdentitySigner,
        verifier: &dyn IdentityVerifier,
        base: ViewLink,
        signed_ms: u64,
        changes: ViewChanges,
    ) -> Result<bool, RegisterError> {
        self.propose_observing(objects, signer, verifier, base, signed_ms, changes, |_| {})
            .await
    }

    /// Apply the same observer whether this proposer or a helper publishes.
    #[allow(clippy::too_many_arguments)]
    pub async fn propose_observing(
        &mut self,
        objects: &dyn Objects,
        signer: &dyn IdentitySigner,
        verifier: &dyn IdentityVerifier,
        base: ViewLink,
        signed_ms: u64,
        changes: ViewChanges,
        before_apply: impl FnOnce(&ViewSnapshot) + Send,
    ) -> Result<bool, RegisterError> {
        let epoch = base
            .epoch
            .checked_add(1)
            .ok_or_else(|| invalid("view epoch exhausted"))?;
        let proposer = KeeperId(signer.node().0);
        if self.tip.epoch >= epoch {
            let won = self.read(objects, verifier, epoch).await?;
            return Ok(same_proposal(won.delta(), base, proposer, &changes));
        }
        if self.tip != base || (base.epoch != 0 && self.tag.is_none()) {
            return Err(RegisterError::Busy);
        }
        if let TaggedObject::Changed(bytes, _) = objects
            .get_if_changed(&self.head_key(), self.tag.as_ref())
            .await?
        {
            let (head, _) = decode_head(&bytes).ok_or_else(|| invalid("invalid competing head"))?;
            if head.epoch >= epoch {
                self.refresh_observing(objects, verifier, before_apply)
                    .await?;
                let won = self.read(objects, verifier, epoch).await?;
                return Ok(same_proposal(won.delta(), base, proposer, &changes));
            }
            if head != base {
                return Err(invalid("view head regressed or changed at a fixed epoch"));
            }
        }
        if !range_owner(&self.view, &self.scope, proposer, &changes) {
            return Err(invalid("range change proposer does not own a predecessor"));
        }
        let image = self
            .view
            .apply(proposer, &changes, epoch)
            .ok_or_else(|| invalid("invalid view change"))?;
        let candidate = SignedView::sign(
            ViewDelta {
                scope: self.scope.clone(),
                epoch,
                previous: base,
                proposer,
                signed_ms,
                changes: changes.clone(),
                snapshot: epoch.is_multiple_of(SNAPSHOT_INTERVAL).then_some(image),
            },
            signer,
        )
        .map_err(|error| invalid(&error.to_string()))?;
        if !candidate.verify(&self.scope, verifier) {
            return Err(invalid("untrusted view proposer"));
        }
        self.verify_membership(objects, verifier, candidate.delta())
            .await?;
        let winner = match objects
            .put_if(
                &self.delta_key(epoch),
                candidate.bytes().into(),
                Condition::Absent,
            )
            .await
        {
            Ok(_) => candidate,
            Err(RegisterError::Lost | RegisterError::Ambiguous) => {
                self.read(objects, verifier, epoch).await?
            }
            Err(error) => return Err(error),
        };
        let won = same_proposal(winner.delta(), base, proposer, &changes);
        let view = apply(&self.view, self.tip, &winner)?;
        self.verify_membership(objects, verifier, winner.delta())
            .await?;
        let tip = winner.link();
        let snapshot = if winner.delta().snapshot.is_some() {
            tip
        } else {
            self.snapshot
        };
        let bytes = Bytes::from(encode_head(tip, snapshot));
        let condition = self
            .tag
            .clone()
            .map_or(Condition::Absent, Condition::Matches);
        let tag = match objects.put_if(&self.head_key(), bytes, condition).await {
            Ok(tag) => tag,
            Err(error @ (RegisterError::Lost | RegisterError::Ambiguous)) => {
                self.refresh_observing(objects, verifier, before_apply)
                    .await?;
                if self.tip.epoch < epoch {
                    return Err(error);
                }
                let committed = if self.tip.epoch == epoch {
                    self.tip
                } else {
                    self.read(objects, verifier, epoch).await?.link()
                };
                return Ok(won && committed == tip);
            }
            Err(error) => return Err(error),
        };
        before_apply(&view);
        self.predecessor = Some((base, std::mem::take(&mut self.view)));
        self.install(tip, snapshot, view, Some(tag));
        Ok(won)
    }

    async fn verify_membership(
        &self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        delta: &ViewDelta,
    ) -> Result<(), RegisterError> {
        let leases = LeaseDirectory::new(self.scope.clone());
        for &member in &delta.changes.join {
            let Some((lease, fence)) = leases.read(objects, verifier, member).await? else {
                return Err(invalid("joining keeper has no lease"));
            };
            if fence.is_some_and(|at| at <= delta.signed_ms)
                || delta.signed_ms < lease.renewed_ms
                || !lease.assigns_at(delta.signed_ms)
            {
                return Err(invalid("joining keeper was outside its lease"));
            }
        }
        for &member in &delta.changes.remove {
            let fence = leases
                .read(objects, verifier, member)
                .await?
                .and_then(|(_, fence)| fence);
            if fence.is_none_or(|at| at > delta.signed_ms) {
                return Err(invalid("removed keeper has no prior lease fence"));
            }
        }
        Ok(())
    }

    async fn read(
        &self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        epoch: u64,
    ) -> Result<SignedView, RegisterError> {
        let (bytes, _) = objects
            .get(&self.delta_key(epoch))
            .await?
            .ok_or(RegisterError::Busy)?;
        let signed = SignedView::decode(&bytes)
            .ok_or_else(|| invalid("unsupported or invalid view delta format"))?;
        if signed.delta().epoch != epoch || !signed.verify(&self.scope, verifier) {
            return Err(invalid("view delta signature, scope or epoch mismatch"));
        }
        Ok(signed)
    }

    fn install(&mut self, tip: ViewLink, snapshot: ViewLink, view: ViewSnapshot, tag: Option<Tag>) {
        self.tip = tip;
        self.snapshot = snapshot;
        self.view = view;
        self.tag = tag;
    }

    fn head_key(&self) -> String {
        format!("{}/head", self.prefix)
    }
    fn delta_key(&self, epoch: u64) -> String {
        format!("{}/v/{epoch}", self.prefix)
    }
}

fn same_proposal(
    delta: &ViewDelta,
    base: ViewLink,
    proposer: logkeeper_contract::KeeperId,
    changes: &ViewChanges,
) -> bool {
    delta.previous == base && delta.proposer == proposer && &delta.changes == changes
}

fn apply(
    view: &ViewSnapshot,
    tip: ViewLink,
    signed: &SignedView,
) -> Result<ViewSnapshot, RegisterError> {
    let delta = signed.delta();
    if delta.previous != tip {
        return Err(invalid("view delta names a different predecessor"));
    }
    if !range_owner(view, &delta.scope, delta.proposer, &delta.changes) {
        return Err(invalid("range change proposer does not own a predecessor"));
    }
    let next = view
        .apply(delta.proposer, &delta.changes, delta.epoch)
        .ok_or_else(|| invalid("invalid view transition"))?;
    if delta
        .snapshot
        .as_ref()
        .is_some_and(|snapshot| snapshot != &next)
    {
        return Err(invalid("view snapshot does not match its delta"));
    }
    Ok(next)
}

fn range_owner(
    view: &ViewSnapshot,
    scope: &Scope,
    proposer: KeeperId,
    changes: &ViewChanges,
) -> bool {
    if changes.close.is_empty() {
        return true;
    }
    let members: Vec<_> = view.members.iter().map(|member| member.keeper).collect();
    changes.close.iter().any(|range| {
        let stream = AdvanceStream {
            scope: scope.clone(),
            range: range.bounds.clone(),
            birth: range.birth,
        };
        stream.owners(&members).contains(&proposer)
    })
}

fn invalid(message: &str) -> RegisterError {
    RegisterError::Failed(message.to_owned())
}

#[cfg(test)]
mod tests;
