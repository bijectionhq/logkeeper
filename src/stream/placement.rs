//! Placement from the verified roster for new streams, repair and healthy moves.

#[cfg(not(verus_keep_ghost))]
use std::collections::BTreeMap;

#[cfg(not(verus_keep_ghost))]
use journal_history::{Enrolled, Ensemble, KeeperId, Roster, StreamId};
#[cfg(not(verus_keep_ghost))]
use sha2::{Digest as _, Sha256};

/// One roster keeper per zone, by a rendezvous hash of the nonce: each zone
/// contributes its highest-scoring keeper, and the three highest-scoring zone
/// winners form the ensemble. With fewer than three zones, the next keepers
/// by score fill it.
#[cfg(not(verus_keep_ghost))]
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
#[cfg(not(verus_keep_ghost))]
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
#[cfg(not(verus_keep_ghost))]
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

#[cfg(all(test, not(verus_keep_ghost)))]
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

#[cfg(not(verus_keep_ghost))]
pub(crate) use super::repair::decide::{Due, MemberStatus, due};

/// Placement against the kernel's verified, post-link ensemble and current roster.
pub(crate) mod kernel {
    #[cfg(verus_keep_ghost)]
    use crate::{
        KeeperId, StreamId,
        authority::{domain_by, zone_size},
        types::{Ensemble, Member, Zone},
    };
    #[cfg(not(verus_keep_ghost))]
    use journal_history::{
        KeeperId, StreamId,
        kernel::{Ensemble, Member, Zone, authority::domain_ok},
    };
    #[cfg(verus_keep_ghost)]
    use vstd::prelude::*;

    #[cfg(not(verus_keep_ghost))]
    use super::Due;
    #[cfg(verus_keep_ghost)]
    use crate::production::{Due, spare_is_eligible};
    #[cfg(not(verus_keep_ghost))]
    use crate::stream::repair::decide::spare_is_eligible;

    #[cfg(verus_keep_ghost)]
    verus! {
        spec fn zones_fit(zones: Seq<Seq<char>>, f: u8) -> bool {
            let same = |a: int, b: int| zones[a] == zones[b];
            forall|a: int| 0 <= a < zones.len() ==>
                #[trigger] zone_size(same, a, zones.len()) <= f
        }

        spec fn replacement_zones<'a>(ensemble: Seq<(Member, Zone)>, slot: usize, zone: &'a Zone)
            -> Seq<Seq<char>> {
            Seq::new(ensemble.len(), |i: int| if i == slot as int { zone@ } else { ensemble[i].1@ })
        }

        spec fn spec_fits(ensemble: Seq<(Member, Zone)>, due: Due,
            candidate: (Member, &Zone), unavailable: Seq<KeeperId>) -> bool {
            let slot = due.spec_slot();
            let id = candidate.0.keeper;
            let key = candidate.0.key;
            let incumbent = ensemble[slot as int].0;
            let zones = replacement_zones(ensemble, slot, candidate.1);
            slot < ensemble.len() <= u8::MAX
                && (match due {
                    Due::Lost(_) => id != incumbent.keeper,
                    Due::Rotate(_) => id == incumbent.keeper && key@ != incumbent.key@,
                })
                && !unavailable.contains(id)
                && (forall|i: int| 0 <= i < ensemble.len() && i != slot ==>
                    (#[trigger] ensemble[i]).0.keeper != id && ensemble[i].0.key@ != key@)
                && zones_fit(zones, ensemble.len() as u8 / 2)
        }
    }

    /// Select from keeper-sorted candidates, preferring the outgoing keeper's zone.
    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures
            out.is_some() <==> (slot < ensemble@.len() &&
                exists|i: int| 0 <= i < roster@.len()
                    && spec_fits(ensemble@, Due::Lost(slot), #[trigger] roster@[i], unavailable@)),
            out matches Some(candidate) ==> (
                roster@.contains(candidate)
                && spec_fits(ensemble@, Due::Lost(slot), candidate, unavailable@)
                && (candidate.1@ == ensemble@[slot as int].1@
                    || !(exists|i: int| 0 <= i < roster@.len()
                        && (#[trigger] roster@[i]).1@ == ensemble@[slot as int].1@
                        && spec_fits(ensemble@, Due::Lost(slot), roster@[i], unavailable@)))
            ),
    ))]
    fn spare<'a>(
        roster: &[(Member, &'a Zone)],
        stream: StreamId,
        ensemble: &Ensemble,
        slot: usize,
        unavailable: &[KeeperId],
    ) -> Option<(Member, &'a Zone)> {
        if slot >= ensemble.len() {
            return None;
        }
        let incumbent_zone = &ensemble[slot].1;
        let mut preferred: Vec<usize> = Vec::new();
        let mut other: Vec<usize> = Vec::new();
        let mut i = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant
                i <= roster.len(), slot < ensemble.len(),
                incumbent_zone@ == ensemble@[slot as int].1@,
                forall|j: int| 0 <= j < preferred.len() ==>
                    (#[trigger] preferred@[j]) < i
                    && spec_fits(ensemble@, Due::Lost(slot), roster@[preferred@[j] as int], unavailable@)
                    && roster@[preferred@[j] as int].1@ == incumbent_zone@,
                forall|j: int| 0 <= j < other.len() ==>
                    (#[trigger] other@[j]) < i
                    && spec_fits(ensemble@, Due::Lost(slot), roster@[other@[j] as int], unavailable@),
                forall|j: int| 0 <= j < i && spec_fits(ensemble@, Due::Lost(slot), #[trigger] roster@[j], unavailable@) ==>
                    if roster@[j].1@ == incumbent_zone@ { preferred@.contains(j as usize) }
                    else { other@.contains(j as usize) },
            decreases roster.len() - i,
        ))]
        while i < roster.len() {
            let candidate = roster[i];
            #[cfg(verus_keep_ghost)]
            proof_decl! { let ghost old_preferred = preferred@; let ghost old_other = other@; }
            if fits(ensemble, Due::Lost(slot), candidate, unavailable) {
                if *candidate.1 == *incumbent_zone {
                    preferred.push(i);
                } else {
                    other.push(i);
                }
            }
            #[cfg(verus_keep_ghost)]
            proof! {
                assert forall|j: int| 0 <= j <= i && spec_fits(ensemble@, Due::Lost(slot),
                    #[trigger] roster@[j], unavailable@) implies
                    if roster@[j].1@ == incumbent_zone@ { preferred@.contains(j as usize) }
                    else { other@.contains(j as usize) } by {
                    if j == i {
                        if roster@[j].1@ == incumbent_zone@ {
                            assert(preferred@[old_preferred.len() as int] == j as usize);
                        } else {
                            assert(other@[old_other.len() as int] == j as usize);
                        }
                    } else if roster@[j].1@ == incumbent_zone@ {
                        let k = choose|k: int| 0 <= k < old_preferred.len() && old_preferred[k] == j as usize;
                        assert(preferred@[k] == j as usize);
                    } else {
                        let k = choose|k: int| 0 <= k < old_other.len() && old_other[k] == j as usize;
                        assert(other@[k] == j as usize);
                    }
                }
            }
            i += 1;
        }
        let candidates = if preferred.is_empty() {
            &other
        } else {
            &preferred
        };
        let count = candidates.len();
        if count == 0 {
            return None;
        }
        let pick = (stream.0 % count as u128) as usize;
        let chosen = candidates[pick];
        #[cfg(verus_keep_ghost)]
        proof! { assert(roster@.contains(roster@[chosen as int])); }
        Some(roster[chosen])
    }

    #[cfg(not(verus_keep_ghost))]
    pub(crate) fn destination<'a>(
        roster: impl IntoIterator<Item = (Member, &'a Zone)>,
        stream: StreamId,
        ensemble: &Ensemble,
        due: Due,
        unavailable: &[KeeperId],
    ) -> Option<(Member, &'a Zone)> {
        match due {
            Due::Lost(slot) => {
                let mut ranked: Vec<_> = roster.into_iter().collect();
                ranked.sort_unstable_by_key(|(member, _)| member.keeper);
                spare(&ranked, stream, ensemble, slot, unavailable)
            }
            Due::Rotate(_) => roster
                .into_iter()
                .find(|candidate| fits(ensemble, due, *candidate, unavailable)),
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures out == spec_fits(ensemble@, due, candidate, unavailable@),
    ))]
    fn fits(
        ensemble: &Ensemble,
        due: Due,
        candidate: (Member, &Zone),
        unavailable: &[KeeperId],
    ) -> bool {
        let (replacement, zone) = candidate;
        let slot = due.slot();
        if slot >= ensemble.len() || ensemble.len() > u8::MAX as usize {
            return false;
        }
        let incumbent = ensemble[slot].0;
        let changes_member = match due {
            Due::Lost(_) => replacement.keeper.0 != incumbent.keeper.0,
            Due::Rotate(_) => {
                replacement.keeper.0 == incumbent.keeper.0
                    && !same_key(&replacement.key, &incumbent.key)
            }
        };
        if !changes_member {
            return false;
        }
        let mut j = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant j <= unavailable.len(),
                candidate.0 == replacement, candidate.1 == zone,
                slot == due.spec_slot(),
                forall|k: int| 0 <= k < j ==> (#[trigger] unavailable@[k]).0 != replacement.keeper.0,
            decreases unavailable.len() - j,
        ))]
        while j < unavailable.len() {
            if unavailable[j].0 == replacement.keeper.0 {
                #[cfg(verus_keep_ghost)]
                proof! {
                    assert(candidate.0.keeper == replacement.keeper);
                    assert(unavailable@.contains(candidate.0.keeper));
                    reveal(spec_fits);
                    assert(!spec_fits(ensemble@, due, candidate, unavailable@));
                }
                return false;
            }
            j += 1;
        }
        #[cfg(verus_keep_ghost)]
        proof! { assert(!unavailable@.contains(replacement.keeper)); }

        let mut zones: Vec<&Zone> = Vec::with_capacity(ensemble.len());
        let mut i = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant i <= ensemble.len(), zones.len() == i, slot < ensemble.len(),
                slot == due.spec_slot(), candidate.0 == replacement, candidate.1 == zone,
                forall|k: int| 0 <= k < i ==> (#[trigger] zones@[k])@ ==
                    if k == slot { zone@ } else { ensemble@[k].1@ },
                forall|k: int| 0 <= k < i && k != slot ==>
                    (#[trigger] ensemble@[k]).0.keeper != replacement.keeper
                    && ensemble@[k].0.key@ != replacement.key@,
            decreases ensemble.len() - i,
        ))]
        while i < ensemble.len() {
            let (member, member_zone) = &ensemble[i];
            if i == slot {
                zones.push(zone);
            } else {
                if replacement.keeper.0 == member.keeper.0
                    || same_key(&replacement.key, &member.key)
                {
                    #[cfg(verus_keep_ghost)]
                    proof! {
                        assert(ensemble@[i as int].0.keeper == replacement.keeper
                            || ensemble@[i as int].0.key@ == replacement.key@);
                        assert(candidate.0.keeper == replacement.keeper);
                        assert(candidate.0.key@ == replacement.key@);
                        reveal(spec_fits);
                        if spec_fits(ensemble@, due, candidate, unavailable@) {
                            assert(i != due.spec_slot());
                            assert(ensemble@[i as int].0.keeper != candidate.0.keeper
                                && ensemble@[i as int].0.key@ != candidate.0.key@);
                            assert(false);
                        }
                    }
                    return false;
                }
                zones.push(member_zone);
            }
            i += 1;
        }
        let f = ensemble.len() as u8 / 2;
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(Seq::new(zones@.len(), |i: int| zones@[i]@)
                =~= replacement_zones(ensemble@, slot, zone));
        }
        let domains_ok = replacement_domains_ok(&zones, f);
        spare_is_eligible(false, false, domains_ok)
    }

    // In production `domain_ok` forwards to `domain_by` with this same String
    // equality. The harness mounts `domain_by` with its equality contract.
    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures out == zones_fit(Seq::new(zones@.len(), |i: int| zones@[i]@), f),
    ))]
    fn replacement_domains_ok(zones: &[&Zone], f: u8) -> bool {
        #[cfg(not(verus_keep_ghost))]
        return domain_ok(zones, f);
        #[cfg(verus_keep_ghost)]
        {
            proof_decl! {
                let ghost views = Seq::new(zones@.len(), |i: int| zones@[i]@);
                let ghost model = |i: int, j: int| views[i] == views[j];
            }
            let same_zone = verus_exec_expr!(|i: usize, j: usize| -> (out: bool)
                requires i < zones.len(), j < zones.len(),
                ensures out == model(i as int, j as int),
                { *zones[i] == *zones[j] }
            );
            domain_by(zones.len(), f, same_zone, verus_exec_expr!(Ghost(model)))
        }
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(eq => ensures eq == (left@ == right@)))]
    fn same_key(left: &[u8; 32], right: &[u8; 32]) -> bool {
        let mut i = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant i <= 32, forall|j: int| 0 <= j < i ==> left@[j] == right@[j],
            decreases 32 - i,
        ))]
        while i < 32 {
            if left[i] != right[i] {
                return false;
            }
            i += 1;
        }
        #[cfg(verus_keep_ghost)]
        proof! { assert(left@ =~= right@); }
        true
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
                    &roster.each_ref().map(|(member, zone)| (*member, zone)),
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
