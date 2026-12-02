//! Placement from the verified roster for new streams, repair and healthy moves.

use std::collections::BTreeMap;

use journal_history::{Enrolled, Ensemble, KeeperId, Roster, StreamId};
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

/// Move one replica from a more loaded keeper. A gap of two is the smallest
/// improvement: moving across a gap of one would only swap the two loads.
pub(crate) fn rebalance(
    roster: &Roster,
    ensemble: Ensemble,
    loads: &BTreeMap<KeeperId, u64>,
    lanes: &[KeeperId],
) -> Option<(usize, KeeperId)> {
    let [Some(a), Some(b), Some(c)] = ensemble.map(|member| {
        roster
            .get(member.keeper)
            .filter(|enrolled| enrolled.member == member)
    }) else {
        return None;
    };
    let current = [a, b, c];
    let mut best = None;
    for (slot, source) in current.iter().enumerate() {
        let Some(&load) = loads.get(&source.member.keeper) else {
            continue;
        };
        for target in roster.iter() {
            let keeper = target.member.keeper;
            let Some(&target_load) = loads.get(&keeper) else {
                continue;
            };
            let gap = load.saturating_sub(target_load);
            if gap < 2 || lanes.contains(&keeper) {
                continue;
            }
            // The first two slots stage timed originals.
            if slot < 2
                && source.member.attestation.is_some()
                && target.member.attestation.is_none()
            {
                continue;
            }
            let mut zones = current.map(|enrolled| enrolled.zone.as_str());
            zones[slot] = &target.zone;
            let [a, b, c] = zones;
            if a == b || a == c || b == c {
                continue;
            }
            let score = (gap, source.zone == target.zone);
            if best.is_none_or(|(previous, _, _)| score > previous) {
                best = Some((score, slot, keeper));
            }
        }
    }
    best.map(|(_, slot, keeper)| (slot, keeper))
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

pub(crate) use super::repair::decide::{Due, MemberStatus, due};

/// Placement against the kernel's verified, post-link ensemble and current roster.
pub(crate) mod kernel {
    use journal_history::{
        KeeperId, StreamId,
        kernel::{Ensemble, Member, Zone, authority::domain_ok},
    };

    use super::Due;
    use crate::stream::repair::decide::spare_is_eligible;

    /// A valid replacement ranked by incumbent zone, then by keeper ID.
    /// The stream ID chooses among ties so concurrent streams spread across
    /// eligible spares and repeats over the same inputs are deterministic.
    pub(crate) fn spare<'a>(
        roster: impl IntoIterator<Item = (Member, &'a Zone)>,
        stream: StreamId,
        ensemble: &Ensemble,
        slot: usize,
        unavailable: &[KeeperId],
    ) -> Option<(Member, &'a Zone)> {
        let (_, incumbent_zone) = ensemble.get(slot)?;
        let mut candidates: Vec<_> = roster
            .into_iter()
            .filter(|candidate| fits(ensemble, Due::Lost(slot), *candidate, unavailable))
            .collect();
        if candidates.iter().any(|(_, zone)| *zone == incumbent_zone) {
            candidates.retain(|(_, zone)| *zone == incumbent_zone);
        }
        candidates.sort_unstable_by_key(|(member, _)| member.keeper);
        let count = candidates.len();
        if count == 0 {
            return None;
        }
        let pick = (stream.0 % count as u128) as usize;
        candidates.get(pick).copied()
    }

    pub(crate) fn destination<'a>(
        roster: impl IntoIterator<Item = (Member, &'a Zone)>,
        stream: StreamId,
        ensemble: &Ensemble,
        due: Due,
        unavailable: &[KeeperId],
    ) -> Option<(Member, &'a Zone)> {
        match due {
            Due::Lost(slot) => spare(roster, stream, ensemble, slot, unavailable),
            Due::Rotate(_) => roster
                .into_iter()
                .find(|candidate| fits(ensemble, due, *candidate, unavailable)),
        }
    }

    fn fits(
        ensemble: &Ensemble,
        due: Due,
        (candidate, zone): (Member, &Zone),
        unavailable: &[KeeperId],
    ) -> bool {
        let slot = due.slot();
        let Some((incumbent, _)) = ensemble.get(slot) else {
            return false;
        };
        let Ok(n) = u8::try_from(ensemble.len()) else {
            return false;
        };

        let changes_member = match due {
            Due::Lost(_) => candidate.keeper != incumbent.keeper,
            Due::Rotate(_) => {
                candidate.keeper == incumbent.keeper && candidate.key != incumbent.key
            }
        };
        let distinct = ensemble.iter().enumerate().all(|(i, (member, _))| {
            i == slot || (candidate.keeper != member.keeper && candidate.key != member.key)
        });
        let mut zones: Vec<_> = ensemble
            .iter()
            .map(|(_, current_zone)| current_zone)
            .collect();
        zones[slot] = zone;
        spare_is_eligible(
            !changes_member || !distinct,
            unavailable.contains(&candidate.keeper),
            domain_ok(&zones, n / 2),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn member(id: u8, zone: &str) -> (Member, Zone) {
            (
                Member {
                    keeper: KeeperId(u128::from(id)),
                    key: [id; 32],
                },
                zone.into(),
            )
        }

        #[test]
        fn a_five_member_move_obeys_the_domain_cap_and_excludes_unavailable_copies() {
            let ensemble = vec![
                member(1, "a"),
                member(2, "a"),
                member(3, "b"),
                member(4, "b"),
                member(5, "c"),
            ];
            let roster = [
                member(6, "a"),
                member(7, "c"),
                member(8, "c"),
                member(9, "d"),
            ];
            let pick = |stream, unavailable| {
                spare(
                    roster.iter().map(|(member, zone)| (*member, zone)),
                    StreamId(stream),
                    &ensemble,
                    4,
                    unavailable,
                )
                .map(|(member, _)| member.keeper)
            };
            assert_eq!(pick(0, &[]), Some(KeeperId(7)));
            assert_eq!(pick(1, &[]), Some(KeeperId(8)));
            assert_eq!(pick(0, &[KeeperId(7), KeeperId(8)]), Some(KeeperId(9)));
            assert_eq!(pick(0, &[KeeperId(7), KeeperId(8), KeeperId(9)]), None);
        }

        #[test]
        fn rotation_preserves_the_keeper_and_changes_its_key() {
            let ensemble = vec![member(1, "a"), member(2, "b"), member(3, "c")];
            let mut rotation = member(2, "b");
            rotation.0.key = [8; 32];
            let pick = |unavailable| {
                destination(
                    [(ensemble[1].0, &ensemble[1].1), (rotation.0, &rotation.1)],
                    StreamId(0),
                    &ensemble,
                    Due::Rotate(1),
                    unavailable,
                )
            };
            assert_eq!(pick(&[]).map(|(member, _)| member), Some(rotation.0));
            assert_eq!(pick(&[rotation.0.keeper]), None);
        }
    }
}
