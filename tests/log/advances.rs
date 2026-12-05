use logkeeper::{KeeperPort, KeeperSet, Log, PortError};
use logkeeper_contract::{
    Birth,
    AdvanceInterval, Advances, BoxFuture, FeedKeyRange, Heads, KeeperId, KeyDigest, Lsn, Next, NoRoots, NodeId, PoolFeed, Refusal,
    Scope,
};
use logkeeper_proto::{SegReply, SegRequest};
use logkeeper_testkit::conformance::run_advances;
use std::sync::Arc;

use super::support::{Q, World, cell, pool, rec};

#[tokio::test(start_paused = true)]
async fn the_pool_feed_conforms() {
    let world = World::new(Q);
    run_advances(
        &world,
        |keeper, limit| world.keepers.set_advance_retention(keeper, limit),
        |keeper| world.keepers.restart(keeper),
    ).await;
}

struct ReplyPort(Advances);

impl KeeperPort for ReplyPort {
    fn key(&self) -> KeyDigest {
        [2; 32]
    }

    fn node(&self) -> NodeId {
        NodeId(2)
    }

    fn call(&self, _keeper: KeeperId, request: SegRequest) -> BoxFuture<'_, Result<SegReply, PortError>> {
        assert!(matches!(request, SegRequest::Advances { .. }));
        Box::pin(async { Ok(SegReply::Advances(self.0.clone())) })
    }
}

#[tokio::test(start_paused = true)]
async fn the_pool_feed_rejects_bad_evidence_and_cursor_progress() {
    let world = World::new(Q);
    let log = world.log_in(1, pool());
    let db = World::db(&world, 1);
    let scope = Scope { cell: cell(), pool: pool() };
    let request = [AdvanceInterval { range: FeedKeyRange::default(), cursor: None }];
    let cold = log.birth(&db, Birth::empty(db.db, bytes::Bytes::from_static(b"root"))).await.unwrap();
    let writer = log.seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await.unwrap().into_parts().1.unwrap();
    writer.append(Lsn(1), vec![rec(b"first")]).await.unwrap();
    let mut found = None;
    for member in writer.segment().members() {
        let page = log.advances(member.keeper, &scope, &request, 1).await.unwrap();
        if !page.pages[0].entries.is_empty() {
            found = Some((member.keeper, page));
            break;
        }
    }
    let (keeper, valid) = found.expect("a quorum stored the append");
    let mut bad_signature = valid.clone();
    bad_signature.pages[0].entries[0].seal.signature.0[0] ^= 1;
    let mut bad_scope = valid.clone();
    bad_scope.pages[0].entries[0].db.pool = logkeeper_contract::PoolId::new("other").unwrap();
    let mut bad_cursor = valid.clone();
    bad_cursor.pages[0].next.keeper_seq += 1;
    for page in [bad_signature, bad_scope, bad_cursor] {
        let client = Log::new(
            Arc::new(ReplyPort(page)),
            world.registers.clone(),
            world.segment_keys.clone(),
            KeeperSet::new(world.keepers.members()),
            cell(),
            pool(),
            world.config.clone(),
            world.keepers.identities(),
            Arc::new(NoRoots),
        ).unwrap();
        assert_eq!(client.advances(keeper, &scope, &request, 1).await, Err(Refusal::Corrupted));
    }
}
