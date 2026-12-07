use logkeeper::{KeeperPort, KeeperSet, Log, PortError};
use logkeeper_contract::{
    Birth,
    AdvanceStream, BoxFuture, FeedKeyRange, Heads, KeeperId, KeyDigest, Lsn, Next, NoRoots, NodeId, PoolFeed, Refusal,
    Scope,
};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use logkeeper_testkit::conformance::run_advances;
use std::sync::Arc;

use super::support::{Q, World, cell, pool, rec};

#[tokio::test(start_paused = true)]
async fn the_pool_feed_conforms() {
    run_advances(&World::new(Q)).await;
}

struct ReplyPort(SegReply);

impl KeeperPort for ReplyPort {
    fn key(&self) -> KeyDigest {
        [2; 32]
    }

    fn node(&self) -> NodeId {
        NodeId(2)
    }

    fn call(&self, _keeper: KeeperId, request: SegRequest) -> BoxFuture<'_, Result<SegReply, PortError>> {
        assert!(matches!(request, SegRequest::ReadAdvances { .. }));
        Box::pin(async { Ok(self.0.clone()) })
    }
}

#[tokio::test(start_paused = true)]
async fn the_pool_feed_rejects_bad_evidence_and_cursor_progress() {
    let world = World::new(Q);
    let log = world.log_in(1, pool());
    let db = World::db(&world, 1);
    let stream = AdvanceStream {
        scope: Scope { cell: cell(), pool: pool() }, birth: 1, range: FeedKeyRange::default(),
    };
    let cold = log.birth(&db, Birth::empty(db.db, bytes::Bytes::from_static(b"root"))).await.unwrap();
    let writer = log.seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await.unwrap().into_parts().1.unwrap();
    writer.append(Lsn(1), vec![rec(b"first")]).await.unwrap();
    let members: Vec<_> = world.keepers.members().iter().map(|member| member.keeper).collect();
    let owners = stream.owners(&members);
    let valid = log.advances(&stream, 1, &owners, None, &stream.range, 1).await.unwrap();
    assert_eq!(valid.entries.len(), 1);
    let mut bad_signature = valid.clone();
    bad_signature.entries[0].advance.evidence.seal.signature.0[0] ^= 1;
    let mut bad_scope = valid.clone();
    bad_scope.entries[0].advance.evidence.db.pool = logkeeper_contract::PoolId::new("other").unwrap();
    let mut bad_cursor = valid.clone();
    bad_cursor.next.seq += 1;
    let mut bad_floor = valid.next.clone();
    bad_floor.stream.range.start = logkeeper_contract::FeedKey::new(b"other".to_vec()).unwrap();
    let replies = [bad_signature, bad_scope, bad_cursor].into_iter().map(SegReply::OwnerPage)
        .chain([SegReply::Refused(SegRefusal::CursorExpired { floor: bad_floor })]);
    for reply in replies {
        let client = Log::new(
            Arc::new(ReplyPort(reply)),
            world.registers.clone(),
            world.segment_keys.clone(),
            KeeperSet::new(world.keepers.members()),
            cell(),
            pool(),
            world.config.clone(),
            world.keepers.identities(),
            Arc::new(NoRoots),
        ).unwrap();
        assert_eq!(client.advances(&stream, 1, &owners, None, &stream.range, 1).await, Err(Refusal::Corrupted));
    }
}
