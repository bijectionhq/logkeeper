//! Immutable source admission and scoped drains for the signed pool directory.

use bytes::Bytes;
use logkeeper_contract::{
    IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId, PoolId, Scope, SignKind,
    SourceIncarnation,
};

use crate::directory::view::directory_prefix;
use crate::objects::{Condition, Objects, RegisterError, Tag};
use crate::KeeperPresence;

const MAGIC: &[u8] = b"LKGRANT1";

/// A store's local numbering permission. Its time bound is inherited from
/// the signed keeper presence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeeperLease {
    pub member: SourceIncarnation,
    pub store_generation: u128,
    pub renewed_ms: u64,
    pub ttl_ms: u64,
    pub drift_ms: u64,
}

impl KeeperLease {
    pub fn deadline_ms(&self) -> u64 {
        self.renewed_ms.saturating_add(self.ttl_ms)
    }

    pub fn assigns_at(&self, now_ms: u64) -> bool {
        now_ms.saturating_add(self.drift_ms) < self.deadline_ms()
    }

    fn valid(&self) -> bool {
        self.member.incarnation != 0
            && self.store_generation != 0
            && self.ttl_ms > self.drift_ms
    }
}

struct StoredLease {
    lease: KeeperLease,
    session: u128,
    signature: IdentitySignature,
    fenced: Option<u64>,
    drain: Option<IdentitySignature>,
}

/// Immutable pool admissions indexed by source incarnation. Planned drains
/// close a single admission. Unexpected expiry fences the keeper presence
/// shared by every admission in that keeper session.
pub struct LeaseDirectory {
    scope: Scope,
    prefix: String,
}

impl LeaseDirectory {
    pub fn new(scope: Scope) -> Self {
        let prefix = directory_prefix(&scope);
        Self { scope, prefix }
    }

    pub async fn admit(
        &self,
        objects: &dyn Objects,
        signer: &dyn IdentitySigner,
        verifier: &dyn IdentityVerifier,
        member: SourceIncarnation,
        presence: &KeeperPresence,
        now_ms: u64,
    ) -> Result<(), RegisterError> {
        let lease = from_presence(member, presence);
        if self.scope.pool.is_reserved()
            || !lease.valid()
            || member.keeper != presence.hint.keeper
            || KeeperId(signer.node().0) != member.keeper
            || !presence.assigns_at(now_ms)
        {
            return Err(invalid("invalid source admission"));
        }
        let session = presence.session;
        let signature = signer
            .sign(SignKind::View, &payload(&self.scope, &lease, session))
            .map_err(|error| invalid(&error.to_string()))?;
        let record = StoredLease {
            lease,
            session,
            signature,
            fenced: None,
            drain: None,
        };
        if !record.verifies(&self.scope, verifier) {
            return Err(invalid("untrusted source admission"));
        }
        self.save(objects, record, Condition::Absent).await
    }

    /// The original admission window is retained for historical view replay.
    pub async fn read(
        &self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        member: SourceIncarnation,
    ) -> Result<Option<(KeeperLease, Option<u64>)>, RegisterError> {
        let Some((record, _)) = self.load(objects, verifier, member).await? else {
            return Ok(None);
        };
        let presence = self.presence(objects, verifier, &record).await?;
        let fence = record.fenced.into_iter().chain(presence.fenced_at).min();
        Ok(Some((record.lease, fence)))
    }

    /// A source must still be admitted by the same keeper store and session.
    pub async fn current_lease(
        &self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        member: SourceIncarnation,
        presence: &KeeperPresence,
    ) -> Result<KeeperLease, RegisterError> {
        let Some((record, _)) = self.load(objects, verifier, member).await? else {
            return Err(RegisterError::Lost);
        };
        if record.fenced.is_some()
            || presence.fenced_at.is_some()
            || member.keeper != presence.hint.keeper
            || record.session != presence.session
            || record.lease.store_generation != presence.store_generation
        {
            return Err(RegisterError::Lost);
        }
        Ok(from_presence(member, presence))
    }

    /// Resolve an assignment with the same signed addresses placement
    /// publishes: every address of the keeper (IPv4 and IPv6 of a
    /// dual-stack keeper), canonical.
    pub async fn endpoints(
        &self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        member: SourceIncarnation,
    ) -> Result<Option<Vec<String>>, RegisterError> {
        let Some((record, _)) = self.load(objects, verifier, member).await? else {
            return Ok(None);
        };
        if record.fenced.is_some() {
            return Ok(None);
        }
        let presence = self.presence(objects, verifier, &record).await?;
        Ok(presence
            .fenced_at
            .is_none()
            .then_some(presence.hint.addresses))
    }

    async fn presence(
        &self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        record: &StoredLease,
    ) -> Result<KeeperPresence, RegisterError> {
        let presence = KeeperPresence::session(
            objects,
            &self.scope.cell,
            record.lease.member.keeper,
            record.session,
            verifier,
        )
        .await?;
        if presence.store_generation != record.lease.store_generation
            || presence.renewed_ms < record.lease.renewed_ms
            || presence.ttl_ms() != record.lease.ttl_ms
            || presence.drift_ms != record.lease.drift_ms
        {
            return Err(invalid(
                "source admission names a different keeper presence",
            ));
        }
        Ok(presence)
    }

    pub async fn fence_expired(
        &self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        member: SourceIncarnation,
        now_ms: u64,
    ) -> Result<bool, RegisterError> {
        let Some((record, _)) = self.load(objects, verifier, member).await? else {
            return Ok(false);
        };
        if record.fenced.is_some() {
            return Ok(true);
        }
        KeeperPresence::fence_expired(
            objects,
            &self.scope.cell,
            member.keeper,
            record.session,
            now_ms,
            verifier,
        )
        .await
    }

    /// Seal a completed drain without waiting for the absence window. The
    /// caller must have finished forwarding this incarnation's durable cut.
    pub async fn complete_drain(
        &self,
        objects: &dyn Objects,
        signer: &dyn IdentitySigner,
        verifier: &dyn IdentityVerifier,
        member: SourceIncarnation,
        now_ms: u64,
    ) -> Result<(), RegisterError> {
        if KeeperId(signer.node().0) != member.keeper {
            return Err(invalid("drain belongs to another keeper"));
        }
        let Some((mut record, tag)) = self.load(objects, verifier, member).await? else {
            return Err(invalid("draining keeper has no lease"));
        };
        if record.fenced.is_some() {
            return Ok(());
        }
        if now_ms < record.lease.renewed_ms {
            return Err(RegisterError::Busy);
        }
        let proof = signer
            .sign(
                SignKind::View,
                &drain_payload(&self.scope, &record.lease, record.session, now_ms),
            )
            .map_err(|error| invalid(&error.to_string()))?;
        record.fenced = Some(now_ms);
        record.drain = Some(proof);
        if !record.verifies(&self.scope, verifier) {
            return Err(invalid("untrusted drain signer"));
        }
        self.save(objects, record, Condition::Matches(tag)).await
    }

    async fn load(
        &self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        member: SourceIncarnation,
    ) -> Result<Option<(StoredLease, Tag)>, RegisterError> {
        let Some((bytes, tag)) = objects.get(&self.key(member)).await? else {
            return Ok(None);
        };
        let record = decode(&self.scope, member, &bytes)
            .ok_or_else(|| invalid("unsupported or invalid keeper lease format"))?;
        if !record.verifies(&self.scope, verifier) {
            return Err(invalid("keeper lease signature or scope mismatch"));
        }
        Ok(Some((record, tag)))
    }

    async fn save(
        &self,
        objects: &dyn Objects,
        record: StoredLease,
        condition: Condition,
    ) -> Result<(), RegisterError> {
        let key = self.key(record.lease.member);
        let mut bytes = payload(&self.scope, &record.lease, record.session);
        record.signature.put(&mut bytes);
        if let (Some(at), Some(drain)) = (record.fenced, record.drain) {
            bytes.extend_from_slice(&at.to_be_bytes());
            drain.put(&mut bytes);
        }
        let bytes = Bytes::from(bytes);
        match objects.put_if(&key, bytes.clone(), condition).await {
            Ok(_) => Ok(()),
            Err(RegisterError::Ambiguous) => match objects.get(&key).await? {
                Some((found, _)) if found == bytes => Ok(()),
                _ => Err(RegisterError::Ambiguous),
            },
            Err(error) => Err(error),
        }
    }

    fn key(&self, member: SourceIncarnation) -> String {
        format!(
            "{}/lease/{:032x}/{:032x}",
            self.prefix, member.keeper.0, member.incarnation
        )
    }
}

impl StoredLease {
    fn verifies(&self, scope: &Scope, verifier: &dyn IdentityVerifier) -> bool {
        let reserved = PoolId::new(PoolId::KEEPERS).expect("valid reserved keeper pool");
        self.lease.valid()
            && self.session != 0
            && verifier.verify_node(
                logkeeper_contract::NodeId(self.lease.member.keeper.0),
                &scope.cell,
                &reserved,
                self.lease.renewed_ms,
                SignKind::View,
                &payload(scope, &self.lease, self.session),
                &self.signature,
            )
            && self.fenced.is_none_or(|at| match &self.drain {
                None => false,
                Some(drain) => {
                    at >= self.lease.renewed_ms
                        && verifier.verify_node(
                            logkeeper_contract::NodeId(self.lease.member.keeper.0),
                            &scope.cell,
                            &reserved,
                            at,
                            SignKind::View,
                            &drain_payload(scope, &self.lease, self.session, at),
                            drain,
                        )
                }
            })
    }
}

fn prefix(scope: &Scope, member: SourceIncarnation) -> Vec<u8> {
    let mut bytes = MAGIC.to_vec();
    for scope_name in [scope.cell.as_str(), scope.pool.as_str()] {
        bytes.push(scope_name.len() as u8);
        bytes.extend_from_slice(scope_name.as_bytes());
    }
    bytes.extend_from_slice(&member.keeper.0.to_be_bytes());
    bytes.extend_from_slice(&member.incarnation.to_be_bytes());
    bytes
}

fn payload(scope: &Scope, lease: &KeeperLease, session: u128) -> Vec<u8> {
    let mut bytes = prefix(scope, lease.member);
    bytes.extend_from_slice(&lease.store_generation.to_be_bytes());
    for n in [lease.renewed_ms, lease.ttl_ms, lease.drift_ms] {
        bytes.extend_from_slice(&n.to_be_bytes());
    }
    bytes.extend_from_slice(&session.to_be_bytes());
    bytes
}

fn drain_payload(scope: &Scope, lease: &KeeperLease, session: u128, at: u64) -> Vec<u8> {
    let mut bytes = payload(scope, lease, session);
    bytes.extend_from_slice(&at.to_be_bytes());
    bytes
}

fn decode(scope: &Scope, member: SourceIncarnation, bytes: &[u8]) -> Option<StoredLease> {
    let bytes = bytes.strip_prefix(prefix(scope, member).as_slice())?;
    let (fixed, body) = bytes.split_at_checked(56)?;
    let (signature, tail) = IdentitySignature::take(body)?;
    let lease = KeeperLease {
        member,
        store_generation: u128::from_be_bytes(fixed[..16].try_into().ok()?),
        renewed_ms: u64::from_be_bytes(fixed[16..24].try_into().ok()?),
        ttl_ms: u64::from_be_bytes(fixed[24..32].try_into().ok()?),
        drift_ms: u64::from_be_bytes(fixed[32..40].try_into().ok()?),
    };
    let (fenced, drain) = if tail.is_empty() {
        (None, None)
    } else {
        let (at, proof) = tail.split_at_checked(8)?;
        let (drain, extra) = IdentitySignature::take(proof)?;
        if !extra.is_empty() {
            return None;
        }
        (Some(u64::from_be_bytes(at.try_into().ok()?)), Some(drain))
    };
    Some(StoredLease {
        lease,
        session: u128::from_be_bytes(fixed[40..56].try_into().ok()?),
        signature,
        fenced,
        drain,
    })
}

fn from_presence(member: SourceIncarnation, presence: &KeeperPresence) -> KeeperLease {
    KeeperLease {
        member,
        store_generation: presence.store_generation,
        renewed_ms: presence.renewed_ms,
        ttl_ms: presence.ttl_ms(),
        drift_ms: presence.drift_ms,
    }
}

fn invalid(message: &str) -> RegisterError {
    RegisterError::Failed(message.to_owned())
}

#[cfg(fuzzing)]
pub(super) fn fuzz_lease(bytes: &[u8]) {
    let scope = Scope {
        cell: logkeeper_contract::CellId::new("fuzz").expect("fixed cell"),
        pool: logkeeper_contract::PoolId::new("pool").expect("fixed pool"),
    };
    let member = SourceIncarnation {
        keeper: KeeperId(1),
        incarnation: 1,
    };
    let mut body = prefix(&scope, member);
    body.extend_from_slice(bytes);
    let _ = decode(&scope, member, &body);
}
