//! Verified authority used to route a session's kernel operations.

use std::sync::Arc;

use journal_contract::next::{BoxFuture, JournalError, Result, StreamId};
use journal_history::{
    KeeperId,
    attest::{Anchor, Authority, CertifiedLink, JournalProof, VerifiedChain, verify_authority},
    kernel::IdentityId,
};
use parking_lot::Mutex;
use tokio::{sync::Mutex as AsyncMutex, time::Instant};

use crate::stream::{
    kwire::{Reply, Request, Transport, TransportError},
    proposer::watch::LANE_TIMEOUT,
};

use super::{super::authority::authenticated::Source, AuthoritySource};

/// A keeper replacement changes the named routes. Reuse the authenticated
/// proof client and its certificate cache while the route set stays stable.
pub(crate) struct NetworkAuthority {
    anchor: Arc<Anchor>,
    transport: Arc<dyn Transport>,
    routes: Box<dyn Fn() -> Vec<KeeperId> + Send + Sync>,
    source: Mutex<Option<(Vec<KeeperId>, Arc<Source>)>>,
}

impl NetworkAuthority {
    pub(crate) fn new(
        anchor: Arc<Anchor>,
        transport: Arc<dyn Transport>,
        routes: impl Fn() -> Vec<KeeperId> + Send + Sync + 'static,
    ) -> Self {
        Self {
            anchor,
            transport,
            routes: Box::new(routes),
            source: Mutex::default(),
        }
    }

    fn source(&self) -> Arc<Source> {
        let routes = (self.routes)();
        let mut current = self.source.lock();
        if let Some((known, source)) = &*current
            && *known == routes
        {
            return source.clone();
        }
        let source = Arc::new(Source::new(
            self.anchor.clone(),
            self.transport.clone(),
            routes.clone(),
        ));
        *current = Some((routes, source.clone()));
        source
    }
}

impl Transport for NetworkAuthority {
    fn identity_id(&self) -> IdentityId {
        self.transport.identity_id()
    }

    fn call(
        &self,
        keeper: KeeperId,
        request: Request,
    ) -> BoxFuture<'_, std::result::Result<Reply, TransportError>> {
        Box::pin(async move { self.source().transport().call(keeper, request).await })
    }
}

impl AuthoritySource for NetworkAuthority {
    fn locate(&self, stream: StreamId) -> BoxFuture<'_, Result<Authority>> {
        Box::pin(async move { self.source().locate(stream).await.map_err(proof_error) })
    }

    fn roster(&self) -> BoxFuture<'_, Result<JournalProof>> {
        Box::pin(async move { self.source().roster().await.map_err(proof_error) })
    }
}

fn proof_error(error: journal_contract::JournalError) -> JournalError {
    match error {
        journal_contract::JournalError::Corrupted => JournalError::Corrupted,
        journal_contract::JournalError::NotFound => JournalError::NotFound,
        _ => JournalError::Unavailable,
    }
}

#[derive(Clone)]
pub(super) struct Proofs {
    pub anchor: Arc<Anchor>,
    pub source: Arc<dyn AuthoritySource>,
    watch_roster: Arc<AsyncMutex<WatchRoster>>,
}

impl Proofs {
    pub(super) fn new(anchor: Arc<Anchor>, source: Arc<dyn AuthoritySource>) -> Self {
        Self {
            anchor,
            source,
            watch_roster: Arc::default(),
        }
    }

    pub(super) async fn locate(&self, stream: StreamId, cache: &Cache) -> Result<Arc<Basis>> {
        let proof = self.source.locate(stream).await?;
        cache.install(&self.anchor, Basis::verify(&self.anchor, stream, proof)?)
    }

    pub(super) async fn watch_basis(&self, stream: StreamId, cache: &Cache) -> Result<Arc<Basis>> {
        let Some(basis) = cache.get() else {
            return self.locate(stream, cache).await;
        };
        let Some(roster) = self.watch_roster().await else {
            return Ok(basis);
        };
        let journal_stream = stream == self.anchor.stream();
        if roster.chain.roster_end() <= basis.chain.roster_end()
            && (!journal_stream || roster.chain.link() <= basis.chain.link())
        {
            return Ok(basis);
        }
        if journal_stream {
            return cache.install(&self.anchor, (*roster).clone());
        }

        let source = Authority {
            journal: roster.source.journal.clone(),
            genesis: basis.source.genesis.clone(),
            links: basis.source.links.clone(),
        };
        cache.install(&self.anchor, Basis::verify(&self.anchor, stream, source)?)
    }

    async fn watch_roster(&self) -> Option<Arc<Basis>> {
        // All stream watches under one session share the latest verified roster.
        let mut cached = self.watch_roster.lock().await;
        if cached
            .checked
            .is_some_and(|last| last.elapsed() < LANE_TIMEOUT)
        {
            return cached.proof.get();
        }
        let raw = self.source.roster().await;
        cached.checked = Some(Instant::now());
        if let Ok(journal) = raw {
            let source = Authority {
                links: journal.links.clone(),
                journal,
                genesis: self.anchor.genesis().clone(),
            };
            if let Ok(basis) = Basis::verify(&self.anchor, self.anchor.stream(), source) {
                let _ = cached.proof.install(&self.anchor, basis);
            }
        }
        cached.proof.get()
    }
}

#[derive(Default)]
struct WatchRoster {
    checked: Option<Instant>,
    proof: Cache,
}

/// Keeps the proof input and its verified projection together.
#[derive(Clone)]
pub(super) struct Basis {
    source: Authority,
    chain: VerifiedChain,
}

impl Basis {
    pub(super) fn verify(anchor: &Anchor, stream: StreamId, source: Authority) -> Result<Self> {
        let chain =
            verify_authority(anchor, stream, &source).map_err(|_| JournalError::Corrupted)?;
        Ok(Self { source, chain })
    }

    pub(super) fn source(&self) -> &Authority {
        &self.source
    }

    pub(super) fn chain(&self) -> &VerifiedChain {
        &self.chain
    }

    pub(super) fn keepers(&self) -> Vec<KeeperId> {
        self.chain
            .ensemble()
            .iter()
            .map(|(member, _)| member.keeper)
            .collect()
    }
}

/// A located proof can race a newer one. Advance the link and roster bounds independently.
#[derive(Default)]
pub(super) struct Cache(Mutex<Option<Arc<Basis>>>);

impl Cache {
    pub(super) fn get(&self) -> Option<Arc<Basis>> {
        self.0.lock().clone()
    }

    pub(super) fn install(&self, anchor: &Anchor, mut basis: Basis) -> Result<Arc<Basis>> {
        let mut current = self.0.lock();
        if let Some(previous) = current.as_ref() {
            if previous.source.genesis != basis.source.genesis
                || !common_links(&previous.source.links, &basis.source.links)
                || !common_links(&previous.source.journal.links, &basis.source.journal.links)
                || !previous
                    .source
                    .journal
                    .roster_records
                    .iter()
                    .zip(&basis.source.journal.roster_records)
                    .all(|(old, new)| old == new)
            {
                return Err(JournalError::Corrupted);
            }
            let link_advanced = basis.chain.link() > previous.chain.link();
            let roster_advanced = basis.chain.roster_end() > previous.chain.roster_end();
            if !link_advanced && !roster_advanced {
                return Ok(previous.clone());
            }
            let keep_previous_links = previous.chain.link() > basis.chain.link();
            let keep_previous_roster = previous.chain.roster_end() > basis.chain.roster_end();
            if keep_previous_links || keep_previous_roster {
                let stream = basis.chain.stream();
                let mut source = basis.source;
                if keep_previous_links {
                    source.links.clone_from(&previous.source.links);
                }
                if keep_previous_roster {
                    source.journal.clone_from(&previous.source.journal);
                }
                if stream == anchor.stream() {
                    source.journal.links.clone_from(&source.links);
                }
                // A proof can carry a newer roster or stream tip by itself.
                // Authenticate the combined basis before using it for placement.
                basis = Basis::verify(anchor, stream, source)?;
            }
        }
        let basis = Arc::new(basis);
        *current = Some(basis.clone());
        Ok(basis)
    }
}

fn common_links(left: &[CertifiedLink], right: &[CertifiedLink]) -> bool {
    left.iter()
        .zip(right)
        .all(|(old, new)| old.link == new.link)
}
