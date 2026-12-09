//! A certificate's lifetime, and where a certificate stands in it (SPEC
//! §7.3).
//!
//! The cell's CA issues short-lived certificates, at most 7 days. Something
//! outside the serving process renews them: on a keeper host, the
//! `logkeeper-renew` service. It renews from [`RENEW_AT`] of the lifetime,
//! plus up to [`RENEW_JITTER`], retries failures with capped exponential
//! backoff, and always re-issues for the same key. The process that serves a
//! certificate only observes it:
//!
//! - it never presents a certificate outside its validity window in a
//!   handshake, and never signs with one;
//! - it reports where the certificate stands ([`Standing`]).

/// Renewal starts once this fraction of the lifetime has passed
/// (numerator, denominator).
pub const RENEW_AT: (u64, u64) = (2, 3);

/// Each certificate's renewal point lies up to this fraction of its lifetime
/// past [`RENEW_AT`], so the keepers of a cell do not all call the CA at
/// once: between 2/3 and 3/4 of the lifetime.
pub const RENEW_JITTER: (u64, u64) = (1, 12);

/// Past this fraction of its lifetime, a certificate is
/// [`Standing::Expiring`]: renewal has failed for at least a twelfth of the
/// lifetime after the latest scheduled renewal point (14 hours of a 7-day
/// certificate, with 28 hours left).
pub const EXPIRING_AT: (u64, u64) = (5, 6);

/// A certificate's validity window in Unix milliseconds, both ends
/// included (RFC 5280 §4.1.2.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Validity {
    pub not_before_ms: u64,
    pub not_after_ms: u64,
}

/// Where a certificate stands at a given time, in lifetime order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Standing {
    /// Less than [`RENEW_AT`] of its lifetime has passed.
    Valid,
    /// Past [`RENEW_AT`]: the renewer replaces it within its jitter window.
    /// Served as usual.
    RenewalDue,
    /// Past [`EXPIRING_AT`]: renewal keeps failing. Still served, and its
    /// remaining lifetime is all the outage the process can ride out (EG2:
    /// a credential or issuer error keeps the tenure, up to the leaf's
    /// remaining lifetime).
    Expiring,
    /// Outside its validity window, expired or not yet valid: never
    /// presented in a handshake, never signed with, until a renewal
    /// replaces it.
    Invalid,
}

impl Validity {
    /// The whole lifetime.
    pub fn lifetime_ms(&self) -> u64 {
        self.not_after_ms.saturating_sub(self.not_before_ms)
    }

    /// Whether the certificate is valid at `now_ms`.
    pub fn contains(&self, now_ms: u64) -> bool {
        self.not_before_ms <= now_ms && now_ms <= self.not_after_ms
    }

    /// What is left of the lifetime at `now_ms` (0 once expired).
    pub fn remaining_ms(&self, now_ms: u64) -> u64 {
        self.not_after_ms.saturating_sub(now_ms)
    }

    /// The earliest renewal point: [`RENEW_AT`] of the lifetime.
    pub fn renew_at_ms(&self) -> u64 {
        self.at(RENEW_AT)
    }

    /// Where [`Standing::Expiring`] begins: [`EXPIRING_AT`] of the lifetime.
    pub fn expiring_at_ms(&self) -> u64 {
        self.at(EXPIRING_AT)
    }

    /// Where the certificate stands at `now_ms`.
    pub fn standing(&self, now_ms: u64) -> Standing {
        if !self.contains(now_ms) {
            Standing::Invalid
        } else if now_ms >= self.expiring_at_ms() {
            Standing::Expiring
        } else if now_ms >= self.renew_at_ms() {
            Standing::RenewalDue
        } else {
            Standing::Valid
        }
    }

    fn at(&self, (numerator, denominator): (u64, u64)) -> u64 {
        let part = u128::from(self.lifetime_ms()) * u128::from(numerator) / u128::from(denominator);
        self.not_before_ms
            .saturating_add(u64::try_from(part).unwrap_or(u64::MAX))
    }
}

/// The wall clock in Unix milliseconds, which certificate validity is
/// judged by (as TLS peers judge it).
#[cfg(feature = "tls")]
pub(crate) fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400_000;

    fn week() -> Validity {
        Validity {
            not_before_ms: 1_000 * DAY,
            not_after_ms: 1_007 * DAY,
        }
    }

    #[test]
    fn a_seven_day_certificate_is_due_at_two_thirds_and_expiring_at_five_sixths() {
        let v = week();
        assert_eq!(v.lifetime_ms(), 7 * DAY);
        // 2/3 of 168 h = 112 h; 5/6 = 140 h.
        assert_eq!(v.renew_at_ms(), v.not_before_ms + 112 * 3_600_000);
        assert_eq!(v.expiring_at_ms(), v.not_before_ms + 140 * 3_600_000);
        // The latest jittered renewal point (3/4, 126 h) precedes Expiring.
        let latest = v.not_before_ms
            + v.lifetime_ms() * (RENEW_AT.0 * RENEW_JITTER.1 + RENEW_JITTER.0 * RENEW_AT.1)
                / (RENEW_AT.1 * RENEW_JITTER.1);
        assert_eq!(latest, v.not_before_ms + 126 * 3_600_000);
        assert!(latest < v.expiring_at_ms());

        assert_eq!(v.standing(v.not_before_ms), Standing::Valid);
        assert_eq!(v.standing(v.renew_at_ms() - 1), Standing::Valid);
        assert_eq!(v.standing(v.renew_at_ms()), Standing::RenewalDue);
        assert_eq!(v.standing(v.expiring_at_ms() - 1), Standing::RenewalDue);
        assert_eq!(v.standing(v.expiring_at_ms()), Standing::Expiring);
        assert_eq!(v.standing(v.not_after_ms), Standing::Expiring);
    }

    #[test]
    fn outside_its_window_a_certificate_is_invalid() {
        let v = week();
        assert_eq!(v.standing(v.not_before_ms - 1), Standing::Invalid);
        assert_eq!(v.standing(v.not_after_ms + 1), Standing::Invalid);
        assert!(!v.contains(v.not_after_ms + 1));
        assert_eq!(v.remaining_ms(v.not_after_ms + 1), 0);
        assert_eq!(v.remaining_ms(v.renew_at_ms()), v.not_after_ms - v.renew_at_ms());
    }

    #[test]
    fn standings_are_ordered_by_lifetime() {
        assert!(Standing::Valid < Standing::RenewalDue);
        assert!(Standing::RenewalDue < Standing::Expiring);
        assert!(Standing::Expiring < Standing::Invalid);
    }
}
