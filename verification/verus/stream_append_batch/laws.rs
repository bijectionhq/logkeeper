use vstd::prelude::*;

use super::production::{self, Batch, covers};

verus! {
    spec fn agrees(
        submitted: Seq<Seq<u8>>, retained: Map<int, Seq<u8>>, first: int, from: int, to: int,
    ) -> bool {
        forall|at: int| from <= at < to ==>
            #[trigger] retained.dom().contains(at) && retained[at] == submitted[at - first]
    }

    proof fn extend_exact_payload_agreement(
        batch: &Batch, next: u64, sent_at: u64, count: usize, through: u64,
        submitted: Seq<Seq<u8>>, retained: Map<int, Seq<u8>>,
    )
        requires
            covers(batch, next, sent_at, count, through),
            agrees(submitted, retained, batch.first() as int, batch.first() as int, next as int),
            agrees(submitted, retained, batch.first() as int, sent_at as int, through as int + 1),
        ensures
            agrees(submitted, retained, batch.first() as int, batch.first() as int, next as int + count as int),
    {
        assert forall|at: int| batch.first() as int <= at < next as int + count as int implies
            #[trigger] retained.dom().contains(at) && retained[at] == submitted[at - batch.first() as int] by {
            if at < next {
                assert(retained.dom().contains(at));
            } else {
                assert(retained.dom().contains(at));
            }
        }
    }

    proof fn complete_batch_agrees_at_every_submitted_position(
        batch: &Batch, submitted: Seq<Seq<u8>>, retained: Map<int, Seq<u8>>, next: u64,
    )
        requires
            batch.valid(), next == batch.end(),
            submitted.len() == batch.end() as int - batch.first() as int,
            agrees(submitted, retained, batch.first() as int, batch.first() as int, next as int),
        ensures forall|index: int| 0 <= index < submitted.len() ==>
            #[trigger] retained.dom().contains(batch.first() as int + index)
                && retained[batch.first() as int + index] == submitted[index],
    {
        assert forall|index: int| 0 <= index < submitted.len() implies
            #[trigger] retained.dom().contains(batch.first() as int + index)
                && retained[batch.first() as int + index] == submitted[index] by {
            let at = batch.first() as int + index;
            assert(batch.first() as int <= at < next as int);
            assert(retained.dom().contains(at));
        }
    }

    fn retry_then_admission_cover_all_the_positions() {
        let batch = production::new(54, 4).unwrap();
        let interior = batch.position(2);
        assert(interior == 56);
        let after_retry = batch.confirm(54, 54, 3, 56).unwrap();
        let wrong_tail = batch.confirm(54, 54, 3, 57);
        let skipped = batch.confirm(54, 55, 2, 56);
        let incomplete = batch.finish(after_retry);
        let complete = batch.confirm(after_retry, 57, 1, 57).unwrap();
        let finished = batch.finish(complete);
        assert(after_retry == 57 && wrong_tail.is_none() && skipped.is_none());
        assert(incomplete.is_none() && complete == 58 && finished == Some(57));
    }
}
