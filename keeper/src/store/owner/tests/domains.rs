//! R88: an owner's pool → domain binding is durable. A reopened owner admits
//! a same-domain reader of another pool with no own-pool traffic after the
//! restart, keeps a conflicting pool refused, and refuses another domain.

use logkeeper_contract::{Caller, DomainId, NodeId, PoolId, Scope};
use logkeeper_proto::{SegRefusal, SegReply};

use super::super::{FeedKeyRange, KeeperId, OwnerJournals};
use super::stream;

const REFUSED: SegReply = SegReply::Refused(SegRefusal::NotInScope);

fn open(path: &std::path::Path) -> OwnerJournals {
    OwnerJournals::open(path, KeeperId(1), Some(stream().scope.cell), Default::default()).unwrap()
}

fn reader(pool: &str, domain: &str) -> Caller {
    Caller {
        key: [0; 32],
        node: NodeId(7),
        scope: Scope {
            pool: PoolId::new(pool).unwrap(),
            ..stream().scope
        },
        domain: Some(DomainId::new(domain).unwrap()),
    }
}

/// `Routes` is a pool-feed read: `NotInScope` iff the caller is out of the
/// feed's scope (an admitted read answers `Busy` here, with no view).
fn routes(journals: &OwnerJournals, caller: &Caller) -> SegReply {
    journals.routing(caller, &stream().scope, &FeedKeyRange::default(), &[])
}

#[test]
fn a_reopened_owner_keeps_its_pool_domains() {
    let directory = tempfile::tempdir().unwrap();
    let own = reader("p1", "d");
    let across = reader("p2", "d");
    let foreign = reader("p2", "other");

    let journals = open(directory.path());
    assert_eq!(routes(&journals, &across), REFUSED, "unknown pool: fail closed");
    assert_ne!(routes(&journals, &own), REFUSED, "own pool reads and teaches the binding");
    assert_ne!(routes(&journals, &across), REFUSED);
    drop(journals);

    // No own-pool traffic after the restart.
    let journals = open(directory.path());
    assert_ne!(routes(&journals, &across), REFUSED, "the binding survives a restart");
    assert_eq!(routes(&journals, &foreign), REFUSED, "another domain stays refused");
    assert_eq!(
        routes(&journals, &Caller { domain: None, ..across.clone() }),
        REFUSED
    );

    // A second, different observation for the pool: refused for good,
    // across a restart too, whatever is observed later.
    assert_ne!(routes(&journals, &reader("p1", "other")), REFUSED, "own pool always reads");
    assert_eq!(routes(&journals, &across), REFUSED);
    drop(journals);
    let journals = open(directory.path());
    assert_eq!(routes(&journals, &across), REFUSED, "a conflict survives a restart");
    assert_ne!(routes(&journals, &own), REFUSED);
    assert_eq!(routes(&journals, &across), REFUSED);
    assert_eq!(routes(&journals, &reader("p2", "other")), REFUSED);
}
