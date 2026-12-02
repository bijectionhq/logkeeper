//! Certificate assembly and the piggyback (`writer-driven-endgame.md`, section 4.4).
//!
//! Keepers sign their committed head once per WAL round, and every reply to
//! `Seal`, `Sync` and `Append` carries the keeper's share of each statement
//! of its stream. Shares over one identical head statement from a majority
//! form a certificate. The newest certificate rides on the next request to
//! each keeper, at most once per `certify_interval`, and a lane that goes
//! idle sends one trailing empty `Append` to deliver it. So certificates
//! cost no request of their own.

use std::{collections::HashMap, time::Duration};

use journal_contract::{BoxFuture, Identity, StreamId};
use journal_history::{
    CERTIFICATE_SIGNERS, Certificate, CertifiedLink, Digest, Link, LinkIndex, Share, Statement,
    TreeHead,
};
use parking_lot::Mutex;
use tokio::time::Instant;

use crate::stream::wire::{Certified, KeeperId, Reply, Request, Transport, TransportError};

/// How often a stream's newest certificate rides on requests to one keeper.
pub(super) const CERTIFY_INTERVAL: Duration = Duration::from_millis(10);

/// The shortest pause between trailing appends to one keeper.
const MIN_PAUSE: Duration = Duration::from_millis(1);

/// Head statements gathered at once per stream. Older ones are superseded.
const GATHERING: usize = 8;

/// One stream's certificates.
#[derive(Default)]
struct Certify {
    /// Shares of head statements newer than `head`, by statement.
    gathering: Vec<(TreeHead, Vec<Share>)>,
    /// The newest certified head.
    head: Option<Certificate>,
    /// The newest head each keeper acknowledged receiving, and when it was sent.
    sent: HashMap<KeeperId, (TreeHead, Instant)>,
    /// When the writer last sent each keeper a request for this stream.
    requested: HashMap<KeeperId, Instant>,
    /// Links this writer appended, with the shares gathered for their commit.
    proposed: Vec<(Link, Vec<Share>)>,
    /// Links whose commit a majority certified, in index order.
    links: Vec<CertifiedLink>,
    /// The newest certified link each keeper acknowledged receiving.
    sent_links: HashMap<KeeperId, LinkIndex>,
}

fn newer(head: &TreeHead, than: &TreeHead) -> bool {
    (head.size, head.link) > (than.size, than.link)
}

fn head_of(certificate: &Certificate) -> &TreeHead {
    certificate
        .statement
        .head()
        .expect("a stream's certificate covers a head")
}

impl Certify {
    fn gather(&mut self, keeper: KeeperId, shares: &[Certificate]) {
        for signed in shares {
            let Some(share) = signed.shares.iter().find(|share| share.keeper == keeper) else {
                continue;
            };
            let head = match &signed.statement {
                Statement::Head(head) => head,
                Statement::Link(digest) => {
                    self.gather_link(keeper, *digest, share);
                    continue;
                }
                Statement::Admission { .. } => continue,
            };
            if self
                .head
                .as_ref()
                .is_some_and(|current| !newer(head, head_of(current)))
            {
                continue;
            }
            let index = match self.gathering.iter().position(|(seen, _)| seen == head) {
                Some(index) => index,
                None => {
                    if self.gathering.len() == GATHERING {
                        self.gathering.remove(0);
                    }
                    self.gathering.push((*head, Vec::new()));
                    self.gathering.len() - 1
                }
            };
            let gathered = &mut self.gathering[index].1;
            if !gathered.iter().any(|seen| seen.keeper == keeper) {
                gathered.push(share.clone());
            }
            if gathered.len() >= CERTIFICATE_SIGNERS {
                let (head, shares) = self.gathering.remove(index);
                self.gathering.retain(|(seen, _)| newer(seen, &head));
                self.head = Some(Certificate {
                    statement: Statement::Head(head),
                    shares,
                });
            }
        }
    }

    /// A share of a link this writer proposed. Two distinct members certify it.
    fn gather_link(&mut self, keeper: KeeperId, digest: Digest, share: &Share) {
        let Some(index) = self
            .proposed
            .iter()
            .position(|(link, _)| link.digest() == digest)
        else {
            return;
        };
        let shares = &mut self.proposed[index].1;
        if !shares.iter().any(|seen| seen.keeper == keeper) {
            shares.push(share.clone());
        }
        if shares.len() >= CERTIFICATE_SIGNERS {
            let (link, shares) = self.proposed.remove(index);
            let at = self
                .links
                .partition_point(|held| held.link.index < link.index);
            self.links.insert(at, CertifiedLink { link, shares });
        }
    }

    /// The certified links `keeper` has not acknowledged.
    fn unsent_links(&self, keeper: KeeperId) -> Vec<CertifiedLink> {
        let sent = self.sent_links.get(&keeper).copied().unwrap_or_default();
        self.links
            .iter()
            .filter(|link| link.link.index > sent)
            .cloned()
            .collect()
    }

    /// When the newest certificate is due at `keeper`, if it has not received
    /// it. A newly certified link is due at once.
    fn due(&self, keeper: KeeperId, interval: Duration) -> Option<Option<Instant>> {
        let head = head_of(self.head.as_ref()?);
        if !self.unsent_links(keeper).is_empty() {
            return Some(None);
        }
        match self.sent.get(&keeper) {
            Some((sent, _)) if !newer(head, sent) => None,
            Some((_, at)) => Some(Some(*at + interval)),
            None => Some(None),
        }
    }

    /// When an idle lane to `keeper` sends the newest certificate in a
    /// trailing empty append: one interval after both its last request and
    /// its last delivery.
    fn idle(&self, keeper: KeeperId, interval: Duration, now: Instant) -> Option<Instant> {
        self.due(keeper, interval)?;
        let last = [
            self.sent.get(&keeper).map(|(_, at)| *at),
            self.requested.get(&keeper).copied(),
        ]
        .into_iter()
        .flatten()
        .max();
        // Even with no interval, a lost trailing reply is not resent at once.
        Some(last.map_or(now, |last| last + interval.max(MIN_PAUSE)))
    }

    fn attach(&self, keeper: KeeperId, interval: Duration, now: Instant) -> Option<Certified> {
        let due = self.due(keeper, interval)?;
        if due.is_some_and(|due| now < due) {
            return None;
        }
        Some(Certified {
            head: self.head.clone()?,
            links: self.unsent_links(keeper),
        })
    }
}

/// The writer's transport. It piggybacks each stream's newest certificate on
/// `Seal`, `Sync` and `Append`, and gathers the shares their replies carry.
pub(super) struct Certifying {
    transport: std::sync::Arc<dyn Transport>,
    interval: Duration,
    streams: Mutex<HashMap<StreamId, Certify>>,
}

impl Certifying {
    pub(super) fn new(transport: std::sync::Arc<dyn Transport>, interval: Duration) -> Self {
        Self {
            transport,
            interval,
            streams: Mutex::default(),
        }
    }

    pub(super) fn inner(&self) -> &std::sync::Arc<dyn Transport> {
        &self.transport
    }

    pub(super) fn interval(&self) -> Duration {
        self.interval
    }

    /// The newest certified head of `stream`.
    pub(super) fn head(&self, stream: StreamId) -> Option<Certificate> {
        self.streams.lock().get(&stream)?.head.clone()
    }

    /// When an idle lane should send `keeper` `stream`'s newest certificate:
    /// `None` when the keeper already holds it.
    pub(super) fn idle(&self, stream: StreamId, keeper: KeeperId) -> Option<Instant> {
        self.streams
            .lock()
            .get(&stream)?
            .idle(keeper, self.interval, Instant::now())
    }

    pub(super) fn final_certificate(&self, stream: StreamId, keeper: KeeperId) -> Option<Certified> {
        self.streams.lock().get(&stream)?.attach(keeper, Duration::ZERO, Instant::now())
    }

    /// A link this writer appends: replies' shares over its commit certify it.
    pub(super) fn propose(&self, stream: StreamId, link: Link) {
        let mut streams = self.streams.lock();
        let certify = streams.entry(stream).or_default();
        if !certify.proposed.iter().any(|(held, _)| *held == link) {
            certify.proposed.push((link, Vec::new()));
        }
    }

    /// The links of `stream` this writer appended and certified.
    pub(super) fn certified_links(&self, stream: StreamId) -> Vec<CertifiedLink> {
        self.streams
            .lock()
            .get(&stream)
            .map(|certify| certify.links.clone())
            .unwrap_or_default()
    }

    pub(super) fn forget(&self, stream: StreamId) {
        self.streams.lock().remove(&stream);
    }
}

impl Transport for Certifying {
    fn identity(&self) -> &Identity {
        self.transport.identity()
    }

    fn read_order(&self, ensemble: [KeeperId; 3]) -> [KeeperId; 3] {
        self.transport.read_order(ensemble)
    }

    fn call(
        &self,
        keeper: KeeperId,
        mut request: Request,
    ) -> BoxFuture<'_, Result<Reply, TransportError>> {
        Box::pin(async move {
            let attached = match &mut request {
                Request::Seal { stream, certified, .. }
                | Request::Prepare { stream, certified, .. }
                | Request::Sync {
                    stream, certified, ..
                }
                | Request::Append {
                    stream, certified, ..
                } if certified.is_none() => {
                    let mut streams = self.streams.lock();
                    let certify = streams.entry(*stream).or_default();
                    certify.requested.insert(keeper, Instant::now());
                    *certified = certify.attach(keeper, self.interval, Instant::now());
                    certified.as_ref().map(|certified| {
                        let links = certified.links.last().map(|link| link.link.index);
                        (*stream, *certified_head(certified), links)
                    })
                }
                _ => None,
            };
            let stream = match &request {
                Request::Seal { stream, .. }
                | Request::Prepare { stream, .. }
                | Request::Sync { stream, .. }
                | Request::Append { stream, .. } => Some(*stream),
                _ => None,
            };
            let sent = Instant::now();
            let reply = self.transport.call(keeper, request).await;
            if let (Some(stream), Ok(reply)) = (stream, &reply) {
                let shares = match reply {
                    Reply::Sealed { shares, .. }
                    | Reply::Synced { shares, .. }
                    | Reply::Appended { shares, .. } => Some(shares),
                    _ => None,
                };
                let mut streams = self.streams.lock();
                if let Some((stream, head, links)) = attached.filter(|_| shares.is_some()) {
                    let certify = streams.entry(stream).or_default();
                    let seen = certify.sent.get(&keeper).map(|(seen, _)| *seen);
                    if seen.is_none_or(|seen| newer(&head, &seen)) {
                        certify.sent.insert(keeper, (head, sent));
                    }
                    if let Some(index) = links {
                        let held = certify.sent_links.entry(keeper).or_default();
                        *held = (*held).max(index);
                    }
                }
                if let Some(shares) = shares.filter(|shares| !shares.is_empty()) {
                    streams.entry(stream).or_default().gather(keeper, shares);
                }
            }
            reply
        })
    }
}

fn certified_head(certified: &Certified) -> &TreeHead {
    head_of(&certified.head)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(size: u64) -> TreeHead {
        TreeHead {
            stream: StreamId(7),
            size,
            root: [size as u8; 32],
            link: LinkIndex(0),
            digest: [0; 32],
        }
    }

    fn share(keeper: u128, size: u64) -> Certificate {
        Certificate {
            statement: Statement::Head(head(size)),
            shares: vec![Share {
                keeper: KeeperId(keeper),
                round_size: 1,
                index: 0,
                path: Vec::new(),
                signature: [keeper as u8; 64],
            }],
        }
    }

    #[test]
    fn a_certificate_needs_two_distinct_keepers_over_one_statement() {
        let mut certify = Certify::default();
        certify.gather(KeeperId(1), &[share(1, 2)]);
        certify.gather(KeeperId(1), &[share(1, 2)]);
        certify.gather(KeeperId(2), &[share(2, 3)]);
        assert!(certify.head.is_none());
        // A share is credited only to the keeper that answered.
        certify.gather(KeeperId(3), &[share(2, 2)]);
        assert!(certify.head.is_none());
        certify.gather(KeeperId(3), &[share(3, 3)]);
        assert_eq!(certify.head.as_ref().map(head_of), Some(&head(3)));
        // An older statement never replaces a newer certificate.
        certify.gather(KeeperId(2), &[share(2, 2)]);
        assert_eq!(certify.head.as_ref().map(head_of), Some(&head(3)));
        assert!(certify.gathering.is_empty());
    }

    #[test]
    fn the_piggyback_is_rate_limited_per_keeper() {
        let mut certify = Certify::default();
        let interval = Duration::from_millis(10);
        let now = Instant::now();
        assert!(certify.attach(KeeperId(1), interval, now).is_none());
        certify.gather(KeeperId(1), &[share(1, 1)]);
        certify.gather(KeeperId(2), &[share(2, 1)]);
        assert!(certify.attach(KeeperId(1), interval, now).is_some());
        certify.sent.insert(KeeperId(1), (head(1), now));
        assert!(certify.attach(KeeperId(1), interval, now).is_none());
        assert_eq!(certify.due(KeeperId(1), interval), None);
        certify.gather(KeeperId(1), &[share(1, 2)]);
        certify.gather(KeeperId(2), &[share(2, 2)]);
        assert_eq!(
            certify.due(KeeperId(1), interval),
            Some(Some(now + interval))
        );
        assert!(certify.attach(KeeperId(1), interval, now).is_none());
        assert!(
            certify
                .attach(KeeperId(1), interval, now + interval)
                .is_some()
        );
        assert!(certify.attach(KeeperId(2), interval, now).is_some());
    }
}

/// Adds certificates selected by the history reader to the writer's existing
/// Accepts. The kernel request and its reply retain their protocol meaning.
pub(crate) mod authenticated {
    use std::{collections::HashMap, sync::Arc};

    use journal_contract::BoxFuture;
    use journal_history::{KeeperId, StreamId, kernel::IdentityId};
    use parking_lot::Mutex;

    use crate::stream::kwire::{Certified, KRequest, Reply, Request, Transport, TransportError};

    pub(crate) struct Certifying {
        transport: Arc<dyn Transport>,
        latest: Mutex<HashMap<StreamId, Certified>>,
    }

    impl Certifying {
        pub(crate) fn new(transport: Arc<dyn Transport>) -> Self {
            Self {
                transport,
                latest: Mutex::default(),
            }
        }

        /// The caller has verified the head and all supplied links against the
        /// anchor. Keep the highest verified cut even if replies reorder.
        pub(crate) fn remember(&self, certified: Certified) {
            let head = certified.head.statement;
            let mut latest = self.latest.lock();
            if latest.get(&head.stream).is_none_or(|stored| {
                let old = stored.head.statement;
                head.size >= old.size
                    && head.link >= old.link
                    && (head.size > old.size
                        || head.link > old.link
                        || certified.links.len() > stored.links.len())
            }) {
                latest.insert(head.stream, certified);
            }
        }
    }

    impl Transport for Certifying {
        fn identity_id(&self) -> IdentityId {
            self.transport.identity_id()
        }

        fn call(
            &self,
            keeper: KeeperId,
            mut request: Request,
        ) -> BoxFuture<'_, Result<Reply, TransportError>> {
            if let Request::Kernel {
                stream,
                kernel,
                certified,
            } = &mut request
                && matches!(kernel, KRequest::Accept { entries, .. } if entries.is_empty())
                && certified.is_none()
            {
                let proof = self.latest.lock().get(stream).cloned();
                // Check the logical body. Large attachments can use network
                // continuation frames without splitting the kernel operation.
                *certified = proof.filter(|proof| {
                    crate::stream::kwire::codec::encode_wal_request(*stream, kernel, Some(proof))
                        .is_ok()
                });
            }
            self.transport.call(keeper, request)
        }
    }
}
