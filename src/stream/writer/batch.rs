#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

pub(super) struct Batch {
    first: u64,
    end: u64,
}

#[cfg(verus_keep_ghost)]
verus! {
    impl Batch {
        pub closed spec fn first(&self) -> u64 { self.first }
        pub closed spec fn end(&self) -> u64 { self.end }
        pub open spec fn valid(&self) -> bool { self.first() < self.end() }
    }

    pub open spec fn covers(
        batch: &Batch, next: u64, sent_at: u64, count: usize, through: u64,
    ) -> bool {
        batch.first() <= next && next == sent_at && count > 0
            && next as int + count as int <= batch.end()
            && through as int + 1 == next as int + count as int
    }

    pub open spec fn exact_equality<T, F: Fn(&T, &T) -> bool>(asked: Seq<T>, held: Seq<T>, same: F) -> bool {
        &&& forall|i: int| 0 <= i < asked.len() && i < held.len()
            ==> #[trigger] same.requires((&asked[i], &held[i]))
        &&& forall|i: int, equal: bool| 0 <= i < asked.len() && i < held.len()
            && #[trigger] same.ensures((&asked[i], &held[i]), equal) ==> equal == (asked[i] == held[i])
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    ensures out.is_some() == (count > 0 && first as int + count as int <= u64::MAX),
        out matches Some(batch) ==> batch.valid() && batch.first() == first
            && batch.end() as int == first as int + count as int,
))]
pub(super) fn new(first: u64, count: usize) -> Option<Batch> {
    if count == 0 {
        return None;
    }
    Some(Batch { first, end: first.checked_add(count as u64)? })
}

impl Batch {
    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        requires (self.first() as int + index as int) < self.end(),
        ensures out as int == self.first() as int + index as int,
    ))]
    pub(super) fn position(&self, index: usize) -> u64 {
        self.first + index as u64
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures out.is_some() == covers(self, next, sent_at, count, through),
            out matches Some(covered) ==> covered as int == next as int + count as int,
    ))]
    pub(super) fn confirm(&self, next: u64, sent_at: u64, count: usize, through: u64) -> Option<u64> {
        if next < self.first || sent_at != next || count == 0 {
            return None;
        }
        let after = next.checked_add(count as u64)?;
        if after > self.end || through != after - 1 {
            return None;
        }
        Some(after)
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        requires self.valid(),
        ensures out.is_some() == (next == self.end()),
            out matches Some(through) ==> through as int + 1 == self.end(),
    ))]
    pub(super) fn finish(&self, next: u64) -> Option<u64> {
        if next == self.end {
            Some(self.end - 1)
        } else {
            None
        }
    }
}

#[cfg_attr(verus_keep_ghost, verus_spec(out =>
    requires exact_equality(asked@, held@, same),
    ensures out == (asked@ == held@),
))]
pub(super) fn same_run<T>(asked: &[T], held: &[T], same: impl Fn(&T, &T) -> bool) -> bool {
    if asked.len() != held.len() {
        return false;
    }
    let mut index = 0;
    #[cfg_attr(verus_keep_ghost, verus_spec(invariant
        index <= asked@.len() == held@.len(),
        exact_equality(asked@, held@, same),
        forall|i: int| 0 <= i < index ==> #[trigger] asked@[i] == held@[i],
        decreases asked@.len() - index,
    ))]
    while index < asked.len() {
        let requested = &asked[index];
        let retained = &held[index];
        #[cfg(verus_keep_ghost)]
        proof! {
            assert(*requested == asked@[index as int]);
            assert(*retained == held@[index as int]);
        };
        let equal = same(requested, retained);
        #[cfg(verus_keep_ghost)]
        proof! { assert(equal == (asked@[index as int] == held@[index as int])); };
        if !equal {
            return false;
        }
        index += 1;
    }
    #[cfg(verus_keep_ghost)]
    proof! { assert(asked@ =~= held@); };
    true
}

#[test]
fn confirms_only_the_complete_ordered_batch() {
    let batch = new(9, 3).unwrap();
    assert_eq!(batch.position(1), 10);
    assert!(new(u64::MAX, 1).is_none());
    assert_eq!(batch.finish(9), None);
    assert_eq!(batch.confirm(9, 9, 1, 10), None);
    assert_eq!(batch.confirm(9, 10, 2, 11), None);
    assert_eq!(batch.confirm(9, 9, 4, 12), None);
    let after_retry = batch.confirm(9, 9, 2, 10).unwrap();
    assert_eq!(batch.finish(after_retry), None);
    assert_eq!(batch.confirm(after_retry, 10, 1, 10), None);
    let complete = batch.confirm(after_retry, 11, 1, 11).unwrap();
    assert_eq!(batch.finish(complete), Some(11));
}

#[test]
fn retry_requires_the_same_payload_at_every_position() {
    let asked = [b"a", b"b", b"c"];
    assert!(same_run(&asked, &asked, PartialEq::eq));
    assert!(!same_run(&asked, &[b"a", b"x", b"c"], PartialEq::eq));
    assert!(!same_run(&asked, &[b"a", b"c", b"b"], PartialEq::eq));
    assert!(!same_run(&asked, &[b"a", b"b"], PartialEq::eq));
    assert!(!same_run(&asked, &[b"a", b"b", b"c", b"d"], PartialEq::eq));
}
