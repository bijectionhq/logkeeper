use logkeeper_contract::{Clock, QUORUM, HeadReads, Refusal, Scope, Witnessed};

use super::support::LogHarness;

/// `witness`: keeper-witnessed time with no database, no segment and no
/// write; every answer is a keeper's signature over `(cell, keeper, zone,
/// at_us, nonce)`, a quorum of zones is needed, a replay under another
/// nonce or cell fails, and a scope of another cell is refused.
pub async fn a_witness_is_write_free_signed_and_nonce_bound<H: LogHarness>(harness: &H) {
    let log = harness.node(1);
    let db = harness.db(300);
    let scope = Scope {
        cell: db.cell.clone(),
        pool: db.pool.clone(),
    };
    let nonce = [0x5a; 32];
    let verifier = harness.verifier();
    let witnessed = log.witness(&scope, nonce).await.unwrap();
    let time = &witnessed.time;
    assert!(0 < time.lo && time.lo <= time.hi);
    assert_eq!(time.acks.len(), witnessed.answers.len());
    assert!(Witnessed::zones(&witnessed.answers) >= QUORUM);
    assert_eq!(
        witnessed.check(&scope.cell, &nonce, verifier.as_ref()),
        Ok(time.clone())
    );
    // Nothing was written: the database still has no head.
    assert_eq!(log.head(&db).await, Ok(None));

    // A replay under another nonce, or for another cell, does not verify.
    let other = logkeeper_contract::CellId::new("another-cell").unwrap();
    assert!(witnessed.answers.iter().all(|a| {
        a.verifies(&scope.cell, &nonce, verifier.as_ref())
            && !a.verifies(&scope.cell, &[0xa5; 32], verifier.as_ref())
            && !a.verifies(&other, &nonce, verifier.as_ref())
    }));
    assert_eq!(
        witnessed.check(&scope.cell, &[0xa5; 32], verifier.as_ref()),
        Err(Refusal::Corrupted)
    );
    // A stated time that is not the answers' is refused.
    let mut moved = witnessed.clone();
    moved.time.hi += 1;
    assert_eq!(
        moved.check(&scope.cell, &nonce, verifier.as_ref()),
        Err(Refusal::Corrupted)
    );
    // An answer's clock is bound by its signature.
    let mut forged = witnessed.clone();
    forged.answers[0].at_us += 1;
    let forged = Witnessed::of(forged.answers);
    assert_eq!(
        forged.check(&scope.cell, &nonce, verifier.as_ref()),
        Err(Refusal::Corrupted)
    );
    // One zone is not a quorum.
    let one = Witnessed::of(witnessed.answers[..1].to_vec());
    assert_eq!(
        one.check(&scope.cell, &nonce, verifier.as_ref()),
        Err(Refusal::Unreachable)
    );
    // A duplicated keeper is refused.
    let mut twice = witnessed.answers.clone();
    twice.push(twice[0].clone());
    assert_eq!(
        Witnessed::of(twice).check(&scope.cell, &nonce, verifier.as_ref()),
        Err(Refusal::Corrupted)
    );

    // Any pool of the cell may ask; another cell is refused.
    let elsewhere = harness.outsider().witness(&scope, nonce).await.unwrap();
    assert!(elsewhere.check(&scope.cell, &nonce, verifier.as_ref()).is_ok());
    let foreign = Scope {
        cell: other,
        pool: scope.pool.clone(),
    };
    assert_eq!(
        log.witness(&foreign, nonce).await,
        Err(Refusal::NotInScope)
    );
}
