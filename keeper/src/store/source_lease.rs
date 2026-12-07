//! Local fence for assigning new source positions after a directory renewal.

use std::{collections::HashMap, io, time::{Duration, Instant}};

use logkeeper_contract::{Scope, SourceIncarnation};
use logkeeper_proto::KeeperLease;
use parking_lot::Mutex;

#[derive(Default)]
pub(super) struct SourceLeases(Mutex<HashMap<Scope, Installed>>);

struct Installed {
    lease: KeeperLease,
    ends: Instant,
    expired: bool,
    revoked: bool,
}

impl SourceLeases {
    pub(super) fn install(&self, scope: Scope, lease: KeeperLease, now_us: i64) -> io::Result<()> {
        let now_ms = to_ms(now_us);
        if now_ms < lease.renewed_ms || !lease.assigns_at(now_ms) { return Err(expired()); }
        let Some(ends) = Instant::now().checked_add(Duration::from_millis(
            lease.deadline_ms().saturating_sub(lease.drift_ms).saturating_sub(now_ms),
        )) else { return Err(expired()); };
        let mut leases = self.0.lock();
        if let Some(prior) = leases.get(&scope) {
            if prior.lease.member.incarnation > lease.member.incarnation || (prior.lease.member == lease.member
                && (prior.revoked || prior.lease.store_generation != lease.store_generation
                    || (prior.lease != lease && prior.lease.renewed_ms >= lease.renewed_ms)))
            {
                return Err(expired());
            }
            // Reinstalling the same renewal after wall clock rollback must
            // never move the monotonic expiry later.
            if prior.lease == lease { return Ok(()); }
        }
        leases.insert(scope, Installed { lease, ends, expired: false, revoked: false });
        Ok(())
    }

    pub(super) fn revoke(&self, scope: &Scope, source: SourceIncarnation) {
        let mut leases = self.0.lock();
        if let Some(installed) = leases.get_mut(scope) && installed.lease.member == source {
            installed.revoked = true;
            installed.expired = true;
        }
    }

    pub(super) fn current(&self, scope: &Scope, now_us: i64) -> io::Result<SourceIncarnation> {
        let mut leases = self.0.lock();
        let installed = leases.get_mut(scope).ok_or_else(expired)?;
        installed.expired |= Instant::now() >= installed.ends || !installed.lease.assigns_at(to_ms(now_us));
        if installed.expired { return Err(expired()); }
        Ok(installed.lease.member)
    }

    pub(super) fn check(&self, scope: &Scope, source: SourceIncarnation, now_us: i64) -> io::Result<()> {
        if self.current(scope, now_us)? == source { Ok(()) } else { Err(expired()) }
    }
}

fn to_ms(at_us: i64) -> u64 { u64::try_from(at_us / 1_000).unwrap_or_default() }

fn expired() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "source incarnation has no current numbering lease")
}
