use std::sync::Arc;

use logkeeper_contract::{CellId, KeeperId};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use logkeeper_testkit::TestIdentities;

use super::super::{MAX_WITNESS_STEP, Segments};
use super::caller;

#[test]
fn a_witness_is_signed_for_the_keepers_own_cell_only_and_touches_nothing() {
    let ids = Arc::new(TestIdentities::new());
    let c1 = CellId::new("c1").unwrap();
    let witness = |cell: &CellId, nonce: u8| SegRequest::Witness {
        cell: cell.clone(),
        nonce: [nonce; 32],
    };
    // A keeper that knows no cell, or has no identity, answers nothing.
    let mut bare = Segments::new(KeeperId(1), "a", 1_000, 16).with_identity(Arc::new(ids.issue(KeeperId(1))));
    assert_eq!(
        bare.step_witnessed(&caller(1, "p1"), 0, 5, witness(&c1, 1)).0,
        SegReply::Refused(SegRefusal::NotInScope)
    );
    let mut anonymous = Segments::new(KeeperId(1), "a", 1_000, 16).with_cell(c1.clone());
    assert_eq!(
        anonymous.step_witnessed(&caller(1, "p1"), 0, 5, witness(&c1, 1)).0,
        SegReply::Refused(SegRefusal::NotFound)
    );

    let mut k = Segments::new(KeeperId(1), "a", 1_000, 16)
        .with_identity(Arc::new(ids.issue(KeeperId(1))))
        .with_cell(c1.clone());
    let (reply, events) = k.step_witnessed(&caller(1, "control"), 0, 1_234_567, witness(&c1, 1));
    assert!(events.is_empty());
    let SegReply::Witnessed(answer) = reply else {
        panic!("expected a witness, got {reply:?}");
    };
    assert_eq!((answer.keeper, answer.zone.as_str(), answer.at_us), (KeeperId(1), "a", 1_234_567));
    assert!(answer.verifies(&c1, &[1; 32], ids.as_ref()));
    assert!(!answer.verifies(&c1, &[2; 32], ids.as_ref()));
    assert!(k.list().is_empty());

    // A caller of another cell, or naming another cell, is refused.
    let c2 = CellId::new("c2").unwrap();
    let mut foreign = caller(1, "p1");
    foreign.scope.cell = c2.clone();
    for (who, cell) in [(&foreign, &c2), (&foreign, &c1), (&caller(1, "p1"), &c2)] {
        assert_eq!(
            k.step_witnessed(who, 0, 5, witness(cell, 1)),
            (SegReply::Refused(SegRefusal::NotInScope), Vec::new())
        );
    }
}

/// The signed witness time is monotone per keeper: a clock that goes
/// backwards signs the last value; one that jumps more than
/// `MAX_WITNESS_STEP` past it (beyond the monotonic time elapsed)
/// refuses `SegRefusal::Unavailable`; the restored last value bounds a restart.
#[test]
fn witness_time_never_goes_backwards_and_refuses_a_wild_jump() {
    let ids = Arc::new(TestIdentities::new());
    let c1 = CellId::new("c1").unwrap();
    let keeper = || {
        Segments::new(KeeperId(1), "a", 1_000, 16)
            .with_identity(Arc::new(ids.issue(KeeperId(1))))
            .with_cell(c1.clone())
    };
    let step_us = i64::try_from(MAX_WITNESS_STEP.as_micros()).unwrap();
    let ask = |k: &mut Segments, now_ms: u64, wall_us: i64| {
        let request = SegRequest::Witness {
            cell: c1.clone(),
            nonce: [1; 32],
        };
        match k.step_witnessed(&caller(1, "control"), now_ms, wall_us, request) {
            (SegReply::Witnessed(answer), events) => {
                assert!(events.is_empty());
                Ok(answer.at_us)
            }
            (SegReply::Refused(refusal), _) => Err(refusal),
            (other, _) => panic!("unexpected {other:?}"),
        }
    };
    let base = 1_800_000_000_000_000;
    let mut k = keeper();
    assert_eq!(ask(&mut k, 0, base), Ok(base));
    // A clock that went backwards signs the last value.
    assert_eq!(ask(&mut k, 1, base - 60_000_000), Ok(base));
    assert_eq!(k.witness_last(), Some(base));
    // Forward within the step bound signs the clock.
    assert_eq!(ask(&mut k, 2, base + step_us), Ok(base + step_us));
    // A jump beyond it refuses and changes nothing.
    let wild = base + step_us + 2 * step_us;
    assert_eq!(ask(&mut k, 3, wild), Err(SegRefusal::Unavailable));
    assert_eq!(k.witness_last(), Some(base + step_us));
    // Monotonic time elapsed widens the bound: an idle keeper is not stuck.
    let idle_ms = u64::try_from(2 * step_us / 1000).unwrap();
    assert_eq!(ask(&mut k, 3 + idle_ms, wild), Ok(wild));

    // A restart restores the last signed time: a clock behind it signs it.
    let mut restarted = keeper().with_witness_last(k.witness_last());
    assert_eq!(ask(&mut restarted, 0, base), Ok(wild));
    // The bound then applies from the restarted keeper's first signature.
    assert_eq!(
        ask(&mut restarted, 1, wild + 2 * step_us),
        Err(SegRefusal::Unavailable)
    );
}
