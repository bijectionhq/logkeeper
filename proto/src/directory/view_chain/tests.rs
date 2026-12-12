use std::{
    collections::BTreeMap,
    future::Future,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    task::{Context, Poll, Waker},
};

use logkeeper_contract::{BoxFuture, CellId, FeedKeyRange, KeeperId, PoolId, SourceIncarnation};
use logkeeper_testkit::TestIdentities;

use super::*;
use crate::directory::view::RangeId;
use crate::directory::view_lease::KeeperLease;
use crate::{HintState, KeeperHint, KeeperPresence};

type PublishSuccessor = Box<dyn FnOnce(ViewLink) -> SignedView + Send>;

#[derive(Default)]
struct Registers {
    values: Mutex<BTreeMap<String, (Bytes, Tag)>>,
    delta_reads: AtomicUsize,
    conditional_reads: AtomicUsize,
    fail_head_once: AtomicBool,
    lose_head_reply_once: AtomicBool,
    helper_wins_cas_once: AtomicBool,
    helper_publishes_successor: Mutex<Option<PublishSuccessor>>,
}

impl Objects for Registers {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        Box::pin(async move {
            if key.contains("/v/") {
                self.delta_reads.fetch_add(1, Ordering::Relaxed);
            }
            Ok(self.values.lock().unwrap().get(key).cloned())
        })
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        Box::pin(async move {
            let mut values = self.values.lock().unwrap();
            let current = values.get(key).map_or(Condition::Absent, |(_, tag)| {
                Condition::Matches(tag.clone())
            });
            if condition != current {
                return Err(RegisterError::Lost);
            }
            let head = key.ends_with("/head");
            if head && self.fail_head_once.swap(false, Ordering::Relaxed) {
                return Err(RegisterError::Busy);
            }
            if head && let Some(successor) = self.helper_publishes_successor.lock().unwrap().take()
            {
                let (tip, anchor) = decode_head(&bytes).unwrap();
                let next = successor(tip);
                let prefix = key.strip_suffix("/head").unwrap();
                let delta = Bytes::from(next.bytes());
                let delta_tag = Tag(format!("{:02x?}", logkeeper_contract::root_digest(&delta)));
                assert!(
                    values
                        .insert(
                            format!("{prefix}/v/{}", next.link().epoch),
                            (delta, delta_tag)
                        )
                        .is_none()
                );
                let head = Bytes::from(encode_head(next.link(), anchor));
                let head_tag = Tag(format!("{:02x?}", logkeeper_contract::root_digest(&head)));
                values.insert(key.into(), (head, head_tag));
                return Err(RegisterError::Lost);
            }
            let tag = Tag(format!("{:02x?}", logkeeper_contract::root_digest(&bytes)));
            values.insert(key.into(), (bytes, tag.clone()));
            if head && self.lose_head_reply_once.swap(false, Ordering::Relaxed) {
                return Err(RegisterError::Ambiguous);
            }
            if head && self.helper_wins_cas_once.swap(false, Ordering::Relaxed) {
                return Err(RegisterError::Lost);
            }
            Ok(tag)
        })
    }
    fn get_if_changed<'a>(
        &'a self,
        key: &'a str,
        known: Option<&'a Tag>,
    ) -> BoxFuture<'a, Result<TaggedObject, RegisterError>> {
        Box::pin(async move {
            self.conditional_reads.fetch_add(1, Ordering::Relaxed);
            Ok(match self.get(key).await? {
                None => TaggedObject::Missing,
                Some((_, tag)) if known == Some(&tag) => TaggedObject::Unchanged,
                Some((bytes, tag)) => TaggedObject::Changed(bytes, tag),
            })
        })
    }
}

fn run<T>(future: impl Future<Output = T>) -> T {
    match std::pin::pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("the in-memory object store does not suspend"),
    }
}

const A: KeeperId = KeeperId(1);
const B: KeeperId = KeeperId(2);

fn scope() -> Scope {
    Scope {
        cell: CellId::new("cell").unwrap(),
        pool: PoolId::new("pool").unwrap(),
    }
}

fn member(keeper: KeeperId, epoch: u64) -> SourceIncarnation {
    SourceIncarnation {
        keeper,
        incarnation: u128::from(epoch) << 64,
    }
}

fn birth(keeper: KeeperId) -> ViewChanges {
    ViewChanges {
        join: vec![member(keeper, 1)],
        open: vec![RangeId {
            bounds: FeedKeyRange::default(),
            birth: 1,
        }],
        ..ViewChanges::default()
    }
}

fn grant(
    directory: &LeaseDirectory,
    objects: &Registers,
    identities: &TestIdentities,
    signer: &dyn IdentitySigner,
    epoch: u64,
    renewed_ms: u64,
) -> KeeperLease {
    let lease = KeeperLease {
        member: member(KeeperId(signer.node().0), epoch),
        store_generation: 99,
        renewed_ms,
        ttl_ms: 100,
        drift_ms: 7,
    };
    let presence = publish(objects, identities, signer, &lease, u128::from(epoch)).unwrap();
    run(directory.admit(
        objects,
        signer,
        identities,
        lease.member,
        &presence,
        renewed_ms,
    ))
    .unwrap();
    lease
}

fn publish(
    objects: &Registers,
    identities: &TestIdentities,
    signer: &dyn IdentitySigner,
    lease: &KeeperLease,
    session: u128,
) -> Result<KeeperPresence, RegisterError> {
    let hint = KeeperHint::of(
        lease.member.keeper,
        logkeeper_contract::Zone::new("a").unwrap(),
        ["127.0.0.1:5448"],
        HintState::Active,
        lease.deadline_ms(),
        1,
    );
    run(KeeperPresence::publish(
        objects,
        &scope().cell,
        hint,
        session,
        lease.store_generation,
        lease.renewed_ms,
        lease.drift_ms,
        signer,
        identities,
    ))
}

#[test]
fn a_competing_proposer_finishes_the_winning_record_after_a_crash_before_head_cas() {
    let scope = scope();
    let identities = TestIdentities::new();
    let reserved = PoolId::new(PoolId::KEEPERS).unwrap();
    let a = identities.issue_node(A, scope.cell.clone(), reserved.clone());
    let b = identities.issue_node(B, scope.cell.clone(), reserved);
    let objects = Registers::default();
    let leases = LeaseDirectory::new(scope.clone());
    grant(&leases, &objects, &identities, &a, 1, 1);
    grant(&leases, &objects, &identities, &b, 1, 2);
    let mut left = ViewFollower::new(scope.clone());
    let mut right = ViewFollower::new(scope);
    objects.fail_head_once.store(true, Ordering::Relaxed);
    assert_eq!(
        run(left.propose(&objects, &a, &identities, left.position(), 1, birth(A))),
        Err(RegisterError::Busy)
    );
    assert_eq!(left.position(), ViewLink::default());
    assert_eq!(
        run(right.refresh(&objects, &identities)),
        Ok(ViewUpdate::Unchanged)
    );

    objects.lose_head_reply_once.store(true, Ordering::Relaxed);
    assert_eq!(
        run(right.propose(&objects, &b, &identities, right.position(), 2, birth(B))),
        Ok(false)
    );
    assert_eq!(
        run(left.refresh(&objects, &identities)),
        Ok(ViewUpdate::Advanced)
    );
    assert_eq!(left.current().members, vec![member(A, 1)]);
    assert_eq!(left.position(), right.position());
    assert_eq!(
        run(left.propose(&objects, &a, &identities, ViewLink::default(), 3, birth(A))),
        Ok(true)
    );
    assert_eq!(left.position().epoch, 1);
    let deltas = objects.delta_reads.load(Ordering::Relaxed);
    let reads = objects.conditional_reads.load(Ordering::Relaxed);
    assert_eq!(
        run(left.refresh(&objects, &identities)),
        Ok(ViewUpdate::Unchanged)
    );
    assert_eq!(objects.delta_reads.load(Ordering::Relaxed), deltas);
    assert_eq!(objects.conditional_reads.load(Ordering::Relaxed), reads + 1);
}

#[test]
fn a_helper_winning_the_head_cas_still_acknowledges_the_original_proposal() {
    let scope = scope();
    let identities = TestIdentities::new();
    let a = identities.issue_node(A, scope.cell.clone(), PoolId::new(PoolId::KEEPERS).unwrap());
    let objects = Registers::default();
    grant(
        &LeaseDirectory::new(scope.clone()),
        &objects,
        &identities,
        &a,
        1,
        1,
    );
    let mut follower = ViewFollower::new(scope);
    let base = follower.position();
    objects.helper_wins_cas_once.store(true, Ordering::Relaxed);
    assert_eq!(
        run(follower.propose(&objects, &a, &identities, base, 1, birth(A))),
        Ok(true)
    );
    assert_eq!(objects.conditional_reads.load(Ordering::Relaxed), 2);
    let first = follower.position();
    let objects_before_retry = objects.values.lock().unwrap().clone();
    assert_eq!(
        run(follower.propose(&objects, &a, &identities, base, 2, birth(A))),
        Ok(true)
    );
    assert_eq!(follower.position(), first);
    assert_eq!(*objects.values.lock().unwrap(), objects_before_retry);
}

#[test]
fn losing_the_head_cas_follows_a_helpers_later_view_and_settles_the_original_join() {
    let scope = scope();
    let identities = TestIdentities::new();
    let reserved = PoolId::new(PoolId::KEEPERS).unwrap();
    let a = identities.issue_node(A, scope.cell.clone(), reserved.clone());
    let b = identities.issue_node(B, scope.cell.clone(), reserved);
    let objects = Registers::default();
    let directory = LeaseDirectory::new(scope.clone());
    grant(&directory, &objects, &identities, &a, 1, 1);
    let joined = grant(&directory, &objects, &identities, &b, 2, 2).member;
    let mut follower = ViewFollower::new(scope.clone());
    let base = follower.position();
    *objects.helper_publishes_successor.lock().unwrap() = Some(Box::new(move |previous| {
        SignedView::sign(
            ViewDelta {
                scope,
                epoch: 2,
                previous,
                proposer: B,
                signed_ms: 2,
                changes: ViewChanges {
                    join: vec![joined],
                    ..ViewChanges::default()
                },
                snapshot: None,
            },
            &b,
        )
        .unwrap()
    }));

    assert_eq!(
        run(follower.propose(&objects, &a, &identities, base, 1, birth(A))),
        Ok(true)
    );
    assert_eq!(follower.position().epoch, 2);
    assert_eq!(follower.current().members, [member(A, 1), joined]);
    let records = objects.values.lock().unwrap().clone();
    assert_eq!(
        run(follower.propose(&objects, &a, &identities, base, 3, birth(A))),
        Ok(true)
    );
    assert_eq!(*objects.values.lock().unwrap(), records);
}

#[test]
fn cold_follow_starts_at_a_signed_snapshot_and_a_live_follower_applies_the_prefix_in_order() {
    let scope = scope();
    let identities = TestIdentities::new();
    let reserved = PoolId::new(PoolId::KEEPERS).unwrap();
    let a = identities.issue_node(A, scope.cell.clone(), reserved.clone());
    let b = identities.issue_node(B, scope.cell.clone(), reserved);
    let objects = Registers::default();
    let mut writer = ViewFollower::new(scope.clone());
    let leases = LeaseDirectory::new(scope.clone());
    grant(&leases, &objects, &identities, &a, 1, 1);
    assert_eq!(
        run(writer.propose(&objects, &a, &identities, writer.position(), 1, birth(A))),
        Ok(true)
    );
    let mut behind = ViewFollower::new(scope.clone());
    assert_eq!(
        run(behind.refresh(&objects, &identities)),
        Ok(ViewUpdate::Advanced)
    );
    for epoch in 2..=67 {
        let mut changes = ViewChanges::default();
        let signer = if epoch % 2 == 0 {
            grant(&leases, &objects, &identities, &b, epoch, epoch);
            changes.join.push(member(B, epoch));
            &b
        } else {
            run(leases.complete_drain(&objects, &b, &identities, member(B, epoch - 1), epoch))
                .unwrap();
            changes.remove.push(member(B, epoch - 1));
            &a
        };
        assert_eq!(
            run(writer.propose(
                &objects,
                signer,
                &identities,
                writer.position(),
                epoch,
                changes
            )),
            Ok(true)
        );
    }
    let mut cold = ViewFollower::new(scope);
    let reads = objects.delta_reads.load(Ordering::Relaxed);
    assert_eq!(
        run(cold.refresh(&objects, &identities)),
        Ok(ViewUpdate::Advanced)
    );
    assert_eq!(objects.delta_reads.load(Ordering::Relaxed), reads + 4);
    assert_eq!(cold.position(), writer.position());
    assert_eq!(cold.current(), writer.current());
    assert_eq!(
        run(behind.refresh(&objects, &identities)),
        Ok(ViewUpdate::CatchingUp)
    );
    assert_eq!(behind.position().epoch, 65);
    assert_eq!(
        run(behind.refresh(&objects, &identities)),
        Ok(ViewUpdate::Advanced)
    );
    assert_eq!(behind.current(), writer.current());
}

#[test]
fn old_formats_forged_records_and_cross_scope_replay_are_refused() {
    let scope = scope();
    let identities = TestIdentities::new();
    let reserved = PoolId::new(PoolId::KEEPERS).unwrap();
    let a = identities.issue_node(A, scope.cell.clone(), reserved.clone());
    let foreign = identities.issue_node(B, CellId::new("foreign").unwrap(), reserved);
    let delta = |proposer| ViewDelta {
        scope: scope.clone(),
        epoch: 1,
        previous: ViewLink::default(),
        proposer,
        signed_ms: 1,
        changes: birth(proposer),
        snapshot: None,
    };
    let signed = SignedView::sign(delta(A), &a).unwrap();
    let mut bytes = signed.bytes();
    assert_eq!(SignedView::decode(&bytes), Some(signed.clone()));
    assert!(signed.verify(&scope, &identities));
    assert!(!signed.verify(
        &Scope {
            pool: PoolId::new("other").unwrap(),
            ..scope.clone()
        },
        &identities
    ));
    assert!(
        !SignedView::sign(delta(B), &foreign)
            .unwrap()
            .verify(&scope, &identities)
    );
    let mut bad = bytes.clone();
    *bad.last_mut().unwrap() ^= 1;
    assert!(
        !SignedView::decode(&bad)
            .unwrap()
            .verify(&scope, &identities)
    );
    bytes[7] = b'1';
    assert!(SignedView::decode(&bytes).is_none());
    assert!(decode_head(b"LKVHEAD1").is_none());
}

#[test]
fn a_committed_delta_with_the_wrong_predecessor_cannot_change_a_followers_view() {
    let scope = scope();
    let identities = TestIdentities::new();
    let a = identities.issue_node(A, scope.cell.clone(), PoolId::new(PoolId::KEEPERS).unwrap());
    let objects = Registers::default();
    let mut follower = ViewFollower::new(scope.clone());
    grant(
        &LeaseDirectory::new(scope.clone()),
        &objects,
        &identities,
        &a,
        1,
        1,
    );
    assert_eq!(
        run(follower.propose(&objects, &a, &identities, follower.position(), 1, birth(A))),
        Ok(true)
    );
    let saved = follower.position();
    let fork = SignedView::sign(
        ViewDelta {
            scope,
            epoch: 2,
            previous: ViewLink {
                epoch: 1,
                digest: [0xa5; 32],
            },
            proposer: A,
            signed_ms: 2,
            changes: ViewChanges {
                remove: vec![member(A, 1)],
                ..ViewChanges::default()
            },
            snapshot: None,
        },
        &a,
    )
    .unwrap();
    run(objects.put_if(
        &follower.delta_key(2),
        fork.bytes().into(),
        Condition::Absent,
    ))
    .unwrap();
    run(objects.put_if(
        &follower.head_key(),
        encode_head(fork.link(), ViewLink::default()).into(),
        Condition::Matches(follower.tag.clone().unwrap()),
    ))
    .unwrap();

    assert!(matches!(
        run(follower.refresh(&objects, &identities)),
        Err(RegisterError::Failed(_))
    ));
    assert_eq!(follower.position(), saved);
    assert_eq!(follower.current().members, vec![member(A, 1)]);
}

#[test]
fn a_short_flap_keeps_the_incarnation_and_a_fenced_incarnation_cannot_renew_or_rejoin() {
    let scope = scope();
    let identities = TestIdentities::new();
    let reserved = PoolId::new(PoolId::KEEPERS).unwrap();
    let a = identities.issue_node(A, scope.cell.clone(), reserved.clone());
    let b = identities.issue_node(B, scope.cell.clone(), reserved);
    let objects = Registers::default();
    let leases = LeaseDirectory::new(scope.clone());
    let source = grant(&leases, &objects, &identities, &a, 1, 1_000);
    let mut chain = ViewFollower::new(scope);
    assert_eq!(
        run(chain.propose(&objects, &a, &identities, chain.position(), 1_000, birth(A))),
        Ok(true)
    );
    assert!(source.assigns_at(1_092));
    assert!(!source.assigns_at(1_093));
    assert!(!run(leases.fence_expired(&objects, &identities, source.member, 1_406)).unwrap());

    let renewed = KeeperLease {
        renewed_ms: 1_406,
        ..source.clone()
    };
    let wrong_store = KeeperLease {
        store_generation: renewed.store_generation + 1,
        ..renewed.clone()
    };
    assert!(matches!(
        publish(&objects, &identities, &a, &wrong_store, 1),
        Err(RegisterError::Lost)
    ));
    assert_eq!(
        run(leases.read(&objects, &identities, source.member)),
        Ok(Some((source.clone(), None)))
    );
    let presence = publish(&objects, &identities, &a, &renewed, 1).unwrap();
    assert_eq!(
        run(leases.current_lease(&objects, &identities, source.member, &presence)),
        Ok(renewed.clone())
    );
    assert!(renewed.assigns_at(1_406));
    assert!(!run(leases.fence_expired(&objects, &identities, source.member, 1_812)).unwrap());
    assert_eq!(chain.position().epoch, 1);
    let other = grant(&leases, &objects, &identities, &b, 2, 1_810);
    let join = ViewChanges {
        join: vec![other.member],
        ..ViewChanges::default()
    };
    assert_eq!(
        run(chain.propose(&objects, &b, &identities, chain.position(), 1_810, join)),
        Ok(true)
    );
    let remove = ViewChanges {
        remove: vec![source.member],
        ..ViewChanges::default()
    };
    assert!(matches!(
        run(chain.propose(
            &objects,
            &b,
            &identities,
            chain.position(),
            1_812,
            remove.clone()
        )),
        Err(RegisterError::Failed(_))
    ));
    assert!(run(leases.fence_expired(&objects, &identities, source.member, 1_813)).unwrap());
    assert_eq!(
        run(chain.propose(&objects, &b, &identities, chain.position(), 1_813, remove)),
        Ok(true)
    );
    let late = KeeperLease {
        renewed_ms: 1_814,
        ..renewed
    };
    assert!(matches!(
        publish(&objects, &identities, &a, &late, 1),
        Err(RegisterError::Lost)
    ));
    let reuse = ViewChanges {
        join: vec![source.member],
        ..ViewChanges::default()
    };
    assert!(matches!(
        run(chain.propose(&objects, &a, &identities, chain.position(), 1_814, reuse)),
        Err(RegisterError::Failed(_))
    ));
    let replacement = grant(&leases, &objects, &identities, &a, 4, 1_815);
    let join = ViewChanges {
        join: vec![replacement.member],
        ..ViewChanges::default()
    };
    assert_eq!(
        run(chain.propose(&objects, &a, &identities, chain.position(), 1_815, join)),
        Ok(true)
    );
    assert_eq!(chain.current().members, [replacement.member, other.member]);
}
