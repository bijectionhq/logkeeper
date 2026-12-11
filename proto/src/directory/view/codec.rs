use std::io;

use logkeeper_contract::{
    CellId, FeedKey, FeedKeyRange, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId,
    PoolId, Scope, SignKind, SourceIncarnation, root_digest,
};

use super::{RangeChange, RangeId, SignedView, ViewChanges, ViewDelta, ViewLink, ViewSnapshot};

const DELTA: &[u8] = b"LKVIEW03";
const HEAD: &[u8] = b"LKVHEAD3";

impl SignedView {
    pub fn sign(delta: ViewDelta, signer: &dyn IdentitySigner) -> io::Result<Self> {
        if !delta.valid() || delta.proposer != KeeperId(signer.node().0) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid view delta or signer",
            ));
        }
        let signature = signer.sign(SignKind::View, &payload(&delta))?;
        Ok(Self { delta, signature })
    }

    pub fn delta(&self) -> &ViewDelta {
        &self.delta
    }

    pub fn verify(&self, scope: &Scope, verifier: &dyn IdentityVerifier) -> bool {
        &self.delta.scope == scope
            && verifier.verify_node(
                logkeeper_contract::NodeId(self.delta.proposer.0),
                &scope.cell,
                &PoolId::new(PoolId::KEEPERS).expect("valid reserved keeper pool"),
                self.delta.signed_ms,
                SignKind::View,
                &payload(&self.delta),
                &self.signature,
            )
    }

    pub fn bytes(&self) -> Vec<u8> {
        let mut bytes = payload(&self.delta);
        self.signature.put(&mut bytes);
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (delta, remainder) = decode_delta(bytes)?;
        let (signature, tail) = IdentitySignature::take(remainder)?;
        (tail.is_empty() && delta.valid()).then_some(Self { delta, signature })
    }

    pub fn link(&self) -> ViewLink {
        ViewLink {
            epoch: self.delta.epoch,
            digest: root_digest(&self.bytes()),
        }
    }
}

fn payload(delta: &ViewDelta) -> Vec<u8> {
    let mut out = DELTA.to_vec();
    put_short(&mut out, delta.scope.cell.as_str().as_bytes());
    put_short(&mut out, delta.scope.pool.as_str().as_bytes());
    out.extend_from_slice(&delta.epoch.to_be_bytes());
    put_link(&mut out, delta.previous);
    out.extend_from_slice(&delta.proposer.0.to_be_bytes());
    out.extend_from_slice(&delta.signed_ms.to_be_bytes());
    put_members(&mut out, &delta.changes.join);
    put_members(&mut out, &delta.changes.remove);
    put_ranges(&mut out, &delta.changes.close);
    put_ranges(&mut out, &delta.changes.open);
    out.push(u8::from(delta.snapshot.is_some()));
    if let Some(snapshot) = &delta.snapshot {
        put_members(&mut out, &snapshot.members);
        put_ranges(&mut out, &snapshot.ranges);
        out.extend_from_slice(&(snapshot.transitions.len() as u64).to_be_bytes());
        for transition in &snapshot.transitions {
            out.extend_from_slice(&transition.view.to_be_bytes());
            put_ranges(&mut out, &transition.before);
            put_ranges(&mut out, &transition.after);
        }
    }
    out
}

fn decode_delta(bytes: &[u8]) -> Option<(ViewDelta, &[u8])> {
    let mut input = ViewReader(bytes.strip_prefix(DELTA)?);
    let cell = CellId::new(std::str::from_utf8(input.short()?).ok()?)?;
    let pool = PoolId::new(std::str::from_utf8(input.short()?).ok()?)?;
    let delta = ViewDelta {
        scope: Scope { cell, pool },
        epoch: input.u64()?,
        previous: input.link()?,
        proposer: KeeperId(u128::from_be_bytes(input.number()?)),
        signed_ms: input.u64()?,
        changes: ViewChanges {
            join: input.members()?,
            remove: input.members()?,
            close: input.ranges()?,
            open: input.ranges()?,
        },
        snapshot: if input.flag()? {
            Some(ViewSnapshot {
                members: input.members()?,
                ranges: input.ranges()?,
                transitions: input.transitions()?,
            })
        } else {
            None
        },
    };
    Some((delta, input.0))
}

pub(crate) fn encode_head(tip: ViewLink, snapshot: ViewLink) -> Vec<u8> {
    let mut out = HEAD.to_vec();
    put_link(&mut out, tip);
    put_link(&mut out, snapshot);
    out
}

pub(crate) fn decode_head(bytes: &[u8]) -> Option<(ViewLink, ViewLink)> {
    let mut input = ViewReader(bytes.strip_prefix(HEAD)?);
    let tip = input.link()?;
    let snapshot = input.link()?;
    (input.0.is_empty()
        && tip.epoch != 0
        && tip.digest != [0; 32]
        && snapshot.epoch == tip.epoch - tip.epoch % super::SNAPSHOT_INTERVAL
        && (snapshot.epoch == 0) == (snapshot.digest == [0; 32])
        && (snapshot.epoch != tip.epoch || snapshot == tip))
        .then_some((tip, snapshot))
}

fn put_link(out: &mut Vec<u8>, link: ViewLink) {
    out.extend_from_slice(&link.epoch.to_be_bytes());
    out.extend_from_slice(&link.digest);
}

fn put_short(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(u8::try_from(bytes.len()).expect("bounded scope or feed key"));
    out.extend_from_slice(bytes);
}

fn put_members(out: &mut Vec<u8>, members: &[SourceIncarnation]) {
    out.extend_from_slice(&(members.len() as u64).to_be_bytes());
    for member in members {
        out.extend_from_slice(&member.keeper.0.to_be_bytes());
        out.extend_from_slice(&member.incarnation.to_be_bytes());
    }
}

fn put_ranges(out: &mut Vec<u8>, ranges: &[RangeId]) {
    out.extend_from_slice(&(ranges.len() as u64).to_be_bytes());
    for range in ranges {
        put_short(out, range.bounds.start.as_bytes());
        out.push(u8::from(range.bounds.end.is_some()));
        if let Some(end) = &range.bounds.end {
            put_short(out, end.as_bytes());
        }
        out.extend_from_slice(&range.birth.to_be_bytes());
    }
}

struct ViewReader<'a>(&'a [u8]);

impl<'a> ViewReader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, tail) = self.0.split_at_checked(len)?;
        self.0 = tail;
        Some(head)
    }
    fn number<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.number()?))
    }
    fn flag(&mut self) -> Option<bool> {
        match self.number()? {
            [0] => Some(false),
            [1] => Some(true),
            _ => None,
        }
    }
    fn short(&mut self) -> Option<&'a [u8]> {
        let [len] = self.number()?;
        self.take(usize::from(len))
    }
    fn link(&mut self) -> Option<ViewLink> {
        Some(ViewLink {
            epoch: self.u64()?,
            digest: self.number()?,
        })
    }
    fn members(&mut self) -> Option<Vec<SourceIncarnation>> {
        let count = self.u64()?;
        if count > (self.0.len() / 32) as u64 {
            return None;
        }
        (0..count)
            .map(|_| {
                Some(SourceIncarnation {
                    keeper: KeeperId(u128::from_be_bytes(self.number()?)),
                    incarnation: u128::from_be_bytes(self.number()?),
                })
            })
            .collect()
    }
    fn key(&mut self) -> Option<FeedKey> {
        FeedKey::new(bytes::Bytes::copy_from_slice(self.short()?))
    }
    fn transitions(&mut self) -> Option<Vec<RangeChange>> {
        let count = self.u64()?;
        if count > (self.0.len() / 46) as u64 {
            return None;
        }
        (0..count)
            .map(|_| {
                Some(RangeChange {
                    view: self.u64()?,
                    before: self.ranges()?,
                    after: self.ranges()?,
                })
            })
            .collect()
    }
    fn ranges(&mut self) -> Option<Vec<RangeId>> {
        let count = self.u64()?;
        if count > (self.0.len() / 10) as u64 {
            return None;
        }
        (0..count)
            .map(|_| {
                let start = self.key()?;
                let end = if self.flag()? {
                    Some(self.key()?)
                } else {
                    None
                };
                Some(RangeId {
                    bounds: FeedKeyRange { start, end },
                    birth: self.u64()?,
                })
            })
            .collect()
    }
}
