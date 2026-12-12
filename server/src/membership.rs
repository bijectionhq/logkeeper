//! Follow pool views on demand. All source numbering borrows the keeper's
//! signed placement window; the directory records admissions and departures.

use std::{io, sync::Arc, time::Duration};

use logkeeper_contract::{
    IdentitySigner, IdentityVerifier, KeeperId, PoolId, Scope, SourceIncarnation,
};
use logkeeper_keeper::{SegmentStore, SourceCut};
use logkeeper_net::{Family, ReloadingIdentity, Transport, connect};
use logkeeper_proto::{
    KeeperPresence, LeaseDirectory, Objects, RangeId, RegisterError, ViewChanges, ViewFollower,
    ViewSnapshot, ViewUpdate,
};
use tokio::{
    sync::{oneshot, watch},
    task::JoinSet,
    time::Instant,
};

use crate::{
    forwarding::{DirectoryDiscovery, HANDOFF_GRACE, PoolDemand, RoutingPublisher, RoutingUpdate},
    metrics::{ForwardingLane, ForwardingMetrics},
};

pub(crate) struct Membership {
    objects: Arc<dyn Objects>,
    identity: Arc<ReloadingIdentity>,
    demand: Arc<PoolDemand>,
    routing: RoutingPublisher,
    /// The address family this keeper dials its peers' addresses in first.
    prefer: Family,
}

struct PoolView {
    scope: Scope,
    chain: ViewFollower,
    leases: LeaseDirectory,
    installed: Option<SourceIncarnation>,
    published: u64,
    numbered_through: u64,
    drain: Option<Drain>,
    departing: Option<SourceIncarnation>,
    identity_revision: u64,
    discovery: Arc<DirectoryDiscovery>,
    transport: Arc<dyn Transport>,
    keep_until: Instant,
    recovering: bool,
}

struct Drain {
    epoch: u64,
    cut: SourceCut,
    delivered: oneshot::Receiver<()>,
}

impl Membership {
    pub(crate) fn open(
        objects: Arc<dyn Objects>,
        identity: Arc<ReloadingIdentity>,
        demand: Arc<PoolDemand>,
        routing: RoutingPublisher,
        store: &SegmentStore,
        prefer: Family,
    ) -> io::Result<Self> {
        let this = Self {
            objects,
            identity,
            demand,
            routing,
            prefer,
        };
        // One startup pass to recover assigned routes and retained source
        // work before any traffic. Dormant configured scopes open no follower.
        for pool in this.demand.configured() {
            let scope = this.scope(pool.clone());
            if store.has_source_work(&scope) {
                this.demand.request(&scope);
            } else if store.recorded_source_lease(&scope)?.is_some() {
                this.demand.recover(scope.pool.clone());
            }
        }
        Ok(this)
    }

    fn scope(&self, pool: PoolId) -> Scope {
        Scope {
            cell: self.demand.cell().clone(),
            pool,
        }
    }

    pub(crate) async fn run(
        self,
        store: Arc<SegmentStore>,
        presence: watch::Receiver<Option<Arc<KeeperPresence>>>,
        period: Duration,
    ) -> io::Result<()> {
        let membership = Arc::new(self);
        let mut followers = JoinSet::new();
        loop {
            for (pool, recovering) in membership.demand.take() {
                let scope = membership.scope(pool);
                let membership = membership.clone();
                let store = store.clone();
                let presence = presence.clone();
                followers.spawn(async move {
                    let view = PoolView::new(
                        scope,
                        &membership.objects,
                        &membership.identity,
                        recovering,
                        membership.prefer,
                    );
                    view.follow(&membership, &store, presence, period).await;
                });
            }
            tokio::select! {
                () = membership.demand.changed() => {}
                Some(done) = followers.join_next() => done.map_err(io::Error::other)?,
            }
        }
    }
}

impl PoolView {
    fn new(
        scope: Scope,
        objects: &Arc<dyn Objects>,
        identity: &Arc<ReloadingIdentity>,
        recovering: bool,
        prefer: Family,
    ) -> Self {
        let verifier: Arc<dyn logkeeper_contract::IdentityVerifier> = identity.clone();
        let discovery = Arc::new(DirectoryDiscovery::new(
            scope.clone(),
            objects.clone(),
            verifier,
            prefer,
        ));
        let (certificate, identity_revision) = identity.current_with_revision();
        let transport = connect(certificate, discovery.clone());
        Self {
            scope: scope.clone(),
            chain: ViewFollower::new(scope.clone()),
            leases: LeaseDirectory::new(scope),
            installed: None,
            published: 0,
            numbered_through: 0,
            drain: None,
            departing: None,
            identity_revision,
            discovery,
            transport,
            keep_until: Instant::now() + HANDOFF_GRACE,
            recovering,
        }
    }

    async fn follow(
        mut self,
        membership: &Membership,
        store: &SegmentStore,
        mut presence: watch::Receiver<Option<Arc<KeeperPresence>>>,
        period: Duration,
    ) {
        loop {
            let advertised = presence.borrow_and_update().clone();
            self.turn(membership, store, advertised.as_deref()).await;
            let idle_at = self.idle_at(&membership.demand);
            if !self.recovering
                && self.local_member().is_none()
                && self.drain.is_none()
                && idle_at <= Instant::now()
                && (!store.has_source_work(&self.scope) || store.draining())
                && membership
                    .routing
                    .retire(&membership.demand, &self.scope)
                    .await
            {
                return;
            }

            let now = Instant::now();
            let next_turn = now + period;
            let wake = if idle_at > now && !store.has_source_work(&self.scope) {
                idle_at.min(next_turn)
            } else {
                next_turn
            };
            // A first admission can proceed as soon as the keeper has a
            // confirmed advertisement. Established pools keep their own deadlines.
            let awaiting_presence = advertised.as_ref().is_none_or(|p| !p.assigns_at(wall_ms()));
            tokio::select! {
                () = tokio::time::sleep_until(wake) => {}
                Ok(()) = presence.changed(), if awaiting_presence => {}
            }
        }
    }

    fn idle_at(&self, demand: &PoolDemand) -> Instant {
        demand
            .until(&self.scope.pool)
            .map_or(self.keep_until, |at| at.max(self.keep_until))
    }

    fn local_member(&self) -> Option<SourceIncarnation> {
        let keeper = KeeperId(self.transport.node_id().0);
        let members = &self.chain.current().members;
        members
            .binary_search_by_key(&keeper, |member| member.keeper)
            .ok()
            .map(|at| members[at])
    }

    async fn turn(
        &mut self,
        membership: &Membership,
        store: &SegmentStore,
        presence: Option<&KeeperPresence>,
    ) {
        let Membership {
            objects,
            identity,
            demand,
            routing,
            ..
        } = membership;
        let objects = objects.as_ref();
        let was_installed = self.installed.is_some();
        let requested = demand.recent(&self.scope.pool);
        let caught_up = match self
            .refresh(objects, identity, store, presence, requested)
            .await
        {
            Ok(caught_up) => caught_up,
            Err(error) => {
                routing.metrics.lease_failed(&error);
                eprintln!(
                    "logkeeper keeper: directory refresh for {}: {error:?}",
                    self.scope.pool
                );
                false
            }
        };
        if was_installed && self.installed.is_none() {
            self.keep_until = Instant::now() + HANDOFF_GRACE;
        }
        if self.departing.is_some() && self.departing != self.local_member() {
            self.departing = None;
        }
        if self.departing.is_none() {
            if self.drain.is_none()
                && let Some(proposal) = routing.take_proposal(&self.scope)
                && self.installed.is_some()
                && self.chain.position().epoch == proposal.view
                && let Err(error) = self
                    .propose(objects, identity, store, wall_ms(), proposal.changes)
                    .await
            {
                routing.metrics.lane_failed(ForwardingLane::Range);
                eprintln!(
                    "logkeeper keeper: range proposal for {}: {error:?}",
                    self.scope.pool
                );
            }
            self.publish(routing, identity, store).await;
        }
        let idle = self.idle_at(demand) <= Instant::now() && !store.has_source_work(&self.scope);
        if caught_up
            && let Err(error) = self
                .finish_drain(objects, identity, store, routing, idle)
                .await
        {
            routing.metrics.lane_failed(ForwardingLane::Source);
            eprintln!("logkeeper keeper: drain for {}: {error:?}", self.scope.pool);
        }
    }

    async fn publish(
        &mut self,
        routing: &RoutingPublisher,
        identity: &ReloadingIdentity,
        store: &SegmentStore,
    ) {
        // A renewal keeps the key (`ReloadingIdentity`), so the transport
        // renews in place: calls in flight drain, new connections present it.
        let (cert, revision) = identity.current_with_revision();
        if self.identity_revision != revision {
            if let Err(error) = self.transport.renew(cert) {
                eprintln!("logkeeper keeper: forwarding identity renewal failed: {error}");
                return;
            }
            self.identity_revision = revision;
        }
        let epoch = self.chain.position().epoch;
        if epoch > self.published {
            let view = self.chain.current().clone();
            if self.installed.is_none()
                && view
                    .members
                    .binary_search_by_key(&KeeperId(identity.node().0), |source| source.keeper)
                    .is_ok()
            {
                return;
            }
            if let Some(source) = self.installed {
                let first = ((source.incarnation >> 64) as u64)
                    .max(self.numbered_through.saturating_add(1));
                let at = view
                    .transitions
                    .partition_point(|change| change.view < first);
                for change in &view.transitions[at..] {
                    if let Err(error) =
                        store.apply_source_transition(&change.scoped(&self.scope), source)
                    {
                        eprintln!(
                            "logkeeper keeper: source boundary for {} at {}: {error}",
                            self.scope.pool, change.view
                        );
                        return;
                    }
                    self.numbered_through = change.view;
                }
            }
            let predecessor = self.chain.predecessor().filter(|(link, _)| link.epoch != 0);
            self.discovery.set_members(&view.members);
            let published = routing
                .publish(RoutingUpdate {
                    scope: self.scope.clone(),
                    epoch,
                    transport_revision: revision,
                    view,
                    predecessor: predecessor.map(|(link, before)| (link.epoch, before.clone())),
                    transport: self.transport.clone(),
                })
                .await;
            if published {
                self.published = epoch;
            } else {
                eprintln!(
                    "logkeeper keeper: could not dispatch view {epoch} for {}",
                    self.scope.pool
                );
            }
        }
    }

    async fn finish_drain(
        &mut self,
        objects: &dyn Objects,
        identity: &ReloadingIdentity,
        store: &SegmentStore,
        routing: &RoutingPublisher,
        idle: bool,
    ) -> Result<(), RegisterError> {
        if let Some(member) = self.departing {
            return self
                .complete_departure(objects, identity, store, routing, member)
                .await;
        }

        let epoch = self.chain.position().epoch;
        if self.published != epoch || self.installed.is_none() || !(idle || store.draining()) {
            self.drain = None;
            return Ok(());
        }
        if self
            .drain
            .as_ref()
            .is_some_and(|drain| drain.epoch != epoch)
        {
            self.drain = None;
        }
        if let Some(drain) = &mut self.drain {
            use oneshot::error::TryRecvError;
            match drain.delivered.try_recv() {
                Ok(()) => {
                    let drain = self.drain.take().expect("delivered drain");
                    if store
                        .fence_drained_source_cut(&drain.cut)
                        .map_err(store_error)?
                    {
                        let member = self.installed.expect("drain has an installed source");
                        // Subsequent turns finish the directory CAS before
                        // renewing or publishing this source.
                        self.departing = Some(member);
                        return self
                            .complete_departure(objects, identity, store, routing, member)
                            .await;
                    }
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Closed) => self.drain = None,
            }
        }
        let cut = if idle {
            Some(store.sample_source_cut(&self.scope).map_err(store_error)?)
        } else {
            store.drain_source_cut(&self.scope).map_err(store_error)?
        };
        if let Some(cut) = cut {
            let delivered = routing.drain(self.scope.clone(), epoch, cut.clone()).await;
            self.drain = Some(Drain {
                epoch,
                cut,
                delivered,
            });
        }
        Ok(())
    }

    async fn complete_departure(
        &mut self,
        objects: &dyn Objects,
        identity: &ReloadingIdentity,
        store: &SegmentStore,
        routing: &RoutingPublisher,
        member: SourceIncarnation,
    ) -> Result<(), RegisterError> {
        let now_ms = wall_ms();
        self.leases
            .complete_drain(objects, identity, identity, member, now_ms)
            .await?;
        let changes = ViewChanges {
            remove: vec![member],
            ..ViewChanges::default()
        };
        self.propose(objects, identity, store, now_ms, changes)
            .await?;
        if self.local_member() != Some(member) {
            self.departing = None;
            self.keep_until = Instant::now() + HANDOFF_GRACE;
            self.publish(routing, identity, store).await;
        }
        Ok(())
    }

    async fn refresh(
        &mut self,
        objects: &dyn Objects,
        identity: &ReloadingIdentity,
        store: &SegmentStore,
        presence: Option<&KeeperPresence>,
        requested: bool,
    ) -> Result<bool, RegisterError> {
        let update = refresh_source_view(
            &mut self.chain,
            objects,
            identity,
            store,
            &self.scope,
            &mut self.installed,
        )
        .await?;
        if update == ViewUpdate::CatchingUp {
            return Ok(false);
        }
        self.recovering = false;
        let now_ms = wall_ms();

        if let Some(member) = self.local_member() {
            if self.departing == Some(member) {
                return Ok(true);
            }
            if let Some(presence) = presence.filter(|presence| presence.assigns_at(now_ms)) {
                match self
                    .leases
                    .current_lease(objects, identity, member, presence)
                    .await
                {
                    Ok(lease) => {
                        store
                            .install_source_lease(self.scope.clone(), lease)
                            .map_err(store_error)?;
                        self.installed = Some(member);
                    }
                    // A fence or session change cannot extend this assignment.
                    Err(RegisterError::Lost) => {}
                    Err(error) => return Err(error),
                }
            }
            self.remove_expired(objects, identity, store, member, now_ms)
                .await?;
            return Ok(true);
        }
        let Some(presence) = presence.filter(|presence| presence.assigns_at(now_ms)) else {
            return Ok(true);
        };
        if (store.draining() && store.live() == 0)
            || !(requested || store.has_source_work(&self.scope))
        {
            return Ok(true);
        }
        let epoch = self
            .chain
            .position()
            .epoch
            .checked_add(1)
            .ok_or_else(|| register_error(invalid("view epoch exhausted")))?;
        let member = SourceIncarnation {
            keeper: KeeperId(identity.node().0),
            incarnation: (u128::from(epoch) << 64)
                | (uuid::Uuid::new_v4().as_u128() & u128::from(u64::MAX)),
        };
        self.leases
            .admit(objects, identity, identity, member, presence, now_ms)
            .await?;
        let mut changes = ViewChanges {
            join: vec![member],
            ..ViewChanges::default()
        };
        if epoch == 1 {
            changes.open.push(RangeId {
                bounds: Default::default(),
                birth: epoch,
            });
        }
        if self
            .propose(objects, identity, store, now_ms, changes)
            .await?
        {
            // A helper can publish later deltas before our head CAS settles.
            // Verify the live tip before granting the new local incarnation.
            let update = refresh_source_view(
                &mut self.chain,
                objects,
                identity,
                store,
                &self.scope,
                &mut self.installed,
            )
            .await?;
            if update == ViewUpdate::CatchingUp {
                return Ok(false);
            }
            if self.chain.current().members.binary_search(&member).is_ok() {
                let lease = self
                    .leases
                    .current_lease(objects, identity, member, presence)
                    .await?;
                store
                    .install_source_lease(self.scope.clone(), lease)
                    .map_err(store_error)?;
                self.installed = Some(member);
            }
        }
        Ok(true)
    }

    async fn propose(
        &mut self,
        objects: &dyn Objects,
        identity: &ReloadingIdentity,
        store: &SegmentStore,
        signed_ms: u64,
        changes: ViewChanges,
    ) -> Result<bool, RegisterError> {
        let base = self.chain.position();
        self.chain
            .propose_observing(
                objects,
                identity,
                identity,
                base,
                signed_ms,
                changes,
                fence_departed(store, &self.scope, &mut self.installed, None),
            )
            .await
    }

    async fn remove_expired(
        &mut self,
        objects: &dyn Objects,
        identity: &ReloadingIdentity,
        store: &SegmentStore,
        own: SourceIncarnation,
        now_ms: u64,
    ) -> Result<(), RegisterError> {
        let members = &self.chain.current().members;
        let index = members.binary_search(&own).expect("current member");
        let successor = members[(index + 1) % members.len()];
        // Pay for one neighbor probe in steady state. Only a confirmed fence
        // triggers the pass that coalesces other expired members into the CAS.
        if !self
            .leases
            .fence_expired(objects, identity, own, now_ms)
            .await?
            && (successor == own
                || !self
                    .leases
                    .fence_expired(objects, identity, successor, now_ms)
                    .await?)
        {
            return Ok(());
        }
        let mut remove = Vec::new();
        for &member in members {
            if self
                .leases
                .fence_expired(objects, identity, member, now_ms)
                .await?
            {
                remove.push(member);
            }
        }
        let changes = ViewChanges {
            remove,
            ..ViewChanges::default()
        };
        self.propose(objects, identity, store, now_ms, changes)
            .await?;
        Ok(())
    }
}

async fn refresh_source_view(
    chain: &mut ViewFollower,
    objects: &dyn Objects,
    verifier: &dyn IdentityVerifier,
    store: &SegmentStore,
    scope: &Scope,
    installed: &mut Option<SourceIncarnation>,
) -> Result<ViewUpdate, RegisterError> {
    let recovered = if installed.is_none() {
        store.recorded_source_lease(scope).map_err(register_error)?
    } else {
        None
    };
    let update = chain
        .refresh_observing(
            objects,
            verifier,
            fence_departed(store, scope, installed, recovered),
        )
        .await?;
    if let Some(source) = recovered
        && update != ViewUpdate::CatchingUp
        && chain.current().members.binary_search(&source).is_ok()
    {
        store.observe_recovered_source_lease(scope, source);
    }
    Ok(update)
}

fn fence_departed<'a>(
    store: &'a SegmentStore,
    scope: &'a Scope,
    installed: &'a mut Option<SourceIncarnation>,
    recovered: Option<SourceIncarnation>,
) -> impl FnOnce(&ViewSnapshot) + Send + 'a {
    move |view| {
        // A verified join binds a fresh incarnation to its birth epoch.
        // An incarnation removed within this prefix cannot reappear at its tip.
        if let Some(source) = (*installed).or(recovered) {
            if view.members.binary_search(&source).is_err() {
                store.fence_source_lease(scope, source);
                *installed = None;
            }
        }
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn wall_ms() -> u64 {
    u64::try_from(logkeeper_keeper::wall_us() / 1000).unwrap_or(0)
}

fn register_error(error: io::Error) -> RegisterError {
    RegisterError::Failed(error.to_string())
}

fn store_error(error: logkeeper_keeper::AdvanceStoreError) -> RegisterError {
    use logkeeper_keeper::AdvanceStoreError;
    match error {
        AdvanceStoreError::Busy(_) => RegisterError::Busy,
        other => RegisterError::Failed(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hints::FileObjects;
    use logkeeper_contract::{AdvanceStream, CellId, PoolId, Zone};
    use logkeeper_keeper::{KeeperIdentity, StoreSettings};
    use logkeeper_proto::{HintState, KeeperHint, KeeperLease};
    use logkeeper_testkit::TestIdentities;

    async fn publish(
        objects: &dyn Objects,
        scope: &Scope,
        signer: &dyn IdentitySigner,
        verifier: &dyn IdentityVerifier,
        lease: &KeeperLease,
    ) -> KeeperPresence {
        let hint = KeeperHint::of(
            lease.member.keeper,
            Zone::new("a").unwrap(),
            ["127.0.0.1:5448"],
            HintState::Active,
            lease.deadline_ms(),
            1,
        );
        KeeperPresence::publish(
            objects,
            &scope.cell,
            hint,
            1,
            lease.store_generation,
            lease.renewed_ms,
            lease.drift_ms,
            signer,
            verifier,
        )
        .await
        .unwrap()
    }

    async fn admit(
        directory: &LeaseDirectory,
        objects: &dyn Objects,
        scope: &Scope,
        signer: &dyn IdentitySigner,
        verifier: &dyn IdentityVerifier,
        lease: &KeeperLease,
    ) {
        let presence = publish(objects, scope, signer, verifier, lease).await;
        directory
            .admit(
                objects,
                signer,
                verifier,
                lease.member,
                &presence,
                lease.renewed_ms,
            )
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn first_refresh_fences_the_persisted_incarnation_after_restart() {
        let temp = tempfile::tempdir().unwrap();
        let objects = FileObjects(temp.path().join("directory"));
        let scope = Scope {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new("pool").unwrap(),
        };
        let keeper = KeeperId(1);
        let identities = TestIdentities::new();
        let signer = identities.issue_node(
            keeper,
            scope.cell.clone(),
            PoolId::new(PoolId::KEEPERS).unwrap(),
        );
        let directory = LeaseDirectory::new(scope.clone());
        let open = || {
            SegmentStore::open_with_clock(
                &temp.path().join("keeper"),
                StoreSettings::new(
                    KeeperIdentity::unsigned(
                        keeper,
                        Zone::new("a").unwrap(),
                        Some(scope.cell.clone()),
                    ),
                    100,
                ),
                Arc::new(|| 10_000),
            )
            .unwrap()
        };
        let stream = AdvanceStream {
            scope: scope.clone(),
            birth: 1,
            range: Default::default(),
        };
        let store = open();
        let lease = KeeperLease {
            member: SourceIncarnation {
                keeper,
                incarnation: 1_u128 << 64,
            },
            store_generation: store.outbox_origin(&scope).unwrap().incarnation,
            renewed_ms: 1,
            ttl_ms: 60_000,
            drift_ms: 1,
        };
        admit(&directory, &objects, &scope, &signer, &identities, &lease).await;
        let mut writer = ViewFollower::new(scope.clone());
        let birth = ViewChanges {
            join: vec![lease.member],
            open: vec![RangeId {
                bounds: Default::default(),
                birth: 1,
            }],
            ..ViewChanges::default()
        };
        assert_eq!(
            writer
                .propose(&objects, &signer, &identities, writer.position(), 1, birth)
                .await,
            Ok(true)
        );
        store
            .install_source_lease(scope.clone(), lease.clone())
            .unwrap();
        drop(store);

        let store = open();
        assert_eq!(
            store.recorded_source_lease(&scope).unwrap(),
            Some(lease.member)
        );
        assert!(matches!(
            store.install_source_lease(scope.clone(), lease.clone()),
            Err(logkeeper_keeper::AdvanceStoreError::Busy(_))
        ));
        let mut follower = ViewFollower::new(scope.clone());
        let mut installed = None;
        assert_eq!(
            refresh_source_view(
                &mut follower,
                &objects,
                &identities,
                &store,
                &scope,
                &mut installed
            )
            .await,
            Ok(ViewUpdate::Advanced)
        );
        let renewed = KeeperLease {
            renewed_ms: 9,
            ..lease
        };
        publish(&objects, &scope, &signer, &identities, &renewed).await;
        store
            .install_source_lease(scope.clone(), renewed.clone())
            .unwrap();
        assert!(store.source_advances(&stream, None, 1).is_ok());
        drop(store);

        directory
            .complete_drain(&objects, &signer, &identities, renewed.member, 10)
            .await
            .unwrap();
        let removal = ViewChanges {
            remove: vec![renewed.member],
            ..ViewChanges::default()
        };
        assert_eq!(
            writer
                .propose(
                    &objects,
                    &signer,
                    &identities,
                    writer.position(),
                    10,
                    removal
                )
                .await,
            Ok(true)
        );

        let store = open();
        assert_eq!(
            store.recorded_source_lease(&scope).unwrap(),
            Some(renewed.member)
        );
        assert!(renewed.assigns_at(10));
        assert!(matches!(
            store.source_advances(&stream, None, 1),
            Err(logkeeper_keeper::AdvanceStoreError::Busy(_))
        ));
        let mut follower = ViewFollower::new(scope.clone());
        let mut installed = None;
        assert_eq!(
            refresh_source_view(
                &mut follower,
                &objects,
                &identities,
                &store,
                &scope,
                &mut installed
            )
            .await,
            Ok(ViewUpdate::Advanced)
        );
        assert_eq!(follower.position().epoch, 2);
        assert!(follower.current().members.is_empty());
        // A later reference to the recovered identity must not grant authority
        // after the verified removal.
        store.observe_recovered_source_lease(&scope, renewed.member);
        assert!(matches!(
            store.install_source_lease(scope.clone(), renewed.clone()),
            Err(logkeeper_keeper::AdvanceStoreError::Busy(_))
        ));
        assert!(matches!(
            store.source_advances(&stream, None, 1),
            Err(logkeeper_keeper::AdvanceStoreError::Busy(_))
        ));

        let replacement = KeeperLease {
            member: SourceIncarnation {
                keeper,
                incarnation: 3_u128 << 64,
            },
            renewed_ms: 10,
            ..renewed
        };
        admit(
            &directory,
            &objects,
            &scope,
            &signer,
            &identities,
            &replacement,
        )
        .await;
        let rejoin = ViewChanges {
            join: vec![replacement.member],
            ..ViewChanges::default()
        };
        assert_eq!(
            writer
                .propose(
                    &objects,
                    &signer,
                    &identities,
                    writer.position(),
                    10,
                    rejoin
                )
                .await,
            Ok(true)
        );
        assert_eq!(
            refresh_source_view(
                &mut follower,
                &objects,
                &identities,
                &store,
                &scope,
                &mut installed
            )
            .await,
            Ok(ViewUpdate::Advanced)
        );
        store
            .install_source_lease(scope, replacement.clone())
            .unwrap();
        assert_eq!(
            store.recorded_source_lease(&stream.scope).unwrap(),
            Some(replacement.member)
        );
    }

    #[tokio::test]
    async fn applying_own_removal_revokes_a_live_numbering_lease_before_rejoin() {
        let temp = tempfile::tempdir().unwrap();
        let objects = FileObjects(temp.path().join("directory"));
        let scope = Scope {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new("pool").unwrap(),
        };
        let keeper = KeeperId(1);
        let identities = TestIdentities::new();
        let signer = identities.issue_node(
            keeper,
            scope.cell.clone(),
            PoolId::new(PoolId::KEEPERS).unwrap(),
        );
        let directory = LeaseDirectory::new(scope.clone());
        let store = SegmentStore::open_with_clock(
            &temp.path().join("keeper"),
            StoreSettings::new(
                KeeperIdentity::unsigned(keeper, Zone::new("a").unwrap(), Some(scope.cell.clone())),
                100,
            ),
            Arc::new(|| 10_000),
        )
        .unwrap();
        let stream = AdvanceStream {
            scope: scope.clone(),
            birth: 1,
            range: Default::default(),
        };
        let lease = KeeperLease {
            member: SourceIncarnation {
                keeper,
                incarnation: 1_u128 << 64,
            },
            store_generation: store.outbox_origin(&scope).unwrap().incarnation,
            renewed_ms: 1,
            ttl_ms: 60_000,
            drift_ms: 1,
        };
        admit(&directory, &objects, &scope, &signer, &identities, &lease).await;
        let mut writer = ViewFollower::new(scope.clone());
        let base = writer.position();
        let birth = ViewChanges {
            join: vec![lease.member],
            open: vec![RangeId {
                bounds: Default::default(),
                birth: 1,
            }],
            ..ViewChanges::default()
        };
        assert_eq!(
            writer
                .propose(&objects, &signer, &identities, base, 1, birth)
                .await,
            Ok(true)
        );
        store
            .install_source_lease(scope.clone(), lease.clone())
            .unwrap();
        let mut follower = ViewFollower::new(scope.clone());
        let mut installed = Some(lease.member);
        assert_eq!(
            refresh_source_view(
                &mut follower,
                &objects,
                &identities,
                &store,
                &scope,
                &mut installed
            )
            .await,
            Ok(ViewUpdate::Advanced)
        );
        assert!(store.source_advances(&stream, None, 1).is_ok());

        let base = writer.position();
        let remove_and_readd = ViewChanges {
            remove: vec![lease.member],
            join: vec![SourceIncarnation {
                keeper,
                incarnation: 2_u128 << 64,
            }],
            ..ViewChanges::default()
        };
        assert!(matches!(
            writer
                .propose(&objects, &signer, &identities, base, 2, remove_and_readd)
                .await,
            Err(RegisterError::Failed(_))
        ));
        assert_eq!(writer.position(), base);
        directory
            .complete_drain(&objects, &signer, &identities, lease.member, 2)
            .await
            .unwrap();
        let removal = ViewChanges {
            remove: vec![lease.member],
            ..ViewChanges::default()
        };
        assert_eq!(
            writer
                .propose(&objects, &signer, &identities, base, 2, removal)
                .await,
            Ok(true)
        );

        let replacement = KeeperLease {
            member: SourceIncarnation {
                keeper,
                incarnation: 3_u128 << 64,
            },
            renewed_ms: 3,
            ..lease.clone()
        };
        admit(
            &directory,
            &objects,
            &scope,
            &signer,
            &identities,
            &replacement,
        )
        .await;
        let base = writer.position();
        let rejoin = ViewChanges {
            join: vec![replacement.member],
            ..ViewChanges::default()
        };
        assert_eq!(
            writer
                .propose(&objects, &signer, &identities, base, 3, rejoin)
                .await,
            Ok(true)
        );

        assert!(lease.assigns_at(10));
        assert!(store.source_advances(&stream, None, 1).is_ok());
        assert_eq!(
            refresh_source_view(
                &mut follower,
                &objects,
                &identities,
                &store,
                &scope,
                &mut installed
            )
            .await,
            Ok(ViewUpdate::Advanced)
        );
        assert_eq!(follower.current().members, [replacement.member]);
        assert_eq!(installed, None);
        assert!(matches!(
            store.source_advances(&stream, None, 1),
            Err(logkeeper_keeper::AdvanceStoreError::Busy(_))
        ));
        assert!(matches!(
            store.install_source_lease(scope.clone(), lease),
            Err(logkeeper_keeper::AdvanceStoreError::Busy(_))
        ));

        store
            .install_source_lease(scope, replacement.clone())
            .unwrap();
        let logkeeper_keeper::SourcePage::Entries { next, .. } =
            store.source_advances(&stream, None, 1).unwrap()
        else {
            panic!("fresh source origin");
        };
        assert_eq!((next.source, next.sequence), (replacement.member, 0));
    }
}
