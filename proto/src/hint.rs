//! Keeper hints (SPEC r4 §2): the record each keeper publishes about itself
//! at `keeper/<cell>/<zone>/<ring>/<keeper>`, and the keys it is published
//! under. Nothing else lists keepers: there is no central roster.
//!
//! A hint is liveness only. The keeper side publishes it
//! (`logkeeper-server`'s advertiser); the client side lists and decodes it
//! to place new segments (`logkeeper`'s hint store and `keeper_set`). This
//! module is the format both share: pure bytes, no I/O.

use logkeeper_contract::{KeeperId, LOG_FORMAT};
use sha2::{Digest, Sha256};

/// Whether a keeper takes new segments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintState {
    Serving,
    /// Takes no new segment; its writers self-seal elsewhere, paced.
    Draining,
}

/// One keeper's self-advertised record (`logkeeper/keeper-hint/v5\0`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeeperHint {
    pub keeper: KeeperId,
    /// The zone its certificate names.
    pub zone: String,
    /// `host:port` of its segment wire.
    pub address: String,
    /// Genesis formats it reads.
    pub formats: Vec<u16>,
    pub state: HintState,
    /// The writer's wall clock, ms since the Unix epoch, past which a reader
    /// ignores the hint.
    pub expires_at_ms: u64,
    /// Live segments it can still take (`Full` at zero).
    pub free: u64,
}

/// Format tag (bumped for IDEAL §0: epoch report fields removed). Older `v4`
/// hints are refused.
const TAG: &[u8] = b"logkeeper/keeper-hint/v5\0";

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&u16::try_from(s.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(&s.as_bytes()[..s.len().min(usize::from(u16::MAX))]);
}

struct HintReader<'a>(&'a [u8]);

impl<'a> HintReader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.take(2)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.take(8)?.try_into().ok()?))
    }
    fn u128(&mut self) -> Option<u128> {
        Some(u128::from_be_bytes(self.take(16)?.try_into().ok()?))
    }
    fn str(&mut self) -> Option<String> {
        let len = usize::from(self.u16()?);
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
}

impl KeeperHint {
    pub fn of(
        keeper: KeeperId,
        zone: impl Into<String>,
        address: impl Into<String>,
        state: HintState,
        expires_at_ms: u64,
        free: u64,
    ) -> Self {
        Self {
            keeper,
            zone: zone.into(),
            address: address.into(),
            formats: vec![LOG_FORMAT],
            state,
            expires_at_ms,
            free,
        }
    }

    /// Canonical bytes: tag, keeper u128, zone, address, formats (u16 count,
    /// u16 each), state u8, expiry u64, free u64.
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = TAG.to_vec();
        out.extend_from_slice(&self.keeper.0.to_be_bytes());
        put_str(&mut out, &self.zone);
        put_str(&mut out, &self.address);
        out.extend_from_slice(&u16::try_from(self.formats.len()).unwrap_or(0).to_be_bytes());
        for format in &self.formats {
            out.extend_from_slice(&format.to_be_bytes());
        }
        out.push(match self.state {
            HintState::Serving => 0,
            HintState::Draining => 1,
        });
        out.extend_from_slice(&self.expires_at_ms.to_be_bytes());
        out.extend_from_slice(&self.free.to_be_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut input = HintReader(bytes.strip_prefix(TAG)?);
        let keeper = KeeperId(input.u128()?);
        let zone = input.str()?;
        let address = input.str()?;
        let formats = (0..input.u16()?)
            .map(|_| input.u16())
            .collect::<Option<Vec<_>>>()?;
        let state = match input.take(1)?[0] {
            0 => HintState::Serving,
            1 => HintState::Draining,
            _ => return None,
        };
        let expires_at_ms = input.u64()?;
        let free = input.u64()?;
        input.0.is_empty().then_some(Self {
            keeper,
            zone,
            address,
            formats,
            state,
            expires_at_ms,
            free,
        })
    }

    pub fn live(&self, now_ms: u64) -> bool {
        self.expires_at_ms > now_ms
    }

    pub fn eligible(&self, now_ms: u64) -> bool {
        self.live(now_ms)
            && self.state == HintState::Serving
            && self.free > 0
            && self.formats.contains(&LOG_FORMAT)
    }
}

fn ring(keeper: KeeperId) -> String {
    format!("{:02x}", Sha256::digest(keeper.0.to_be_bytes())[0])
}

pub fn hint_prefix(cell: &str) -> String {
    format!("keeper/{cell}/")
}

pub fn hint_key(cell: &str, hint: &KeeperHint) -> String {
    format!(
        "keeper/{cell}/{}/{}/{:032x}",
        hint.zone,
        ring(hint.keeper),
        hint.keeper.0
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_round_trip_and_refuse_old_v4() {
        let hint = KeeperHint::of(KeeperId(7), "a", "127.0.0.1:7000", HintState::Serving, 5_000, 100);
        let bytes = hint.bytes();
        assert_eq!(KeeperHint::decode(&bytes), Some(hint.clone()));
        assert!(hint.eligible(4_999));
        assert!(!hint.eligible(5_000));
        // Old v4 tag is refused.
        let mut old = b"logkeeper/keeper-hint/v4\0".to_vec();
        old.extend_from_slice(&bytes[TAG.len()..]);
        assert_eq!(KeeperHint::decode(&old), None);
    }
}
