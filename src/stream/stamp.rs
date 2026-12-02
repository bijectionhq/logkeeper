//! A keeper's stateless response to a clock challenge.

use journal_history::{
    KeeperId,
    stamp::{Stamp, accept_bound, stamp_statement},
};

/// Sign a commissioned clock's bounds with the node's roster attestation key.
/// The caller supplies the sample and signing capability without reading a
/// stream. The verifier authenticates the resulting stamp against its roster.
pub(crate) fn issue_stamp(
    keeper: KeeperId,
    challenge: [u8; 32],
    (lower_micros, upper_micros): (i64, i64),
    sign: impl FnOnce(&[u8]) -> Option<[u8; 64]>,
) -> Option<Stamp> {
    accept_bound(&[(keeper.0, lower_micros, upper_micros)], 0)?;
    let signature = sign(&stamp_statement(
        &challenge,
        keeper,
        lower_micros,
        upper_micros,
    ))?;
    Some(Stamp {
        challenge,
        keeper,
        lower_micros,
        upper_micros,
        signature,
    })
}

#[cfg(test)]
mod tests {
    use journal_history::{Signer, verify_signature};

    use super::*;

    #[test]
    fn signs_the_exact_challenge_keeper_and_bounds() {
        let signer = Signer::from_seed(&[21; 32]);
        let keeper = KeeperId(17);
        let challenge = [34; 32];
        let stamp = issue_stamp(keeper, challenge, (10, 12), |statement| {
            Some(signer.sign(statement))
        })
        .unwrap();
        assert_eq!(Stamp::decode(&stamp.bytes()), Ok(stamp));

        let key = signer.public_key();
        let authenticates = |challenge, keeper, lower, upper| {
            verify_signature(
                &key,
                &stamp_statement(challenge, keeper, lower, upper),
                &stamp.signature,
            )
        };
        assert!(authenticates(&challenge, keeper, 10, 12));
        assert!(!authenticates(&[35; 32], keeper, 10, 12));
        assert!(!authenticates(&challenge, KeeperId(18), 10, 12));
        assert!(!authenticates(&challenge, keeper, 11, 12));
        assert!(!authenticates(&challenge, keeper, 10, 13));
    }

    #[test]
    fn refuses_invalid_bounds_before_signing() {
        for bounds in [(0, 3), (-1, 3), (4, 3)] {
            assert_eq!(
                issue_stamp(KeeperId(17), [34; 32], bounds, |_| panic!(
                    "invalid bounds must not reach the signer"
                )),
                None
            );
        }
        assert_eq!(issue_stamp(KeeperId(17), [34; 32], (3, 3), |_| None), None);
    }
}
