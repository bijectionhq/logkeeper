//! Where a stream's members live: the first ensemble of a new stream and the
//! spare that replaces a lost member (`writer-driven-endgame.md`, sections 4.2
//! and 5.3). Both read the verified roster. Placement has no role in safety.

use journal_history::{Enrolled, Ensemble, KeeperId, StreamId};
use sha2::{Digest as _, Sha256};

/// One roster keeper per zone, by a rendezvous hash of the nonce: each zone
/// contributes its highest-scoring keeper, and the three highest-scoring zone
/// winners form the ensemble. With fewer than three zones, the next keepers
/// by score fill it.
pub(crate) fn place<'a>(
    roster: impl IntoIterator<Item = &'a Enrolled>,
    nonce: u128,
) -> Option<Ensemble> {
    let score = |keeper: KeeperId| {
        let digest = Sha256::new()
            .chain_update(nonce.to_be_bytes())
            .chain_update(keeper.0.to_be_bytes())
            .finalize();
        u64::from_be_bytes(
            digest[..8]
                .try_into()
                .expect("a SHA-256 digest has 32 bytes"),
        )
    };
    let mut ranked: Vec<_> = roster
        .into_iter()
        .map(|enrolled| (score(enrolled.member.keeper), enrolled))
        .collect();
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(a.1.member.keeper.cmp(&b.1.member.keeper))
    });
    let mut chosen: Vec<&Enrolled> = Vec::with_capacity(3);
    for (_, enrolled) in &ranked {
        if chosen.len() < 3 && chosen.iter().all(|seen| seen.zone != enrolled.zone) {
            chosen.push(enrolled);
        }
    }
    for (_, enrolled) in &ranked {
        if chosen.len() < 3
            && chosen
                .iter()
                .all(|seen| seen.member.keeper != enrolled.member.keeper)
        {
            chosen.push(enrolled);
        }
    }
    let ensemble: Ensemble =
        [chosen.first()?, chosen.get(1)?, chosen.get(2)?].map(|enrolled| enrolled.member);
    journal_history::valid_ensemble(&ensemble).then_some(ensemble)
}

/// A spare for `lost`, a member of `ensemble`: a roster keeper outside the
/// ensemble and outside `unavailable`, first in `lost`'s zone, else in a zone
/// neither survivor uses, else none, which leaves the stream degraded. Ties
/// break by `stream mod n` over the candidates in keeper order, so retries of
/// one change choose the same spare and streams spread over equal candidates.
pub(crate) fn spare<'a>(
    roster: impl IntoIterator<Item = &'a Enrolled>,
    stream: StreamId,
    ensemble: [KeeperId; 3],
    lost: KeeperId,
    unavailable: &[KeeperId],
) -> Option<KeeperId> {
    let mut roster: Vec<&Enrolled> = roster.into_iter().collect();
    roster.sort_by_key(|enrolled| enrolled.member.keeper);
    let zone = |keeper: KeeperId| {
        roster
            .iter()
            .find(|enrolled| enrolled.member.keeper == keeper)
            .map(|enrolled| enrolled.zone.as_str())
    };
    let survivors: Vec<&str> = ensemble
        .iter()
        .filter(|&&keeper| keeper != lost)
        .filter_map(|&keeper| zone(keeper))
        .collect();
    let eligible: Vec<&Enrolled> = roster
        .iter()
        .copied()
        .filter(|enrolled| {
            let keeper = enrolled.member.keeper;
            !ensemble.contains(&keeper) && !unavailable.contains(&keeper)
        })
        .collect();
    let same: Vec<KeeperId> = eligible
        .iter()
        .filter(|enrolled| Some(enrolled.zone.as_str()) == zone(lost))
        .map(|enrolled| enrolled.member.keeper)
        .collect();
    let candidates = if same.is_empty() {
        eligible
            .iter()
            .filter(|enrolled| !survivors.contains(&enrolled.zone.as_str()))
            .map(|enrolled| enrolled.member.keeper)
            .collect()
    } else {
        same
    };
    let pick = usize::try_from(stream.0 % candidates.len().max(1) as u128).ok()?;
    candidates.get(pick).copied()
}

#[cfg(test)]
mod tests {
    use journal_history::Member;

    use super::*;

    const A: KeeperId = KeeperId(1);
    const B: KeeperId = KeeperId(2);
    const C: KeeperId = KeeperId(3);
    const C2: KeeperId = KeeperId(4);
    const C3: KeeperId = KeeperId(5);
    const D: KeeperId = KeeperId(6);

    fn roster(members: &[(KeeperId, &str)]) -> Vec<Enrolled> {
        members
            .iter()
            .map(|(keeper, zone)| Enrolled {
                member: Member {
                    keeper: *keeper,
                    key: [keeper.0 as u8; 32],
                    attestation: None,
                },
                zone: (*zone).into(),
            })
            .collect()
    }

    #[test]
    fn a_spare_comes_from_the_lost_keepers_zone_and_is_stable_per_stream() {
        let roster = roster(&[(A, "a"), (B, "b"), (C, "c"), (C2, "c"), (C3, "c"), (D, "d")]);
        let ensemble = [A, B, C];
        let picks: Vec<_> = (0..4)
            .map(|stream| spare(&roster, StreamId(stream), ensemble, C, &[]))
            .collect();
        assert_eq!(picks, [Some(C2), Some(C3), Some(C2), Some(C3)]);
        assert_eq!(spare(&roster, StreamId(1), ensemble, C, &[]), picks[1]);
        // An unavailable spare is skipped; with none left in the zone, a free zone serves.
        assert_eq!(spare(&roster, StreamId(1), ensemble, C, &[C3]), Some(C2));
        assert_eq!(spare(&roster, StreamId(1), ensemble, C, &[C2, C3]), Some(D));
    }

    #[test]
    fn no_spare_shares_a_survivors_zone() {
        let roster = roster(&[(A, "a"), (B, "b"), (C, "c"), (D, "a")]);
        assert_eq!(spare(&roster, StreamId(0), [A, B, C], C, &[]), None);
        assert_eq!(spare(&roster, StreamId(0), [A, B, C], A, &[]), Some(D));
    }

    #[test]
    fn a_new_ensemble_takes_one_keeper_per_zone() {
        let roster = roster(&[(A, "a"), (B, "b"), (C, "c"), (C2, "c"), (D, "a")]);
        for nonce in 0..32 {
            let ensemble = place(&roster, nonce).unwrap();
            let mut zones: Vec<_> = ensemble
                .iter()
                .map(|member| {
                    roster
                        .iter()
                        .find(|enrolled| enrolled.member.keeper == member.keeper)
                        .unwrap()
                        .zone
                        .clone()
                })
                .collect();
            zones.sort();
            assert_eq!(zones, ["a", "b", "c"], "nonce {nonce}");
            assert_eq!(place(&roster, nonce), Some(ensemble), "stable per nonce");
        }
    }
}
