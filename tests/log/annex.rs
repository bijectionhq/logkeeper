use logkeeper_testkit::RegisterFaults;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use bytes::Bytes;
use logkeeper::{Condition, Objects, RegisterError, Tag};
use logkeeper_contract::{Birth, BoxFuture, HeadVersion, Lsn, Next, Refusal, UnknownCause};
use tokio::sync::Notify;

use super::support::{Q, World, hot_parts, rec};

#[derive(Clone, Copy)]
enum FirstPut {
    Pause,
    PauseAndLoseReply,
    CommitAndLoseReply,
}

struct RacingRegister {
    inner: Arc<dyn Objects>,
    first: AtomicBool,
    mode: FirstPut,
    reached: Notify,
    resume: Notify,
}

impl RacingRegister {
    fn new(world: &World, mode: FirstPut) -> Arc<Self> {
        Arc::new(Self {
            inner: world.registers.clone(),
            first: AtomicBool::new(true),
            mode,
            reached: Notify::new(),
            resume: Notify::new(),
        })
    }

    async fn wait_for_put(&self) {
        tokio::time::timeout(Duration::from_secs(5), self.reached.notified())
            .await
            .expect("the raced call must reach its register CAS");
    }
}

impl Objects for RacingRegister {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        self.inner.get(key)
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        Box::pin(async move {
            if !self.first.swap(false, Ordering::Relaxed) {
                return self.inner.put_if(key, bytes, condition).await;
            }
            if matches!(self.mode, FirstPut::CommitAndLoseReply) {
                self.inner.put_if(key, bytes, condition).await?;
                self.reached.notify_one();
                self.resume.notified().await;
                return Err(RegisterError::Ambiguous);
            }
            self.reached.notify_one();
            self.resume.notified().await;
            let result = self.inner.put_if(key, bytes, condition).await;
            if matches!(self.mode, FirstPut::PauseAndLoseReply) {
                assert_eq!(result, Err(RegisterError::Lost));
                Err(RegisterError::Ambiguous)
            } else {
                result
            }
        })
    }
}

#[tokio::test(start_paused = true)]
async fn a_displaced_seal_retries_both_definite_and_ambiguous_register_losses() {
    for (mode, annex) in [
        (FirstPut::Pause, Bytes::new()),
        (
            FirstPut::PauseAndLoseReply,
            Bytes::from_static(b"new annex"),
        ),
    ] {
        let world = World::new(Q);
        let db = world.db(700);
        let host = world.log(1);
        let cold = host
            .birth(&db, Birth::empty(db.db, Bytes::from_static(b"root")))
            .await
            .unwrap();
        let register = RacingRegister::new(&world, mode);
        let sealer = world.log_over(2, register.clone());
        let (sealed, updated) = tokio::join!(
            sealer.seal(&db, cold.version, Next::Hot { checkpoint: None }),
            async {
                register.wait_for_put().await;
                let updated = host
                    .set_annex(&db, cold.version, annex.clone())
                    .await
                    .unwrap();
                register.resume.notify_one();
                updated
            },
        );
        let (hot, writer) = hot_parts(sealed.unwrap());
        assert_eq!(hot.version, HeadVersion(updated.version.0 + 1));
        assert_eq!(hot.annex, annex);
        assert_eq!(host.head(&db).await.unwrap(), Some(hot));
        assert_eq!(
            writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap().end,
            Lsn(1)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_displaced_seal_refuses_a_lifecycle_change() {
    let world = World::new(Q);
    let db = world.db(704);
    let owner = world.log(1);
    let cold = owner
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"root")))
        .await
        .unwrap();
    let register = RacingRegister::new(&world, FirstPut::Pause);
    let contender = world.log_over(2, register.clone());
    let (lost, won) = tokio::join!(
        contender.seal(&db, cold.version, Next::Hot { checkpoint: None }),
        async {
            register.wait_for_put().await;
            let won = owner
                .seal(&db, cold.version, Next::Hot { checkpoint: None })
                .await
                .unwrap();
            register.resume.notify_one();
            won
        },
    );
    let (hot, writer) = hot_parts(won);
    let Err(logkeeper_contract::WriteError::Definite(Refusal::HeadMoved { current })) = lost else {
        panic!("a seal that lost to another lifecycle transition must report HeadMoved");
    };
    assert_eq!(*current, hot);
    assert_eq!(owner.head(&db).await.unwrap(), Some(hot));
    assert_eq!(
        writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap().end,
        Lsn(1)
    );
}

#[tokio::test(start_paused = true)]
async fn an_ambiguous_winning_seal_keeps_its_installation_version_after_an_annex_write() {
    let world = World::new(Q);
    let db = world.db(701);
    let host = world.log(1);
    let cold = host
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"root")))
        .await
        .unwrap();
    let register = RacingRegister::new(&world, FirstPut::CommitAndLoseReply);
    let sealer = world.log_over(2, register.clone());
    let annex = Bytes::from_static(b"new annex");
    let (sealed, updated) = tokio::join!(
        sealer.seal(&db, cold.version, Next::Hot { checkpoint: None }),
        async {
            register.wait_for_put().await;
            let installed = host.head(&db).await.unwrap().unwrap();
            let updated = host
                .set_annex(&db, installed.version, annex.clone())
                .await
                .unwrap();
            register.resume.notify_one();
            updated
        },
    );
    let (installed, writer) = hot_parts(sealed.unwrap());
    assert_eq!(installed.version, HeadVersion(cold.version.0 + 1));
    assert!(installed.annex.is_empty());
    assert!(installed.differs_only_by_annex(&updated));
    assert_eq!(updated.annex, annex);
    assert_eq!(host.head(&db).await.unwrap(), Some(updated));
    assert_eq!(
        writer.send(Lsn(1), vec![rec(b"a")]).unwrap().await.unwrap().end,
        Lsn(1)
    );
}

#[tokio::test(start_paused = true)]
async fn a_displaced_annex_cas_refuses_and_can_retry_with_the_seals_head() {
    let world = World::new(Q);
    let db = world.db(702);
    let sealer = world.log(1);
    let cold = sealer
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"root")))
        .await
        .unwrap();
    let register = RacingRegister::new(&world, FirstPut::Pause);
    let host = world.log_over(2, register.clone());
    let annex = Bytes::from_static(b"new annex");
    let (attempt, sealed) = tokio::join!(host.set_annex(&db, cold.version, annex.clone()), async {
        register.wait_for_put().await;
        let sealed = sealer
            .seal(&db, cold.version, Next::Hot { checkpoint: None })
            .await
            .unwrap();
        register.resume.notify_one();
        sealed
    },);
    assert_eq!(
        attempt,
        Err(Refusal::HeadMoved {
            current: Box::new(sealed.head().clone())
        }
        .into())
    );
    let updated = host
        .set_annex(&db, sealed.head().version, annex.clone())
        .await
        .unwrap();
    assert!(sealed.head().differs_only_by_annex(&updated));
    assert_eq!(updated.annex, annex);
}

#[tokio::test(start_paused = true)]
async fn ambiguous_annex_writes_settle_only_when_the_requested_bytes_are_observed() {
    let world = World::new(Q);
    let db = world.db(703);
    let log = world.log(1);
    let cold = log
        .birth(&db, Birth::empty(db.db, Bytes::from_static(b"root")))
        .await
        .unwrap();
    world.registers.fault(RegisterFaults {
        ambiguous: 1,
        ..RegisterFaults::default()
    });
    let updated = log
        .set_annex(&db, cold.version, Bytes::from_static(b"applied"))
        .await
        .unwrap();
    assert_eq!(log.head(&db).await.unwrap(), Some(updated.clone()));

    let register = RacingRegister::new(&world, FirstPut::PauseAndLoseReply);
    let host = world.log_over(2, register.clone());
    let (unknown, winner) = tokio::join!(
        host.set_annex(&db, updated.version, Bytes::from_static(b"unapplied")),
        async {
            register.wait_for_put().await;
            let winner = log
                .set_annex(&db, updated.version, Bytes::new())
                .await
                .unwrap();
            register.resume.notify_one();
            winner
        },
    );
    assert_eq!(
        unknown,
        Err(logkeeper_contract::WriteError::unknown(
            UnknownCause::Register
        ))
    );
    assert_eq!(log.head(&db).await.unwrap(), Some(winner));
}
