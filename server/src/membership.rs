//! Pool membership follows the signed directory. Pool leases fence source
//! advancement independently of placement hints and append admission.

use std::{io, sync::Arc};

use logkeeper_contract::{
    CellId, IdentitySigner, IdentityVerifier, KeeperId, Scope, SourceIncarnation,
};
use logkeeper_keeper::SegmentStore;
use logkeeper_net::{ReloadingIdentity, S3Objects, Transport, connect};
use logkeeper_proto::{
    KeeperLease, LeaseDirectory, Objects, RangeId, RegisterError, ViewChanges, ViewFollower,
    ViewSnapshot, ViewUpdate,
};

use crate::{
    config::AdvanceDirectoryConfig,
    forwarding::{DirectoryDiscovery, RoutingPublisher, RoutingUpdate},
    hints::FileObjects,
    metrics::{ForwardingLane, ForwardingMetrics},
};

pub(crate) struct Membership {
    objects: Arc<dyn Objects>,
    views: Vec<PoolView>,
    identity: Arc<ReloadingIdentity>,
    keeper: KeeperId,
    drift_ms: u64,
    routing: RoutingPublisher,
}

struct PoolView {
    scope: Scope,
    chain: ViewFollower,
    leases: LeaseDirectory,
    installed: Option<SourceIncarnation>,
    published: u64,
    numbered_through: u64,
    drain: Option<(u64, tokio::sync::oneshot::Receiver<()>)>,
    identity_revision: u64,
    discovery: Arc<DirectoryDiscovery>,
    transport: Arc<dyn Transport>,
}

impl Membership {
    pub(crate) async fn open(
        config: AdvanceDirectoryConfig,
        cell: &CellId,
        keeper: KeeperId,
        identity: Arc<ReloadingIdentity>,
        routing: RoutingPublisher,
    ) -> io::Result<Self> {
        let objects: Arc<dyn Objects> = match (config.bucket, config.directory) {
            (Some(bucket), None) => {
                let bucket = bucket
                    .strip_prefix("s3://")
                    .filter(|name| !name.is_empty() && !name.contains('/'))
                    .ok_or_else(|| invalid("advance_directory.bucket must be s3://<bucket>"))?;
                Arc::new(S3Objects::from_env_default_https(bucket.to_owned()).await)
            }
            (None, Some(directory)) if directory.is_absolute() => Arc::new(FileObjects(directory)),
            _ => {
                return Err(invalid(
                    "advance_directory requires a bucket or absolute directory",
                ));
            }
        };
        let pools: std::collections::BTreeSet<_> = config.pools.into_iter().collect();
        if pools.is_empty() || pools.iter().any(|pool| pool.is_reserved()) {
            return Err(invalid("advance_directory requires application pools"));
        }
        let views = pools
            .into_iter()
            .map(|pool| {
                PoolView::new(
                    Scope {
                        cell: cell.clone(),
                        pool,
                    },
                    &objects,
                    &identity,
                )
            })
            .collect();
        Ok(Self {
            objects,
            views,
            identity,
            keeper,
            drift_ms: config.drift_ms,
            routing,
        })
    }

    pub(crate) async fn renew(
        &mut self,
        store: &SegmentStore,
        address: &str,
        ttl_ms: u64,
    ) {
        let identity = self.identity.as_ref();
        let mut changes = std::collections::HashMap::new();
        for proposal in self.routing.proposals() {
            changes.insert(proposal.scope, (proposal.view, proposal.changes));
        }
        for view in &mut self.views {
            let hint = KeeperLease {
                member: SourceIncarnation {
                    keeper: self.keeper,
                    incarnation: 0,
                },
                store_generation: 0,
                renewed_ms: 0,
                ttl_ms,
                drift_ms: self.drift_ms,
                address: address.to_owned(),
            };
            match view
                .renew(
                    self.objects.as_ref(),
                    identity,
                    store,
                    hint,
                    &self.routing.metrics,
                )
                .await
            {
                Ok(()) => {}
                Err(error) => {
                    self.routing.metrics.lease_failed(&error);
                    eprintln!(
                        "logkeeper keeper: directory renewal failed for {}: {error:?}",
                        view.scope.pool
                    );
                }
            }
            if let Some((epoch, change)) = changes.remove(&view.scope)
                && view.installed.is_some()
                && view.chain.position().epoch == epoch
            {
                match view
                    .propose(self.objects.as_ref(), identity, store, wall_ms(), change)
                    .await
                {
                    Ok(_) => {}
                    Err(error) => {
                        self.routing.metrics.lane_failed(ForwardingLane::Range);
                        eprintln!(
                            "logkeeper keeper: range proposal for {}: {error:?}",
                            view.scope.pool
                        );
                    }
                }
            }
            view.publish(&self.routing, identity, store).await;
            match view
                .finish_drain(
                    self.objects.as_ref(),
                    identity,
                    store,
                    &self.routing,
                    wall_ms(),
                )
                .await
            {
                Ok(()) => {}
                Err(error) => {
                    self.routing.metrics.lane_failed(ForwardingLane::Source);
                    eprintln!("logkeeper keeper: drain for {}: {error:?}", view.scope.pool)
                }
            }
        }
    }
}

impl PoolView {
    fn new(scope: Scope, objects: &Arc<dyn Objects>, identity: &Arc<ReloadingIdentity>) -> Self {
        let verifier: Arc<dyn logkeeper_contract::IdentityVerifier> = identity.clone();
        let discovery = Arc::new(DirectoryDiscovery::new(
            scope.clone(),
            objects.clone(),
            verifier,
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
            identity_revision,
            discovery,
            transport,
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
        now_ms: u64,
    ) -> Result<(), RegisterError> {
        let base = self.chain.position();
        if self.published != base.epoch || self.installed.is_none() {
            self.drain = None;
            return Ok(());
        }
        let member = self.installed.expect("published local member");
        if self
            .drain
            .as_ref()
            .is_some_and(|(epoch, _)| *epoch != base.epoch)
        {
            self.drain = None;
        }
        if let Some((_, pending)) = &mut self.drain {
            use tokio::sync::oneshot::error::TryRecvError;
            match pending.try_recv() {
                Ok(()) => {
                    self.drain = None;
                    if !store.draining() {
                        return Ok(());
                    }
                    self.leases
                        .complete_drain(objects, identity, identity, member, now_ms)
                        .await?;
                    store.fence_source_lease(&self.scope, member);
                    let changes = ViewChanges {
                        remove: vec![member],
                        ..ViewChanges::default()
                    };
                    self.propose(objects, identity, store, now_ms, changes)
                        .await?;
                    return Ok(());
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Closed) => self.drain = None,
            }
        }
        if let Some(cut) = store.drain_source_cut(&self.scope).map_err(store_error)? {
            self.drain = Some((
                base.epoch,
                routing.drain(self.scope.clone(), base.epoch, cut).await,
            ));
        }
        Ok(())
    }

    async fn renew(
        &mut self,
        objects: &dyn Objects,
        identity: &ReloadingIdentity,
        store: &SegmentStore,
        mut lease: KeeperLease,
        metrics: &ForwardingMetrics,
    ) -> Result<(), RegisterError> {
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
            return Ok(());
        }
        let keeper = lease.member.keeper;
        let current = self
            .chain
            .current()
            .members
            .binary_search_by_key(&keeper, |member| member.keeper)
            .ok()
            .map(|at| self.chain.current().members[at]);
        lease.store_generation = store
            .outbox_origin(&self.scope)
            .map_err(register_error)?
            .incarnation;
        // A slow view fetch or renewal of another configured pool must not
        // consume this pool's numbering interval before it is issued.
        lease.renewed_ms = wall_ms();
        if let Some(member) = current {
            lease.member = member;
            match self
                .leases
                .renew(objects, identity, identity, lease.clone())
                .await
            {
                Ok(()) => {
                    store
                        .install_source_lease(self.scope.clone(), lease.clone())
                        .map_err(store_error)?;
                    self.installed = Some(member);
                }
                Err(RegisterError::Lost) => {
                    metrics.lease_failed(&RegisterError::Lost);
                    if self
                        .leases
                        .read(objects, identity, member)
                        .await?
                        .is_some_and(|(_, fence)| fence.is_some())
                    {
                        store.fence_source_lease(&self.scope, member);
                        let changes = ViewChanges {
                            remove: vec![member],
                            ..ViewChanges::default()
                        };
                        self.propose(objects, identity, store, lease.renewed_ms, changes)
                            .await?;
                        return Ok(());
                    }
                }
                Err(error) => return Err(error),
            }
            self.remove_expired(objects, identity, store, member, lease.renewed_ms)
                .await?;
        } else {
            if store.draining() && store.live() == 0 {
                return Ok(());
            }
            let epoch = self
                .chain
                .position()
                .epoch
                .checked_add(1)
                .ok_or_else(|| register_error(invalid("view epoch exhausted")))?;
            lease.member.incarnation =
                (u128::from(epoch) << 64) | (uuid::Uuid::new_v4().as_u128() & u128::from(u64::MAX));
            self.leases
                .renew(objects, identity, identity, lease.clone())
                .await?;
            let mut changes = ViewChanges {
                join: vec![lease.member],
                ..ViewChanges::default()
            };
            if epoch == 1 {
                changes.open.push(RangeId {
                    bounds: Default::default(),
                    birth: epoch,
                });
            }
            if self
                .propose(objects, identity, store, lease.renewed_ms, changes)
                .await?
            {
                // A helper may have advanced the head again before our CAS.
                let update = refresh_source_view(
                    &mut self.chain,
                    objects,
                    identity,
                    store,
                    &self.scope,
                    &mut self.installed,
                )
                .await?;
                if update != ViewUpdate::CatchingUp
                    && self
                        .chain
                        .current()
                        .members
                        .binary_search(&lease.member)
                        .is_ok()
                {
                    let member = lease.member;
                    store
                        .install_source_lease(self.scope.clone(), lease)
                        .map_err(store_error)?;
                    self.installed = Some(member);
                }
            }
        }
        Ok(())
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
    use logkeeper_contract::{AdvanceStream, PoolId, Zone};
    use logkeeper_keeper::{KeeperIdentity, StoreSettings};
    use logkeeper_testkit::TestIdentities;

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
            address: "127.0.0.1:5448".into(),
        };
        directory
            .renew(&objects, &signer, &identities, lease.clone())
            .await
            .unwrap();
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
        directory
            .renew(&objects, &signer, &identities, renewed.clone())
            .await
            .unwrap();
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
        directory
            .renew(&objects, &signer, &identities, replacement.clone())
            .await
            .unwrap();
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
            address: "127.0.0.1:5448".into(),
        };
        directory
            .renew(&objects, &signer, &identities, lease.clone())
            .await
            .unwrap();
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
        directory
            .renew(&objects, &signer, &identities, replacement.clone())
            .await
            .unwrap();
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
