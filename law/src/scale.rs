//! SCALE-v1's rules (`docs/endgame/SCALE-v1.md`): the decisions that keep
//! every operation's cost constant in the size of the cell, as pure
//! functions over scalars. The hashes they rank by (SHA-256 of a node, zone,
//! bucket, nonce or keeper) reach them as the `u64` scores the caller
//! computed.
//!
//! | Law | Function |
//! | --- | --- |
//! | S1/S2/S3 rendezvous rank | [`rendezvous_best`] |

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
}
