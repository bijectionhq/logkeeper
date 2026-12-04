//! SCALE-v1's rules (`docs/endgame/SCALE-v1.md`): the decisions that keep
//! every operation's cost constant in the size of the cell, as pure
//! functions over scalars. The hashes they rank by (SHA-256 of a node, zone,
//! bucket, nonce or keeper) reach them as the `u64` scores the caller
//! computed.
//!
//! | Law | Function |
//! | --- | --- |
//! | S1/S2/S3 rendezvous rank | [`rendezvous_best`] |
//! | S2 power of two choices | [`prefer_second`] |
//! | S3 witness reuse | [`witness_drift`], [`witness_reuse`] |

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

// ---- Rendezvous rank ------------------------------------------------------

/// S1, S2, S3: the rendezvous winner among the scores not yet `taken`: the
/// index of the greatest, the lowest index among equals. Calling it again
/// with the winner taken gives the next-ranked, so a caller takes the top
/// `k` of `n` in `k` passes (a node's buckets per zone, a zone's two
/// placement candidates, the witness's zones and keepers) without sorting.
/// An index past `taken` counts as not taken. `None` iff every score is
/// taken.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        taken@.len() == scores@.len(),
    ensures
        match out {
            None => forall|i: int| 0 <= i < scores@.len() ==> taken@[i],
            Some(w) => {
                &&& w < scores@.len()
                &&& !taken@[w as int]
                &&& forall|i: int| 0 <= i < scores@.len() && !taken@[i]
                    ==> scores@[i] <= scores@[w as int]
                &&& forall|i: int| 0 <= i < w && !taken@[i]
                    ==> scores@[i] < scores@[w as int]
            },
        }
))]
pub fn rendezvous_best(scores: &[u64], taken: &[bool]) -> Option<usize> {
    let mut best: Option<usize> = None;
    let mut i: usize = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(
        invariant
            i <= scores@.len(),
            taken@.len() == scores@.len(),
            match best {
                None => forall|k: int| 0 <= k < i ==> taken@[k],
                Some(w) => {
                    &&& w < i
                    &&& !taken@[w as int]
                    &&& forall|k: int| 0 <= k < i && !taken@[k] ==> scores@[k] <= scores@[w as int]
                    &&& forall|k: int| 0 <= k < w && !taken@[k] ==> scores@[k] < scores@[w as int]
                },
            },
        decreases scores@.len() - i,
    ))]
    while i < scores.len() {
        let free = i >= taken.len() || !taken[i];
        if free {
            let better = match best {
                Some(w) => scores[i] > scores[w],
                None => true,
            };
            if better {
                best = Some(i);
            }
        }
        i += 1;
    }
    best
}

// ---- S2: power of two choices --------------------------------------------

/// S2: of a zone's two top rendezvous candidates, whether placement takes
/// the second: iff its `load / capacity` is strictly below the first's
/// (cross-multiplied, no division, no overflow). A capacity of 0 counts as
/// fully loaded; ties, both at capacity 0 included, keep the first, the
/// higher-ranked.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (if capacity_a == 0 {
        capacity_b != 0
    } else if capacity_b == 0 {
        false
    } else {
        (load_b as int) * (capacity_a as int) < (load_a as int) * (capacity_b as int)
    }),
    capacity_b == 0 ==> !out,
))]
pub fn prefer_second(load_a: u64, capacity_a: u64, load_b: u64, capacity_b: u64) -> bool {
    if capacity_a == 0 {
        capacity_b != 0
    } else if capacity_b == 0 {
        false
    } else {
        #[cfg(verus_keep_ghost)]
        proof! {
            let max = u64::MAX as int;
            vstd::arithmetic::mul::lemma_mul_nonnegative(load_b as int, capacity_a as int);
            vstd::arithmetic::mul::lemma_mul_nonnegative(load_a as int, capacity_b as int);
            vstd::arithmetic::mul::lemma_mul_upper_bound(load_b as int, max, capacity_a as int, max);
            vstd::arithmetic::mul::lemma_mul_upper_bound(load_a as int, max, capacity_b as int, max);
            assert((u64::MAX as int) * (u64::MAX as int) <= u128::MAX as int) by (compute);
        }
        (load_b as u128) * (capacity_a as u128) < (load_a as u128) * (capacity_b as u128)
    }
}

// ---- S3: witness reuse ----------------------------------------------------

#[cfg(verus_keep_ghost)]
verus! {

/// The drift bound over `elapsed_us` at `drift_ppm`: `ceil(elapsed × ppm / 10^6)`.
pub open spec fn drift_bound(elapsed_us: u64, drift_ppm: u64) -> int {
    (elapsed_us as int * drift_ppm as int + 999_999) / 1_000_000
}

} // verus!

/// S3: how far a reused witness interval widens at each end after
/// `elapsed_us` of local monotonic time: `ceil(elapsed × drift_ppm / 10^6)`,
/// at most `elapsed_us` for `drift_ppm <= 10^6`.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        drift_ppm <= 1_000_000,
    ensures
        out as int == drift_bound(elapsed_us, drift_ppm),
        out <= elapsed_us,
))]
pub fn witness_drift(elapsed_us: u64, drift_ppm: u64) -> u64 {
    #[cfg(verus_keep_ghost)]
    proof! {
        use vstd::arithmetic::div_mod::{
            lemma_div_is_ordered, lemma_div_pos_is_pos, lemma_fundamental_div_mod_converse,
        };
        use vstd::arithmetic::mul::{lemma_mul_inequality, lemma_mul_nonnegative};

        let elapsed = elapsed_us as int;
        let ppm = drift_ppm as int;
        let scale = 1_000_000int;
        let numerator = elapsed * ppm + (scale - 1);
        let upper = elapsed * scale + (scale - 1);
        lemma_mul_nonnegative(elapsed, ppm);
        lemma_mul_inequality(ppm, scale, elapsed);
        assert(0 <= numerator <= upper);
        assert(upper <= (u64::MAX as int) * 1_000_000 + 999_999);
        assert((u64::MAX as int) * 1_000_000 + 999_999 <= u128::MAX as int) by (compute);
        lemma_fundamental_div_mod_converse(upper, scale, elapsed, scale - 1);
        lemma_div_is_ordered(numerator, upper, scale);
        lemma_div_pos_is_pos(numerator, scale);
        assert(0 <= numerator / scale <= elapsed);
    }
    ((elapsed_us as u128 * drift_ppm as u128 + 999_999) / 1_000_000) as u64
}

/// S3: a reused witness interval, µs since the Unix epoch.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub struct WitnessWindow {
    pub lo: i64,
    pub hi: i64,
}

/// S3: the interval `{lo, hi}` witnessed at local monotonic `t0`, reused at
/// `t0 + elapsed_us`: both ends move by the elapsed time and widen by its
/// drift bound `d` ([`witness_drift`]), `lo` down and `hi` up, never a bare
/// shift: `{lo + elapsed − d, hi + elapsed + d}`. An erasure deadline reads
/// the lower bound and a deadline-margin incident the upper, so each stays
/// on its safe side. Reuse is refused (`None`: ask the keepers again) when
/// `lo > hi`, when `elapsed_us > reuse_us` (`WITNESS_REUSE`), when the upper
/// bound would move by more than `max_step_us` (`MAX_WITNESS_STEP`) or the
/// widened interval would be wider than it, or when an end leaves `i64`.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        drift_ppm <= 1_000_000,
    ensures
        match out {
            None => !(lo <= hi && elapsed_us <= reuse_us
                && elapsed_us as int + drift_bound(elapsed_us, drift_ppm) <= max_step_us as int
                && (hi as int - lo as int) + 2 * drift_bound(elapsed_us, drift_ppm) <= max_step_us as int
                && hi as int + elapsed_us as int + drift_bound(elapsed_us, drift_ppm) <= i64::MAX as int),
            Some(w) => {
                &&& lo <= hi
                &&& elapsed_us <= reuse_us
                &&& w.lo as int == lo as int + elapsed_us as int - drift_bound(elapsed_us, drift_ppm)
                &&& w.hi as int == hi as int + elapsed_us as int + drift_bound(elapsed_us, drift_ppm)
                &&& lo <= w.lo
                &&& w.lo <= w.hi
                &&& w.hi as int - hi as int <= max_step_us as int
                &&& w.hi as int - w.lo as int <= max_step_us as int
            },
        }
))]
pub fn witness_reuse(
    lo: i64,
    hi: i64,
    elapsed_us: u64,
    reuse_us: u64,
    drift_ppm: u64,
    max_step_us: u64,
) -> Option<WitnessWindow> {
    if lo > hi || elapsed_us > reuse_us {
        return None;
    }
    let drift = witness_drift(elapsed_us, drift_ppm) as i128;
    let elapsed = elapsed_us as i128;
    let new_lo = lo as i128 + elapsed - drift;
    let new_hi = hi as i128 + elapsed + drift;
    if elapsed + drift > max_step_us as i128
        || new_hi - new_lo > max_step_us as i128
        || new_hi > i64::MAX as i128
    {
        return None;
    }
    #[cfg(verus_keep_ghost)]
    proof! {
        assert(lo as int <= new_lo as int <= new_hi as int);
        assert(i64::MIN as int <= new_lo as int <= i64::MAX as int);
        assert(i64::MIN as int <= new_hi as int <= i64::MAX as int);
    }
    Some(WitnessWindow {
        lo: new_lo as i64,
        hi: new_hi as i64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The winner is the greatest free score, the lowest index among
    /// equals; taking winners in turn walks the ranking. Exhaustive over
    /// small inputs.
    #[test]
    fn rendezvous_best_walks_the_ranking() {
        assert_eq!(rendezvous_best(&[], &[]), None);
        assert_eq!(rendezvous_best(&[5], &[true]), None);
        assert_eq!(rendezvous_best(&[3, 9, 9, 1], &[false; 4]), Some(1));
        assert_eq!(rendezvous_best(&[3, 9, 9, 1], &[false, true, false, false]), Some(2));
        // Missing `taken` entries count as free.
        assert_eq!(rendezvous_best(&[3, 9], &[]), Some(1));
        let values = [0u64, 1, 7, u64::MAX];
        for n in 1..=4u32 {
            for code in 0..values.len().pow(n) {
                let mut c = code;
                let scores: Vec<u64> = (0..n)
                    .map(|_| {
                        let v = values[c % values.len()];
                        c /= values.len();
                        v
                    })
                    .collect();
                let mut expected: Vec<usize> = (0..scores.len()).collect();
                expected.sort_by(|a, b| scores[*b].cmp(&scores[*a]).then(a.cmp(b)));
                let mut taken = vec![false; scores.len()];
                let mut walked = Vec::new();
                while let Some(w) = rendezvous_best(&scores, &taken) {
                    assert!(!taken[w]);
                    taken[w] = true;
                    walked.push(w);
                }
                assert_eq!(walked, expected, "{scores:?}");
            }
        }
    }

    #[test]
    fn prefer_second_takes_the_strictly_less_loaded() {
        assert!(!prefer_second(1, 10, 1, 10), "a tie keeps the first");
        assert!(prefer_second(5, 10, 4, 10));
        assert!(!prefer_second(4, 10, 5, 10));
        // Ratios, not raw loads: 3/4 > 5/10.
        assert!(prefer_second(3, 4, 5, 10));
        assert!(prefer_second(0, 0, 9, 10), "capacity 0 is fully loaded");
        assert!(!prefer_second(9, 10, 0, 0));
        assert!(!prefer_second(0, 0, 0, 0));
        assert!(!prefer_second(u64::MAX, u64::MAX, u64::MAX, u64::MAX));
        assert!(prefer_second(u64::MAX, 1, u64::MAX - 1, 1));
    }

    #[test]
    fn witness_drift_rounds_up_and_stays_below_elapsed() {
        assert_eq!(witness_drift(0, 1_000), 0);
        assert_eq!(witness_drift(1, 1_000), 1);
        assert_eq!(witness_drift(900_000, 1_000), 900);
        assert_eq!(witness_drift(1_000_000, 1_000), 1_000);
        assert_eq!(witness_drift(u64::MAX, 1_000_000), u64::MAX);
        assert_eq!(witness_drift(u64::MAX, 0), 0);
    }

    /// S3: both ends widen by the drift bound around the elapsed time (lo
    /// down, hi up), the window is monotone in the elapsed time, and reuse
    /// stops past `reuse` or `max_step`.
    #[test]
    fn witness_reuse_widens_both_ends_within_the_window() {
        let (reuse, ppm, step) = (1_000_000u64, 1_000u64, 600_000_000u64);
        let w = witness_reuse(100, 150, 900_000, reuse, ppm, step).unwrap();
        assert_eq!(w, WitnessWindow { lo: 100 + 900_000 - 900, hi: 150 + 900_000 + 900 });
        // A fresh interval at t + 0.9 s on clocks that ran with local time
        // lies inside the reused one.
        let fresh = (100 + 900_000, 150 + 900_000);
        assert!(w.lo <= fresh.0 && fresh.1 <= w.hi);
        assert_eq!(witness_reuse(100, 150, 0, reuse, ppm, step), Some(WitnessWindow { lo: 100, hi: 150 }));
        // Past the reuse window, or an inverted interval: ask again.
        assert_eq!(witness_reuse(100, 150, reuse + 1, reuse, ppm, step), None);
        assert_eq!(witness_reuse(150, 100, 0, reuse, ppm, step), None);
        // Never beyond the step: neither the move of `hi` nor the width.
        assert_eq!(witness_reuse(0, 10, 1_000, u64::MAX, ppm, 1_000), None);
        assert_eq!(witness_reuse(0, 999, 1, u64::MAX, ppm, 1_000), None);
        assert!(witness_reuse(0, 998, 1, u64::MAX, ppm, 1_000).is_some());
        assert_eq!(witness_reuse(0, i64::MAX, 1, u64::MAX, ppm, u64::MAX), None);
        // Monotone in the elapsed time, and the width never shrinks.
        let mut previous: Option<WitnessWindow> = None;
        for elapsed in (0..=reuse).step_by(12_345) {
            let w = witness_reuse(-5, 5, elapsed, reuse, ppm, step).unwrap();
            assert!(w.lo >= -5 && w.lo <= w.hi && w.hi - w.lo <= step as i64);
            if let Some(p) = previous {
                assert!(p.lo <= w.lo && p.hi <= w.hi && p.hi - p.lo <= w.hi - w.lo);
            }
            previous = Some(w);
        }
    }
}
