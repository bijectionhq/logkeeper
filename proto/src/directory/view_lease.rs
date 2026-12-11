//! Incarnation-bound leases for the signed Logkeeper pool directory.

use bytes::Bytes;
use logkeeper_contract::{
    IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId, PoolId, Scope, SignKind,
    SourceIncarnation,
};

use crate::directory::view::directory_prefix;
use crate::objects::{Condition, Objects, RegisterError, Tag};

const MAGIC: &[u8] = b"LKLEASE1";

/// The source identity and clock bound established by a successful hint
/// renewal. Its local store generation binds renewals to retained WAL state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeeperLease {
    pub member: SourceIncarnation,
    pub store_generation: u128,
    pub renewed_ms: u64,
    pub ttl_ms: u64,
    pub drift_ms: u64,
    pub address: String,
}

impl KeeperLease {
    pub fn deadline_ms(&self) -> u64 {
        self.renewed_ms.saturating_add(self.ttl_ms)
    }

    /// First wall time at which absence may fence this incarnation.
    pub fn removal_ms(&self) -> u64 {
        self.deadline_ms()
            .saturating_add(self.drift_ms)
            .saturating_add(self.ttl_ms.saturating_mul(3))
    }

    pub fn assigns_at(&self, now_ms: u64) -> bool {
        now_ms.saturating_add(self.drift_ms) < self.deadline_ms()
    }

    fn valid(&self) -> bool {
        self.member.incarnation != 0
            && self.store_generation != 0
            && self.ttl_ms > self.drift_ms
            && !self.address.is_empty()
            && self.address.len() <= usize::from(u16::MAX)
    }
}

struct StoredLease {
    lease: KeeperLease,
    signature: IdentitySignature,
    fenced: Option<u64>,
    drain: Option<IdentitySignature>,
}

/// CAS records indexed by keeper and incarnation. Fencing and renewal compete
/// on the same tag. The original source signature survives a successful fence.
pub struct LeaseDirectory {
    scope: Scope,
    prefix: String,
}

impl LeaseDirectory {
    pub fn new(scope: Scope) -> Self {
        let prefix = directory_prefix(&scope);
        Self { scope, prefix }
    }

    /// Publish an initial lease or renew the exact incarnation and data store.
    /// A delayed renewal can neither replace a newer one nor reopen a fence.
    pub async fn renew(
        &self,
        objects: &dyn Objects,
        signer: &dyn IdentitySigner,
        verifier: &dyn IdentityVerifier,
        lease: KeeperLease,
    ) -> Result<(), RegisterError> {
        if self.scope.pool.is_reserved()
            || !lease.valid()
            || KeeperId(signer.node().0) != lease.member.keeper
        {
            return Err(invalid("invalid lease renewal"));
        }
        let known = self.load(objects, verifier, lease.member).await?;
        let condition = match known {
            None => Condition::Absent,
            Some((known, tag)) => {
                let before = known.lease;
                if known.fenced.is_some()
                    || before.store_generation != lease.store_generation
                    || before.ttl_ms != lease.ttl_ms
                    || before.drift_ms != lease.drift_ms
                    || before.renewed_ms > lease.renewed_ms
                    || lease.renewed_ms >= before.removal_ms()
                {
                    return Err(RegisterError::Lost);
                }
                if before == lease {
                    return Ok(());
                }
                if before.renewed_ms == lease.renewed_ms {
                    return Err(RegisterError::Lost);
                }
                Condition::Matches(tag)
            }
        };
        let signature = signer
            .sign(SignKind::View, &payload(&self.scope, &lease))
            .map_err(|error| invalid(&error.to_string()))?;
        let record = StoredLease {
            lease,
            signature,
            fenced: None,
            drain: None,
        };
        if !record.verifies(&self.scope, verifier) {
            return Err(invalid("untrusted lease signer"));
        }
        self.save(objects, record, condition).await
    }

    /// Returns the last authenticated renewal, with its irreversible fence
    /// time when set. Missing or invalid objects never constitute absence proof.
    pub async fn read(
        &self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        member: SourceIncarnation,
    ) -> Result<Option<(KeeperLease, Option<u64>)>, RegisterError> {
        Ok(self
            .load(objects, verifier, member)
            .await?
            .map(|(record, _)| (record.lease, record.fenced)))
    }

    /// Fence the lease only after deadline, drift and three TTLs have elapsed.
    /// Renewal winning the CAS defeats this attempt.
    pub async fn fence_expired(
        &self,
        objects: &dyn Objects,
        verifier: &dyn IdentityVerifier,
        member: SourceIncarnation,
        now_ms: u64,
    ) -> Result<bool, RegisterError> {
        let Some((mut record, tag)) = self.load(objects, verifier, member).await? else {
            return Ok(false);
        };
        if record.fenced.is_some() {
            return Ok(true);
        }
        if now_ms < record.lease.removal_ms() {
            return Ok(false);
        }
        record.fenced = Some(now_ms);
        match self.save(objects, record, Condition::Matches(tag)).await {
            Ok(()) => Ok(true),
            Err(RegisterError::Lost) => Ok(false),
            Err(error) => Err(error),
        }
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
                &drain_payload(&self.scope, &record.lease, now_ms),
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
        let mut bytes = payload(&self.scope, &record.lease);
        record.signature.put(&mut bytes);
        if let Some(at) = record.fenced {
            bytes.extend_from_slice(&at.to_be_bytes());
            if let Some(drain) = record.drain {
                drain.put(&mut bytes);
            }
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
            && verifier.verify_node(
                logkeeper_contract::NodeId(self.lease.member.keeper.0),
                &scope.cell,
                &reserved,
                self.lease.renewed_ms,
                SignKind::View,
                &payload(scope, &self.lease),
                &self.signature,
            )
            && self.fenced.is_none_or(|at| match &self.drain {
                None => at >= self.lease.removal_ms(),
                Some(drain) => {
                    at >= self.lease.renewed_ms
                        && verifier.verify_node(
                            logkeeper_contract::NodeId(self.lease.member.keeper.0),
                            &scope.cell,
                            &reserved,
                            at,
                            SignKind::View,
                            &drain_payload(scope, &self.lease, at),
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

fn payload(scope: &Scope, lease: &KeeperLease) -> Vec<u8> {
    let mut bytes = prefix(scope, lease.member);
    bytes.extend_from_slice(&lease.store_generation.to_be_bytes());
    for n in [lease.renewed_ms, lease.ttl_ms, lease.drift_ms] {
        bytes.extend_from_slice(&n.to_be_bytes());
    }
    bytes.extend_from_slice(&(lease.address.len() as u16).to_be_bytes());
    bytes.extend_from_slice(lease.address.as_bytes());
    bytes
}

fn drain_payload(scope: &Scope, lease: &KeeperLease, at: u64) -> Vec<u8> {
    let mut bytes = payload(scope, lease);
    bytes.extend_from_slice(&at.to_be_bytes());
    bytes
}

fn decode(scope: &Scope, member: SourceIncarnation, bytes: &[u8]) -> Option<StoredLease> {
    let bytes = bytes.strip_prefix(prefix(scope, member).as_slice())?;
    let (fixed, body) = bytes.split_at_checked(42)?;
    let len = u16::from_be_bytes(fixed[40..42].try_into().ok()?) as usize;
    let (address, body) = body.split_at_checked(len)?;
    let (signature, tail) = IdentitySignature::take(body)?;
    let lease = KeeperLease {
        member,
        store_generation: u128::from_be_bytes(fixed[..16].try_into().ok()?),
        renewed_ms: u64::from_be_bytes(fixed[16..24].try_into().ok()?),
        ttl_ms: u64::from_be_bytes(fixed[24..32].try_into().ok()?),
        drift_ms: u64::from_be_bytes(fixed[32..40].try_into().ok()?),
        address: std::str::from_utf8(address).ok()?.to_owned(),
    };
    let (fenced, drain) = if tail.is_empty() {
        (None, None)
    } else {
        let (at, proof) = tail.split_at_checked(8)?;
        let drain = if proof.is_empty() {
            None
        } else {
            let (drain, extra) = IdentitySignature::take(proof)?;
            if !extra.is_empty() {
                return None;
            }
            Some(drain)
        };
        (Some(u64::from_be_bytes(at.try_into().ok()?)), drain)
    };
    Some(StoredLease {
        lease,
        signature,
        fenced,
        drain,
    })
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
