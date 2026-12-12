//! The cell advertisement and the CAS that closes a keeper's liveness window.

use bytes::Bytes;
use logkeeper_contract::{
    CellId, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId, NodeId, PoolId, SignKind,
};

use crate::{Condition, KeeperHint, Objects, RegisterError, Tag, hint_object_key};

const FORMAT: &[u8] = b"LK-PRESENCE\0";

/// The signed address and liveness of one keeper store. Closing an expired
/// session and renewing it compete on the same object tag.
pub struct KeeperPresence {
    pub(crate) hint: KeeperHint,
    pub(crate) session: u128,
    pub(crate) store_generation: u128,
    pub(crate) renewed_ms: u64,
    pub(crate) drift_ms: u64,
    pub(crate) fenced_at: Option<u64>,
    signature: IdentitySignature,
}

impl KeeperPresence {
    pub fn hint(&self) -> &KeeperHint {
        &self.hint
    }

    pub(crate) fn ttl_ms(&self) -> u64 {
        self.hint.expires_at_ms.saturating_sub(self.renewed_ms)
    }

    fn removal_ms(&self) -> u64 {
        self.hint
            .expires_at_ms
            .saturating_add(self.drift_ms)
            .saturating_add(self.ttl_ms().saturating_mul(3))
    }

    pub fn assigns_at(&self, now_ms: u64) -> bool {
        self.fenced_at.is_none()
            && now_ms >= self.renewed_ms
            && now_ms.saturating_add(self.drift_ms) < self.hint.expires_at_ms
    }

    /// The placement reader uses the hint as a candidate. TLS still
    /// authenticates the keeper that serves the selected address.
    pub fn placement_hint(cell: &CellId, bytes: &[u8]) -> Option<KeeperHint> {
        let presence = Self::decode(cell, bytes)?;
        presence.fenced_at.is_none().then_some(presence.hint)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn publish(
        objects: &dyn Objects,
        cell: &CellId,
        hint: KeeperHint,
        fresh_session: u128,
        store_generation: u128,
        now_ms: u64,
        drift_ms: u64,
        signer: &dyn IdentitySigner,
        verifier: &dyn IdentityVerifier,
    ) -> Result<Self, RegisterError> {
        if fresh_session == 0
            || store_generation == 0
            || signer.node() != NodeId(hint.keeper.0)
            || hint.expires_at_ms.saturating_sub(now_ms) <= drift_ms
        {
            return Err(invalid("invalid keeper advertisement"));
        }
        let key = hint_object_key(cell.as_str(), hint.keeper);
        let mut session = fresh_session;
        let condition = match Self::load(objects, cell, hint.keeper, &key, verifier).await? {
            None => Condition::Absent,
            Some((prior, tag)) => {
                if prior.fenced_at.is_some() {
                    if session == prior.session {
                        return Err(RegisterError::Lost);
                    }
                    // Replay needs the old fence before this name can point
                    // at another session. The archive is immutable.
                    let archive = Self::archive_key(&key, prior.session);
                    Self::save(objects, &archive, prior.bytes(cell)?, Condition::Absent)
                        .await
                        .or_else(|error| {
                            if error == RegisterError::Lost {
                                Ok(())
                            } else {
                                Err(error)
                            }
                        })?;
                    let archived = Self::load(objects, cell, hint.keeper, &archive, verifier)
                        .await?
                        .ok_or(RegisterError::Busy)?
                        .0;
                    if archived.bytes(cell)? != prior.bytes(cell)? {
                        return Err(invalid("keeper presence archive changed"));
                    }
                } else if now_ms >= prior.removal_ms() {
                    Self::fence(objects, cell, &key, prior, tag, now_ms).await?;
                    return Err(RegisterError::Busy);
                } else {
                    if prior.store_generation != store_generation
                        || prior.ttl_ms() != hint.expires_at_ms.saturating_sub(now_ms)
                        || prior.drift_ms != drift_ms
                        || prior.renewed_ms > now_ms
                    {
                        return Err(RegisterError::Lost);
                    }
                    if prior.renewed_ms == now_ms {
                        return if prior.hint == hint {
                            Ok(prior)
                        } else {
                            Err(RegisterError::Lost)
                        };
                    }
                    session = prior.session;
                }
                Condition::Matches(tag)
            }
        };
        if session == fresh_session
            && objects
                .get(&Self::archive_key(&key, session))
                .await?
                .is_some()
        {
            return Err(RegisterError::Lost);
        }
        let payload = Self::payload(cell, &hint, session, store_generation, now_ms, drift_ms)?;
        let signature = signer
            .sign(SignKind::View, &payload)
            .map_err(|error| invalid(&error.to_string()))?;
        let presence = Self {
            hint,
            session,
            store_generation,
            renewed_ms: now_ms,
            drift_ms,
            fenced_at: None,
            signature,
        };
        if !presence.verifies(cell, verifier) {
            return Err(invalid("untrusted keeper advertisement"));
        }
        Self::save(objects, &key, presence.bytes(cell)?, condition).await?;
        Ok(presence)
    }

    pub async fn read(
        objects: &dyn Objects,
        cell: &CellId,
        keeper: KeeperId,
        verifier: &dyn IdentityVerifier,
    ) -> Result<Option<Self>, RegisterError> {
        let key = hint_object_key(cell.as_str(), keeper);
        Ok(Self::load(objects, cell, keeper, &key, verifier)
            .await?
            .map(|(record, _)| record))
    }

    pub(super) async fn session(
        objects: &dyn Objects,
        cell: &CellId,
        keeper: KeeperId,
        session: u128,
        verifier: &dyn IdentityVerifier,
    ) -> Result<Self, RegisterError> {
        let key = hint_object_key(cell.as_str(), keeper);
        if let Some((current, _)) = Self::load(objects, cell, keeper, &key, verifier).await?
            && current.session == session
        {
            return Ok(current);
        }
        let archive = Self::archive_key(&key, session);
        Self::load(objects, cell, keeper, &archive, verifier)
            .await?
            .map(|(archived, _)| archived)
            .filter(|archived| archived.session == session && archived.fenced_at.is_some())
            .ok_or_else(|| invalid("missing keeper presence history"))
    }

    pub(super) async fn fence_expired(
        objects: &dyn Objects,
        cell: &CellId,
        keeper: KeeperId,
        session: u128,
        now_ms: u64,
        verifier: &dyn IdentityVerifier,
    ) -> Result<bool, RegisterError> {
        let key = hint_object_key(cell.as_str(), keeper);
        let Some((presence, tag)) = Self::load(objects, cell, keeper, &key, verifier).await? else {
            return Ok(false);
        };
        if presence.session != session {
            return Ok(Self::session(objects, cell, keeper, session, verifier)
                .await?
                .fenced_at
                .is_some());
        }
        if presence.fenced_at.is_some() {
            return Ok(true);
        }
        if now_ms < presence.removal_ms() {
            return Ok(false);
        }
        match Self::fence(objects, cell, &key, presence, tag, now_ms).await {
            Ok(()) => Ok(true),
            Err(RegisterError::Lost) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn fence(
        objects: &dyn Objects,
        cell: &CellId,
        key: &str,
        mut presence: Self,
        tag: Tag,
        now_ms: u64,
    ) -> Result<(), RegisterError> {
        presence.fenced_at = Some(now_ms);
        Self::save(objects, key, presence.bytes(cell)?, Condition::Matches(tag)).await
    }

    async fn load(
        objects: &dyn Objects,
        cell: &CellId,
        keeper: KeeperId,
        key: &str,
        verifier: &dyn IdentityVerifier,
    ) -> Result<Option<(Self, Tag)>, RegisterError> {
        let Some((bytes, tag)) = objects.get(key).await? else {
            return Ok(None);
        };
        let record = Self::decode(cell, &bytes)
            .filter(|record| record.hint.keeper == keeper && record.verifies(cell, verifier))
            .ok_or_else(|| invalid("invalid keeper presence"))?;
        Ok(Some((record, tag)))
    }

    async fn save(
        objects: &dyn Objects,
        key: &str,
        bytes: Bytes,
        condition: Condition,
    ) -> Result<(), RegisterError> {
        match objects.put_if(key, bytes.clone(), condition).await {
            Ok(_) => Ok(()),
            Err(RegisterError::Ambiguous) => match objects.get(key).await? {
                Some((found, _)) if found == bytes => Ok(()),
                _ => Err(RegisterError::Ambiguous),
            },
            Err(error) => Err(error),
        }
    }

    fn archive_key(key: &str, session: u128) -> String {
        format!("{key}.fenced-{session:032x}")
    }

    fn verifies(&self, cell: &CellId, verifier: &dyn IdentityVerifier) -> bool {
        let pool = PoolId::new(PoolId::KEEPERS).expect("keeper pool");
        self.session != 0
            && self.store_generation != 0
            && self.ttl_ms() > self.drift_ms
            && self.fenced_at.is_none_or(|at| at >= self.removal_ms())
            && Self::payload(
                cell,
                &self.hint,
                self.session,
                self.store_generation,
                self.renewed_ms,
                self.drift_ms,
            )
            .is_ok_and(|bytes| {
                verifier.verify_node(
                    NodeId(self.hint.keeper.0),
                    cell,
                    &pool,
                    self.renewed_ms,
                    SignKind::View,
                    &bytes,
                    &self.signature,
                )
            })
    }

    fn prefix(cell: &CellId) -> Vec<u8> {
        let mut out = FORMAT.to_vec();
        out.push(cell.as_str().len() as u8);
        out.extend_from_slice(cell.as_str().as_bytes());
        out
    }

    fn payload(
        cell: &CellId,
        hint: &KeeperHint,
        session: u128,
        generation: u128,
        renewed: u64,
        drift: u64,
    ) -> Result<Vec<u8>, RegisterError> {
        let hint = hint
            .bytes()
            .ok_or_else(|| invalid("hint exceeds wire bounds"))?;
        let len = u32::try_from(hint.len()).map_err(|_| invalid("hint exceeds wire bounds"))?;
        let mut out = Self::prefix(cell);
        out.extend_from_slice(&session.to_be_bytes());
        out.extend_from_slice(&generation.to_be_bytes());
        out.extend_from_slice(&renewed.to_be_bytes());
        out.extend_from_slice(&drift.to_be_bytes());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&hint);
        Ok(out)
    }

    fn bytes(&self, cell: &CellId) -> Result<Bytes, RegisterError> {
        let mut out = Self::payload(
            cell,
            &self.hint,
            self.session,
            self.store_generation,
            self.renewed_ms,
            self.drift_ms,
        )?;
        self.signature.put(&mut out);
        if let Some(fenced) = self.fenced_at {
            out.extend_from_slice(&fenced.to_be_bytes());
        }
        Ok(out.into())
    }

    fn decode(cell: &CellId, bytes: &[u8]) -> Option<Self> {
        let bytes = bytes.strip_prefix(Self::prefix(cell).as_slice())?;
        let (fields, tail) = bytes.split_at_checked(52)?;
        let hint_len = u32::from_be_bytes(fields[48..].try_into().ok()?) as usize;
        let (hint, tail) = tail.split_at_checked(hint_len)?;
        let (signature, tail) = IdentitySignature::take(tail)?;
        let fenced_at = if tail.is_empty() {
            None
        } else {
            Some(u64::from_be_bytes(tail.try_into().ok()?))
        };
        Some(Self {
            hint: KeeperHint::decode(hint)?,
            session: u128::from_be_bytes(fields[..16].try_into().ok()?),
            store_generation: u128::from_be_bytes(fields[16..32].try_into().ok()?),
            renewed_ms: u64::from_be_bytes(fields[32..40].try_into().ok()?),
            drift_ms: u64::from_be_bytes(fields[40..48].try_into().ok()?),
            fenced_at,
            signature,
        })
    }
}

fn invalid(message: &str) -> RegisterError {
    RegisterError::Failed(message.to_owned())
}
