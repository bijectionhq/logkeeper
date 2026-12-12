//! Placement, hint lookup, keeper admission and witness reuse have costs
//! independent of cell size. These laws are pure functions over scalars.
//! Callers supply the hash-derived scores as `u64` values.
//!
//! | Law | Function |
//! | --- | --- |
//! | S1/S2/S3 rendezvous rank | [`rendezvous_best`] |
//! | S2 power of two choices | [`prefer_second`] |
//! | S3 witness reuse | [`witness_drift`], [`witness_reuse`] |
//! | S6 bucket naming and split | [`bucket_prefix`], [`split_side`], [`child_prefix`], [`split_child`], [`leaf_splits`] |
//! | S6 descent | [`bucket_walk`] |
//! | S6 member lookup | [`member_lookup`], [`MEMBER_LOOKUP_READS`] |
//! | S7 draining | [`placeable`], [`draining_refuses`] |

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

// ---- S6: extendible-hash hint buckets ------------------------------------

/// S6: the width of the hint hash `h(keeper)` (and of a node's target
/// `h(node, zone, i)`) in bits: no bucket is deeper.
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub const HINT_HASH_BITS: u32 = 64;

/// S6: the most bucket reads one walk makes ([`bucket_walk`]): the first
/// read, then at most `HINT_HASH_BITS` ascents and `HINT_HASH_BITS + 1`
/// descents.
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub const MAX_BUCKET_READS: u32 = 2 * HINT_HASH_BITS + 2;

/// S6 member lookup: the most GETs one zone's lookup of a keeper's hint
/// makes. Its path is the law's: first `keeper`'s hint object in its bucket
/// at the zone's cached depth ([`bucket_prefix`] of `h(keeper)`), one GET,
/// the steady state; failing that, the walk to `h(keeper)`'s leaf from that
/// depth ([`bucket_walk`]), whose summary holds the hint.
#[cfg_attr(verus_keep_ghost, verus_verify)]
pub const MEMBER_LOOKUP_READS: u32 = 1 + MAX_BUCKET_READS;

/// S6 member lookup: the bucket depth the direct GET of a keeper's hint
/// object tries, the zone's cached depth (capped at the hash width), and
/// whether a walk follows: iff the object was not found live there.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out.0 == (if cached_depth > 64 { 64 } else { cached_depth }),
    out.1 == !direct_found,
))]
pub fn member_lookup(cached_depth: u32, direct_found: bool) -> (u32, bool) {
    let depth = if cached_depth > HINT_HASH_BITS {
        HINT_HASH_BITS
    } else {
        cached_depth
    };
    (depth, !direct_found)
}

#[cfg(verus_keep_ghost)]
verus! {

/// The top `depth` bits of `hash` (0 at the root).
pub open spec fn prefix_of(hash: u64, depth: u32) -> u64 {
    if depth == 0 { 0 } else { hash >> ((64 - depth) as u64) }
}

/// The bit of `hash` just below a depth-`depth` prefix.
pub open spec fn side_of(hash: u64, depth: u32) -> bool {
    (hash >> ((63 - depth) as u64)) & 1 == 1
}

/// Peeling the last bit of the child gives the parent, including the root.
pub proof fn split_prefix_bits(hash: u64, depth: u32)
    requires
        depth < 64,
    ensures
        prefix_of(hash, depth) < 0x8000_0000_0000_0000u64,
        prefix_of(hash, (depth + 1) as u32) >> 1u64 == prefix_of(hash, depth),
        prefix_of(hash, (depth + 1) as u32)
            == ((prefix_of(hash, depth) << 1u64) | (if side_of(hash, depth) { 1u64 } else { 0u64 })),
{
    let parent = prefix_of(hash, depth);
    let child = prefix_of(hash, (depth + 1) as u32);
    let shift = (63 - depth) as u64;
    assert(child == hash >> shift);
    if depth == 0 {
        assert(child >> 1u64 == parent) by (bit_vector)
            requires parent == 0 && child == hash >> 63u64;
    } else {
        let parent_shift = (64 - depth) as u64;
        assert(child >> 1u64 == parent) by (bit_vector)
            requires shift < 63 && parent_shift == (shift + 1) as u64
                && parent == hash >> parent_shift && child == hash >> shift;
    }
    assert(child >> 1u64 < 0x8000_0000_0000_0000u64) by (bit_vector);
    let side = side_of(hash, depth);
    let bit = if side { 1u64 } else { 0u64 };
    assert(bit == (child & 1u64)) by (bit_vector)
        requires side == (child & 1u64 == 1) && bit == (if side { 1u64 } else { 0u64 });
    assert(((parent << 1u64) | bit) == child) by (bit_vector)
        requires parent == child >> 1u64 && bit == (child & 1u64);
}

/// What a walk has left: ascending, a step down in depth, then the
/// descent; descending, the depth still to go.
pub open spec fn walk_measure(depth: u32, descending: bool) -> int {
    if descending { 64 - depth as int } else { 65 + depth as int }
}

/// One lookup in a bucket walk, shared with the proof of the whole path.
pub open spec fn bucket_walk_action(depth: u32, descending: bool, seen: BucketSeen) -> BucketWalk {
    match seen {
        BucketSeen::Leaf => BucketWalk::Found,
        BucketSeen::Split => if depth < 64 {
            BucketWalk::Read { depth: (depth + 1) as u32, descending: true }
        } else {
            BucketWalk::Empty
        },
        BucketSeen::Missing => if descending || depth == 0 {
            BucketWalk::Empty
        } else {
            BucketWalk::Read { depth: (depth - 1) as u32, descending: false }
        },
    }
}

} // verus!

/// S6: the bucket of depth `depth` that `hash` falls in, named by its
/// prefix: the top `depth` bits of `hash` (0 at the root, depth 0). A
/// bucket's name is `b` and these bits, most significant first.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        depth <= 64,
    ensures
        out == prefix_of(hash, depth),
))]
pub fn bucket_prefix(hash: u64, depth: u32) -> u64 {
    if depth == 0 {
        0
    } else {
        hash >> ((64 - depth) as u64)
    }
}

/// S6: the child a member with hint hash `hash` goes to when its
/// depth-`depth` bucket splits: its bit just below the prefix (`true`:
/// child `b<p>1`, `false`: child `b<p>0`).
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        depth < 64,
    ensures
        out == side_of(hash, depth),
))]
pub fn split_side(hash: u64, depth: u32) -> bool {
    (hash >> ((63 - depth) as u64)) & 1 == 1
}

/// S6: the prefix of the bucket `prefix`'s child on `side`: `prefix`
/// followed by one bit.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        prefix < 0x8000_0000_0000_0000u64,
    ensures
        out == ((prefix << 1u64) | (if side { 1u64 } else { 0u64 })),
        out >> 1u64 == prefix,
))]
pub fn child_prefix(prefix: u64, side: bool) -> u64 {
    #[cfg(verus_keep_ghost)]
    proof! {
        assert((((prefix << 1u64) | (if side { 1u64 } else { 0u64 })) >> 1u64) == prefix)
            by (bit_vector) requires prefix < 0x8000_0000_0000_0000u64;
    }
    (prefix << 1u64) | (if side { 1u64 } else { 0u64 })
}

/// S6, split preserves membership: the child of `hash`'s depth-`depth`
/// bucket that a split sends it to ([`split_side`], [`child_prefix`]) is
/// `hash`'s own bucket at depth `depth + 1`. So every member of a split
/// leaf lands in exactly one child, the one a reader descending along the
/// member's hash reads.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        depth < 64,
    ensures
        out == prefix_of(hash, (depth + 1) as u32),
        out >> 1u64 == prefix_of(hash, depth),
))]
pub fn split_child(hash: u64, depth: u32) -> u64 {
    #[cfg(verus_keep_ghost)]
    proof! {
        split_prefix_bits(hash, depth);
    }
    child_prefix(bucket_prefix(hash, depth), split_side(hash, depth))
}

/// S6: whether a keeper about to write a leaf of `members` hints at depth
/// `depth` splits it instead: more than `max` (`MAX_BUCKET_MEMBERS`, 64)
/// and still room below. A full-depth leaf is written as it is.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (members > max && depth < 64),
))]
pub fn leaf_splits(members: u64, max: u64, depth: u32) -> bool {
    members > max && depth < HINT_HASH_BITS
}

/// S6: what one bucket read of a walk found.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum BucketSeen {
    /// A `Leaf{members}` summary.
    Leaf,
    /// A `Split{depth}` summary naming the depth read.
    Split,
    /// No summary, or one that does not decode or names another depth.
    Missing,
}

/// S6: a walk's next step.
#[derive(Clone, Copy)]
#[cfg_attr(not(verus_keep_ghost), derive(Debug, PartialEq, Eq))]
pub enum BucketWalk {
    /// The bucket read is the target's leaf.
    Found,
    /// Read the target's bucket at `depth` next.
    Read { depth: u32, descending: bool },
    /// No leaf this round: the zone has no root, the trie is at full depth,
    /// or a split's child is not readable yet. Read as empty.
    Empty,
}

/// S6: one step of the walk to a target's leaf. A walk starts at a cached
/// depth (the root at first), ascending. `Leaf`: found. `Split`: descend
/// along the target's next bit (from then on the walk only descends).
/// `Missing` while ascending: ascend one level (a deeper cached depth
/// belongs to another part of the trie, or a split is not visible yet);
/// at the root, or while descending (a split's child is written before
/// the split, so it is only missing in a race), the walk ends empty.
/// Each step lowers [`walk_measure`], so a walk ends within
/// [`MAX_BUCKET_READS`] reads.
#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires
        depth <= 64,
    ensures
        out == bucket_walk_action(depth, descending, seen),
        match out {
            BucketWalk::Read { depth: next, descending: down } => {
                &&& next <= 64
                &&& 0 <= walk_measure(next, down) < walk_measure(depth, descending)
            },
            _ => true,
        },
))]
pub fn bucket_walk(depth: u32, descending: bool, seen: BucketSeen) -> BucketWalk {
    match seen {
        BucketSeen::Leaf => BucketWalk::Found,
        BucketSeen::Split => {
            if depth < HINT_HASH_BITS {
                BucketWalk::Read {
                    depth: depth + 1,
                    descending: true,
                }
            } else {
                BucketWalk::Empty
            }
        }
        BucketSeen::Missing => {
            if descending || depth == 0 {
                BucketWalk::Empty
            } else {
                BucketWalk::Read {
                    depth: depth - 1,
                    descending: false,
                }
            }
        }
    }
}

// ---- S7: draining keepers ------------------------------------------------

/// S7: whether placement may choose a candidate: its hint says `Active`
/// (not `Draining`) and the genesis round has not excluded it.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (active && !excluded),
    !active ==> !out,
))]
pub fn placeable(active: bool, excluded: bool) -> bool {
    active && !excluded
}

/// S7: whether a keeper refuses a genesis as `Draining`: it is draining and
/// does not already hold the segment live (a retried genesis of a segment
/// it created before draining still answers `Created`). The refusal is
/// definite: the keeper records nothing.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures
    out == (draining && !already_live),
))]
pub fn draining_refuses(draining: bool, already_live: bool) -> bool {
    draining && !already_live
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
    /// S6: a bucket is its hash's top bits; a split sends every hash to the
    /// child its next bit names, which is its bucket one level down.
    #[test]
    fn split_preserves_membership_and_names_the_next_level() {
        let hashes = [0u64, 1, 0x8000_0000_0000_0000, u64::MAX, 0x0123_4567_89ab_cdef, 0xfedc_ba98_7654_3210];
        for &hash in &hashes {
            assert_eq!(bucket_prefix(hash, 0), 0);
            assert_eq!(bucket_prefix(hash, 64), hash);
            for depth in 0..64u32 {
                let child = split_child(hash, depth);
                assert_eq!(child, bucket_prefix(hash, depth + 1));
                assert_eq!(child >> 1, bucket_prefix(hash, depth));
                assert_eq!(child & 1 == 1, split_side(hash, depth));
            }
        }
        assert!(leaf_splits(65, 64, 0));
        assert!(!leaf_splits(64, 64, 0));
        assert!(!leaf_splits(65, 64, 64));
    }

    /// S6: the walk ends within `MAX_BUCKET_READS` reads from any cached
    /// depth, whatever each read finds.
    #[test]
    fn a_bucket_walk_terminates_and_finds_the_leaf() {
        assert_eq!(bucket_walk(3, false, BucketSeen::Leaf), BucketWalk::Found);
        assert_eq!(bucket_walk(3, false, BucketSeen::Split), BucketWalk::Read { depth: 4, descending: true });
        assert_eq!(bucket_walk(3, false, BucketSeen::Missing), BucketWalk::Read { depth: 2, descending: false });
        assert_eq!(bucket_walk(3, true, BucketSeen::Missing), BucketWalk::Empty);
        assert_eq!(bucket_walk(0, false, BucketSeen::Missing), BucketWalk::Empty);
        assert_eq!(bucket_walk(64, true, BucketSeen::Split), BucketWalk::Empty);
        // Adversarial: missing while ascending, split once turned, forever.
        for start in [0u32, 1, 10, 64] {
            let (mut depth, mut descending, mut reads) = (start, false, 1u32);
            loop {
                let seen = if descending { BucketSeen::Split } else { BucketSeen::Missing };
                let seen = if !descending && depth == start / 2 { BucketSeen::Split } else { seen };
                match bucket_walk(depth, descending, seen) {
                    BucketWalk::Read { depth: d, descending: down } => {
                        depth = d;
                        descending = down;
                        reads += 1;
                    }
                    _ => break,
                }
            }
            assert!(reads <= MAX_BUCKET_READS, "{start}: {reads}");
        }
    }

    #[test]
    fn a_draining_keeper_is_not_placeable_and_refuses_new_segments() {
        assert!(placeable(true, false));
        assert!(!placeable(false, false));
        assert!(!placeable(true, true));
        assert!(draining_refuses(true, false));
        assert!(!draining_refuses(true, true));
        assert!(!draining_refuses(false, false));
    }
}
