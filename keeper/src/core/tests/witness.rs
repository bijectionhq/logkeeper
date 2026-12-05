use logkeeper_contract::Zone;
use std::sync::Arc;

use logkeeper_contract::{CellId, KeeperId};
use logkeeper_proto::{SegRefusal, SegReply};
use logkeeper_testkit::TestIdentities;

use logkeeper_contract::MAX_WITNESS_STEP;

use crate::{KeeperIdentity, WitnessSigner};
use super::caller;

#[test]
fn a_witness_is_signed_for_the_keepers_own_cell_only_and_touches_nothing() {
    let ids = Arc::new(TestIdentities::new());
    let c1 = CellId::new("c1").unwrap();
    let mut bare = WitnessSigner::new(
        KeeperIdentity::signed(Zone::new("a").unwrap(), None, Arc::new(ids.issue(KeeperId(1))), ids.clone()), None,
    );
    assert_eq!(
        bare.witness(&caller(1, "p1"), &c1, &[1; 32], 0, 5),
        SegReply::Refused(SegRefusal::NotInScope)
    );
    let mut anonymous = WitnessSigner::new(KeeperIdentity::unsigned(KeeperId(1), Zone::new("a").unwrap(), Some(c1.clone())), None);
    assert_eq!(
        anonymous.witness(&caller(1, "p1"), &c1, &[1; 32], 0, 5),
        SegReply::Refused(SegRefusal::NotFound)
    );

    let mut signer = WitnessSigner::new(
        KeeperIdentity::signed(Zone::new("a").unwrap(), Some(c1.clone()), Arc::new(ids.issue(KeeperId(1))), ids.clone()), None,
    );
    let reply = signer.witness(&caller(1, "control"), &c1, &[1; 32], 0, 1_234_567);
    let SegReply::Witnessed(answer) = reply else {
        panic!("expected a witness, got {reply:?}");
    };
    assert_eq!((answer.keeper, answer.zone.as_str(), answer.at_us), (KeeperId(1), "a", 1_234_567));
    assert!(answer.verifies(&c1, &[1; 32], ids.as_ref()));
    assert!(!answer.verifies(&c1, &[2; 32], ids.as_ref()));

    // A caller of another cell, or naming another cell, is refused.
    let c2 = CellId::new("c2").unwrap();
    let mut foreign = caller(1, "p1");
    foreign.scope.cell = c2.clone();
    for (who, cell) in [(&foreign, &c2), (&foreign, &c1), (&caller(1, "p1"), &c2)] {
        assert_eq!(
            signer.witness(who, cell, &[1; 32], 0, 5),
            SegReply::Refused(SegRefusal::NotInScope)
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
    let keeper = |last| WitnessSigner::new(
        KeeperIdentity::signed(Zone::new("a").unwrap(), Some(c1.clone()), Arc::new(ids.issue(KeeperId(1))), ids.clone()),
        last,
    );
    let step_us = i64::try_from(MAX_WITNESS_STEP.as_micros()).unwrap();
    let ask = |k: &mut WitnessSigner, now_ms: u64, wall_us: i64| {
        match k.witness(&caller(1, "control"), &c1, &[1; 32], now_ms, wall_us) {
            SegReply::Witnessed(answer) => Ok(answer.at_us),
            SegReply::Refused(refusal) => Err(refusal),
            other => panic!("unexpected {other:?}"),
        }
    };
    let base = 1_800_000_000_000_000;
    let mut k = keeper(None);
    assert_eq!(ask(&mut k, 0, base), Ok(base));
    // A clock that went backwards signs the last value.
    assert_eq!(ask(&mut k, 1, base - 60_000_000), Ok(base));
    assert_eq!(k.last(), Some(base));
    // Forward within the step bound signs the clock.
    assert_eq!(ask(&mut k, 2, base + step_us), Ok(base + step_us));
    // A jump beyond it refuses and changes nothing.
    let wild = base + step_us + 2 * step_us;
    assert_eq!(ask(&mut k, 3, wild), Err(SegRefusal::Unavailable));
    assert_eq!(k.last(), Some(base + step_us));
    // Monotonic time elapsed widens the bound: an idle keeper is not stuck.
    let idle_ms = u64::try_from(2 * step_us / 1000).unwrap();
    assert_eq!(ask(&mut k, 3 + idle_ms, wild), Ok(wild));

    // A restart restores the last signed time: a clock behind it signs it.
    let mut restarted = keeper(k.last());
    assert_eq!(ask(&mut restarted, 0, base), Ok(wild));
    // The bound then applies from the restarted keeper's first signature.
    assert_eq!(
        ask(&mut restarted, 1, wild + 2 * step_us),
        Err(SegRefusal::Unavailable)
    );
}
