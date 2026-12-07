//! Pool membership follows the signed directory. Hint renewals and source
//! advancement share an incarnation, while append admission stays independent.

use std::{io, sync::Arc};

use logkeeper_contract::{CellId, IdentitySigner, KeeperId, Scope, SourceIncarnation};
use logkeeper_keeper::SegmentStore;
use logkeeper_net::{ReloadingIdentity, S3Objects, Transport, connect};
use logkeeper_proto::{
    ConditionalObjects, KeeperLease, LeaseDirectory, RangeId, RegisterError, ViewChanges, ViewFollower, ViewUpdate,
};

use crate::{
    config::AdvanceDirectoryConfig, forwarding::{DirectoryDiscovery, RoutingPublisher, RoutingUpdate}, hints::FileObjects,
};

pub(crate) struct Membership {
    objects: Arc<dyn ConditionalObjects>,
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
        config: AdvanceDirectoryConfig, cell: &CellId, keeper: KeeperId, identity: Arc<ReloadingIdentity>, routing: RoutingPublisher,
    ) -> io::Result<Self> {
        let objects: Arc<dyn ConditionalObjects> = match (config.bucket, config.directory) {
            (Some(bucket), None) => {
                let bucket = bucket.strip_prefix("s3://").filter(|name| !name.is_empty() && !name.contains('/'))
                    .ok_or_else(|| invalid("advance_directory.bucket must be s3://<bucket>"))?;
                Arc::new(S3Objects::from_env(bucket.to_owned()).await)
            }
            (None, Some(directory)) if directory.is_absolute() => Arc::new(FileObjects(directory)),
            _ => return Err(invalid("advance_directory requires a bucket or absolute directory")),
        };
        let pools: std::collections::BTreeSet<_> = config.pools.into_iter().collect();
        if pools.is_empty() || pools.iter().any(|pool| pool.is_reserved()) {
            return Err(invalid("advance_directory requires application pools"));
        }
        let views = pools.into_iter().map(|pool| {
            PoolView::new(Scope { cell: cell.clone(), pool }, &objects, &identity)
        }).collect();
        Ok(Self { objects, views, identity, keeper, drift_ms: config.drift_ms, routing })
    }

    pub(crate) async fn renew(
        &mut self, store: &SegmentStore, address: &str, renewed_ms: u64, ttl_ms: u64,
    ) {
        for scope in self.routing.discovered() {
            if !self.views.iter().any(|view| view.scope == scope) {
                self.views.push(PoolView::new(scope, &self.objects, &self.identity));
            }
        }
        let identity = self.identity.as_ref();
        let mut changes = std::collections::HashMap::new();
        for proposal in self.routing.proposals() {
            changes.insert(proposal.scope, (proposal.view, proposal.changes));
        }
        for view in &mut self.views {
            let hint = KeeperLease {
                member: SourceIncarnation { keeper: self.keeper, incarnation: 0 },
                store_generation: 0, renewed_ms, ttl_ms, drift_ms: self.drift_ms, address: address.to_owned(),
            };
            match view.renew(self.objects.as_ref(), identity, store, hint).await {
                Ok(()) | Err(RegisterError::Busy | RegisterError::Lost | RegisterError::Ambiguous) => {}
                Err(error) => eprintln!("logkeeper keeper: directory renewal failed for {}: {error:?}", view.scope.pool),
            }
            if let Some((epoch, change)) = changes.remove(&view.scope)
                && view.installed.is_some() && view.chain.position().epoch == epoch
            {
                let base = view.chain.position();
                match view.chain.propose(self.objects.as_ref(), identity, identity, base, renewed_ms, change).await {
                    Ok(_) | Err(RegisterError::Busy | RegisterError::Lost | RegisterError::Ambiguous) => {}
                    Err(error) => eprintln!("logkeeper keeper: range proposal for {}: {error:?}", view.scope.pool),
                }
                view.fence_departed(store);
            }
            view.publish(&self.routing, identity, store);
            match view.finish_drain(self.objects.as_ref(), identity, store, &self.routing, renewed_ms).await {
                Ok(()) | Err(RegisterError::Busy | RegisterError::Lost | RegisterError::Ambiguous) => {}
                Err(error) => eprintln!("logkeeper keeper: drain for {}: {error:?}", view.scope.pool),
            }
        }
    }
}

impl PoolView {
    fn new(scope: Scope, objects: &Arc<dyn ConditionalObjects>, identity: &Arc<ReloadingIdentity>) -> Self {
        let verifier: Arc<dyn logkeeper_contract::IdentityVerifier> = identity.clone();
        let discovery = Arc::new(DirectoryDiscovery::new(scope.clone(), objects.clone(), verifier));
        let (certificate, identity_revision) = identity.current_with_revision();
        let transport = connect(certificate, discovery.clone());
        Self { scope: scope.clone(), chain: ViewFollower::new(scope.clone()), leases: LeaseDirectory::new(scope),
            installed: None, published: 0, numbered_through: 0, drain: None, identity_revision, discovery, transport }
    }

    fn publish(&mut self, routing: &RoutingPublisher, identity: &ReloadingIdentity, store: &SegmentStore) {
        let (cert, revision) = identity.current_with_revision();
        let mut replaced = false;
        if self.identity_revision != revision {
            if self.transport.identity_id() == cert.key_digest() {
                if let Err(error) = self.transport.renew(cert) {
                    eprintln!("logkeeper keeper: forwarding identity renewal failed: {error}");
                    return;
                }
            } else {
                self.transport = connect(cert, self.discovery.clone());
                replaced = true;
            }
            self.identity_revision = revision;
        }
        let epoch = self.chain.position().epoch;
        if epoch > self.published || (replaced && epoch != 0) {
            let view = self.chain.current().clone();
            if self.installed.is_none() && view.members.binary_search_by_key(&identity.keeper(), |source| source.keeper).is_ok() { return; }
            if let Some(source) = self.installed {
                let first = ((source.incarnation >> 64) as u64).max(self.numbered_through.saturating_add(1));
                let at = view.transitions.partition_point(|change| change.view < first);
                for change in &view.transitions[at..] {
                    if let Err(error) = store.apply_source_transition(&change.scoped(&self.scope), source) {
                        eprintln!("logkeeper keeper: source boundary for {} at {}: {error}", self.scope.pool, change.view);
                        return;
                    }
                    self.numbered_through = change.view;
                }
            }
            let predecessor = self.chain.predecessor().filter(|(link, _)| link.epoch != 0);
            if let Some((link, before)) = predecessor {
                store.install_owner_view(self.scope.clone(), link.epoch, before);
            }
            store.install_owner_view(self.scope.clone(), epoch, &view);
            self.discovery.set_members(&view.members);
            routing.publish(RoutingUpdate { scope: self.scope.clone(), epoch, transport_revision: revision, view,
                predecessor: predecessor.map(|(link, before)| (link.epoch, before.clone())),
                transport: self.transport.clone() });
            self.published = epoch;
        }
    }

    async fn finish_drain(
        &mut self, objects: &dyn ConditionalObjects, identity: &ReloadingIdentity, store: &SegmentStore,
        routing: &RoutingPublisher, now_ms: u64,
    ) -> Result<(), RegisterError> {
        let base = self.chain.position();
        if self.published != base.epoch || self.installed.is_none() {
            self.drain = None;
            return Ok(());
        }
        let member = self.installed.expect("published local member");
        if self.drain.as_ref().is_some_and(|(epoch, _)| *epoch != base.epoch) {
            self.drain = None;
        }
        if let Some((_, pending)) = &mut self.drain {
            use tokio::sync::oneshot::error::TryRecvError;
            match pending.try_recv() {
                Ok(()) => {
                    self.drain = None;
                    if !store.draining() { return Ok(()); }
                    self.leases.complete_drain(objects, identity, identity, member, now_ms).await?;
                    store.fence_source_lease(&self.scope, member);
                    let changes = ViewChanges { remove: vec![member], ..ViewChanges::default() };
                    self.chain.propose(objects, identity, identity, base, now_ms, changes).await?;
                    self.fence_departed(store);
                    return Ok(());
                }
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Closed) => self.drain = None,
            }
        }
        if let Some(cut) = store.drain_source_cut(&self.scope).map_err(register_error)? {
            self.drain = Some((base.epoch, routing.drain(self.scope.clone(), base.epoch, cut)));
        }
        Ok(())
    }

    async fn renew(
        &mut self, objects: &dyn ConditionalObjects, identity: &ReloadingIdentity,
        store: &SegmentStore, mut lease: KeeperLease,
    ) -> Result<(), RegisterError> {
        let update = self.chain.refresh(objects, identity).await?;
        self.fence_departed(store);
        if update == ViewUpdate::CatchingUp { return Ok(()); }
        let keeper = lease.member.keeper;
        let current = self.chain.current().members.binary_search_by_key(&keeper, |member| member.keeper)
            .ok().map(|at| self.chain.current().members[at]);
        lease.store_generation = store.outbox_origin(&self.scope).map_err(register_error)?.incarnation;
        if let Some(member) = current {
            lease.member = member;
            match self.leases.renew(objects, identity, identity, lease.clone()).await {
                Ok(()) => {
                    store.install_source_lease(self.scope.clone(), lease.clone()).map_err(register_error)?;
                    self.installed = Some(member);
                }
                Err(RegisterError::Lost) => {
                    if self.leases.read(objects, identity, member).await?.is_some_and(|(_, fence)| fence.is_some()) {
                        store.fence_source_lease(&self.scope, member);
                        let base = self.chain.position();
                        let changes = ViewChanges { remove: vec![member], ..ViewChanges::default() };
                        self.chain.propose(objects, identity, identity, base, lease.renewed_ms, changes).await?;
                        self.fence_departed(store);
                        return Ok(());
                    }
                }
                Err(error) => return Err(error),
            }
            self.remove_expired(objects, identity, member, lease.renewed_ms).await?;
            self.fence_departed(store);
        } else {
            if store.draining() && store.live() == 0 { return Ok(()); }
            let epoch = self.chain.position().epoch.checked_add(1).ok_or_else(|| register_error(invalid("view epoch exhausted")))?;
            lease.member.incarnation = (u128::from(epoch) << 64) | (uuid::Uuid::new_v4().as_u128() & u128::from(u64::MAX));
            self.leases.renew(objects, identity, identity, lease.clone()).await?;
            let mut changes = ViewChanges { join: vec![lease.member], ..ViewChanges::default() };
            if epoch == 1 { changes.open.push(RangeId { bounds: Default::default(), birth: epoch }); }
            let base = self.chain.position();
            if self.chain.propose(objects, identity, identity, base, lease.renewed_ms, changes).await? {
                // A helper may have advanced the head again before our CAS.
                let update = self.chain.refresh(objects, identity).await?;
                self.fence_departed(store);
                if update != ViewUpdate::CatchingUp && self.chain.current().members.binary_search(&lease.member).is_ok() {
                    let member = lease.member;
                    store.install_source_lease(self.scope.clone(), lease).map_err(register_error)?;
                    self.installed = Some(member);
                }
            }
        }
        Ok(())
    }

    fn fence_departed(&mut self, store: &SegmentStore) {
        if let Some(installed) = self.installed && self.chain.current().members.binary_search(&installed).is_err() {
            store.fence_source_lease(&self.scope, installed);
            self.installed = None;
        }
    }

    async fn remove_expired(
        &mut self, objects: &dyn ConditionalObjects, identity: &ReloadingIdentity,
        own: SourceIncarnation, now_ms: u64,
    ) -> Result<(), RegisterError> {
        let members = &self.chain.current().members;
        let index = members.binary_search(&own).expect("current member");
        let successor = members[(index + 1) % members.len()];
        // Pay for one neighbor probe in steady state. Only a confirmed fence
        // triggers the pass that coalesces other expired members into the CAS.
        if !self.leases.fence_expired(objects, identity, own, now_ms).await?
            && (successor == own || !self.leases.fence_expired(objects, identity, successor, now_ms).await?)
        {
            return Ok(());
        }
        let mut remove = Vec::new();
        for &member in members {
            if self.leases.fence_expired(objects, identity, member, now_ms).await? { remove.push(member); }
        }
        let changes = ViewChanges { remove, ..ViewChanges::default() };
        self.chain.propose(objects, identity, identity, self.chain.position(), now_ms, changes).await?;
        Ok(())
    }
}

fn invalid(message: &str) -> io::Error { io::Error::new(io::ErrorKind::InvalidInput, message) }

fn register_error(error: io::Error) -> RegisterError {
    if error.kind() == io::ErrorKind::WouldBlock { RegisterError::Busy } else { RegisterError::Failed(error.to_string()) }
}
