use super::*;
use crate::{
    next::{FileJournal, JournalError, MemoryJournal, NodeId, Page, Principal, Reader, View},
    test_support::{Scratch, block_on, panics_at},
};

fn genesis(nonce: u128) -> Genesis {
    fixture_genesis(nonce, LIMITS)
}

/// Writer `index`'s certificate in the fixture scope.
fn identity(index: usize) -> Principal {
    Principal::node(fixture_key(index), fixture_node(index), fixture_scope())
}

/// The reader node's certificate.
fn reader() -> Principal {
    Principal::node(fixture_key(3), fixture_node(3), fixture_reader_scope())
}

fn clients(
    handle: impl Fn(Principal) -> Arc<dyn Journal>,
    unauthorized: Arc<dyn Journal>,
) -> Clients {
    Clients {
        writers: [0, 1, 2].map(|index| handle(identity(index))),
        restart: handle(identity(0)),
        unauthorized,
    }
}

fn memory() -> Clients {
    let store = MemoryJournal::new();
    clients(
        |identity| Arc::new(store.handle(identity)),
        Arc::new(store.handle(reader())),
    )
}

async fn suite(clients: Clients) {
    run_with_clock(clients, genesis, tokio::time::sleep, |_| ready(Ok(()))).await;
}

#[test]
fn memory_reference_next_conforms() {
    block_on(suite(memory()));
}

#[test]
fn file_reference_next_conforms() {
    let dir = Scratch::new();
    let store = FileJournal::open(dir.path().join("contract")).unwrap();
    block_on(suite(clients(
        |identity| Arc::new(store.handle(identity)),
        Arc::new(store.handle(reader())),
    )));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Fault {
    BothSealersWin,
    UnauthorizedAsUnavailable,
    StaleWriterConfirmed,
    AckHeadBelowAck,
    EndIgnoresHead,
    AppendAfterEnd,
    RecreateEnded,
    WrongRetainedBytes,
    PollPastEnd,
    LoneRecordByteLimit,
    RequestedFenceEpoch,
    ResealReelects,
    FullAfterSend,
}

struct Broken {
    journal: Arc<dyn Journal>,
    fault: Fault,
}

impl Broken {
    fn on(&self, stream: StreamId, nonce: u128, fault: Fault) -> bool {
        self.fault == fault && stream == genesis(nonce).stream_id()
    }

    /// `FullAfterSend` keeps the quota probe's stream on a genesis with one
    /// more quota byte, so the journal commits the append it then refuses.
    fn roomier() -> Genesis {
        fixture_genesis(
            10,
            Limits {
                quota_bytes: LIMITS.quota_bytes + 1,
                ..LIMITS
            },
        )
    }

    fn target(&self, stream: StreamId) -> StreamId {
        if self.on(stream, 10, Fault::FullAfterSend) {
            Self::roomier().stream_id()
        } else {
            stream
        }
    }
}

impl Reader for Broken {
    fn head(&self, stream: StreamId, mode: Mode) -> crate::BoxFuture<'_, Result<View>> {
        Box::pin(async move {
            let mut view = self.journal.head(self.target(stream), mode).await?;
            if self.on(stream, 9, Fault::StaleWriterConfirmed) {
                view.mine = true;
            }
            if self.on(stream, 10, Fault::AckHeadBelowAck) && mode == Mode::Acknowledged {
                view.head.0 = view.head.0.saturating_sub(1);
            }
            if self.on(stream, 10, Fault::WrongRetainedBytes) && view.mine {
                view.retained_bytes = view.retained_bytes.map(|bytes| bytes + 1);
            }
            Ok(view)
        })
    }

    fn read(
        &self,
        stream: StreamId,
        from: Lsn,
        max: usize,
        wait: Duration,
    ) -> crate::BoxFuture<'_, Result<Page>> {
        if self.on(stream, 6, Fault::PollPastEnd) && !wait.is_zero() {
            return Box::pin(std::future::pending());
        }
        self.journal.read(self.target(stream), from, max, wait)
    }
}

impl Journal for Broken {
    fn create(&self, genesis: Genesis) -> crate::BoxFuture<'_, Result<StreamId>> {
        Box::pin(async move {
            let stream = genesis.stream_id();
            let genesis = if self.on(stream, 10, Fault::FullAfterSend) {
                Self::roomier()
            } else {
                genesis
            };
            let result = self.journal.create(genesis).await.map(|_| stream);
            match result {
                Err(Ended { .. }) if self.on(stream, 6, Fault::RecreateEnded) => Ok(stream),
                Err(Unauthorized) if self.fault == Fault::UnauthorizedAsUnavailable => {
                    Err(Unavailable)
                }
                other => other,
            }
        })
    }

    fn claim(
        &self,
        stream: StreamId,
        epoch: Epoch,
        kind: Tenure,
    ) -> crate::BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            if self.on(stream, 4, Fault::ResealReelects)
                && self
                    .journal
                    .head(self.target(stream), Mode::Linearizable)
                    .await
                    .is_ok_and(|v| v.mine)
            {
                return Err(Fenced {
                    current: epoch,
                    tenure: Tenure::Writer,
                });
            }
            let result = self.journal.claim(self.target(stream), epoch, kind).await;
            match result {
                Err(Fenced { .. }) if self.on(stream, 2, Fault::BothSealersWin) => Ok(Lsn(0)),
                Err(Fenced { tenure, .. }) if self.on(stream, 3, Fault::RequestedFenceEpoch) => {
                    Err(Fenced {
                        current: epoch,
                        tenure,
                    })
                }
                other => other,
            }
        })
    }

    fn append(
        &self,
        stream: StreamId,
        epoch: Epoch,
        at: Lsn,
        records: Vec<Record>,
    ) -> crate::BoxFuture<'_, Result<Lsn>> {
        Box::pin(async move {
            if self.on(stream, 10, Fault::LoneRecordByteLimit)
                && records.len() == 1
                && records[0].len() > LIMITS.max_append_bytes
            {
                return Err(TooLarge {
                    max: LIMITS.max_append_bytes,
                });
            }
            let result = self
                .journal
                .append(self.target(stream), epoch, at, records)
                .await;
            if self.on(stream, 10, Fault::FullAfterSend) && at == Lsn(3) && result.is_ok() {
                return Err(Full);
            }
            match result {
                Err(Ended { .. }) if self.on(stream, 6, Fault::AppendAfterEnd) => Ok(at),
                other => other,
            }
        })
    }

    fn release(
        &self,
        stream: StreamId,
        epoch: Epoch,
        to: Option<NodeId>,
    ) -> crate::BoxFuture<'_, Result<()>> {
        self.journal.release(self.target(stream), epoch, to)
    }

    fn trim(
        &self,
        stream: StreamId,
        epoch: Epoch,
        through: Lsn,
    ) -> crate::BoxFuture<'_, Result<()>> {
        self.journal.trim(self.target(stream), epoch, through)
    }

    fn end(
        &self,
        stream: StreamId,
        epoch: Epoch,
        size: Lsn,
        dispose: bool,
    ) -> crate::BoxFuture<'_, Result<()>> {
        if self.on(stream, 6, Fault::EndIgnoresHead) {
            return Box::pin(ready(Ok(())));
        }
        self.journal.end(self.target(stream), epoch, size, dispose)
    }

    fn extend(
        &self,
        stream: StreamId,
        epoch: Epoch,
        to: crate::next::Placement,
    ) -> crate::BoxFuture<'_, Result<Lsn>> {
        self.journal.extend(self.target(stream), epoch, to)
    }

    fn stamp(&self, challenge: [u8; 32]) -> crate::BoxFuture<'_, Result<crate::next::Stamp>> {
        self.journal.stamp(challenge)
    }
}

fn broken(check: &str, fault: Fault) {
    panics_at(check, || {
        let mut clients = memory();
        let wrap = |journal| Arc::new(Broken { journal, fault }) as Arc<dyn Journal>;
        clients.writers = clients.writers.map(wrap);
        clients.restart = wrap(clients.restart);
        clients.unauthorized = wrap(clients.unauthorized);
        block_on(suite(clients));
    });
}

#[test]
fn control_nc_f_reseal_by_identity() {
    panics_at("restarted session is fenced", || {
        let mut clients = memory();
        clients.restart = clients.writers[0].clone();
        block_on(suite(clients));
    });
}

#[test]
fn control_nc_f_both_sealers_win() {
    broken("C2 commissioning race", Fault::BothSealersWin);
}

#[test]
fn control_nc_f_reader_mutates() {
    panics_at("reader cannot mutate", || {
        let mut clients = memory();
        clients.unauthorized = clients.writers[0].clone();
        block_on(suite(clients));
    });
}

#[test]
fn control_no6_unauthorized_as_unavailable() {
    broken("reader cannot mutate", Fault::UnauthorizedAsUnavailable);
}

#[test]
fn control_nc_f_stale_writer_confirmed() {
    broken("writer confirmation", Fault::StaleWriterConfirmed);
}

#[test]
fn control_nc_f_ack_head_below_ack() {
    broken("cold head after writer loss", Fault::AckHeadBelowAck);
}

#[test]
fn control_nc_f_end_ignores_head() {
    broken("lossless end", Fault::EndIgnoresHead);
}

#[test]
fn control_nc_f_append_after_end() {
    broken("lossless end", Fault::AppendAfterEnd);
}

#[test]
fn control_nc_f_recreate_ended() {
    broken("abandon", Fault::RecreateEnded);
}

#[test]
fn control_nc_f_wrong_retained_bytes() {
    broken("retained view", Fault::WrongRetainedBytes);
}

#[test]
fn control_nc_f_poll_past_end() {
    broken("ended read does not wait", Fault::PollPastEnd);
}

#[test]
fn control_nc_f_lone_record_byte_limit() {
    broken("lone record", Fault::LoneRecordByteLimit);
}

#[test]
fn control_ns3() {
    broken("C4 re-claim after Unavailable", Fault::ResealReelects);
}

#[test]
fn control_no4() {
    broken("C3 witnessed fencing epoch", Fault::RequestedFenceEpoch);
}

#[test]
fn control_no7_full_after_send() {
    broken("Full cannot commit a record", Fault::FullAfterSend);
}

#[test]
fn control_nc_f_fenced_after_commit() {
    panics_at("GC4 definite refusal", || {
        block_on(async {
            let clients = memory();
            let recorder = Recorder::default();
            let writer = clients.writer(0);
            let stream = genesis(30).stream_id();
            recorder
                .create(writer, session(0), genesis(30))
                .await
                .unwrap();
            let claim = Mut::Claim(Epoch(1), Tenure::Writer).into();
            record(&recorder, stream, writer, 0, claim).await.unwrap();
            let invocation = recorder.begin();
            let records = one(b"a");
            writer
                .append(stream, Epoch(1), Lsn(1), records.clone())
                .await
                .unwrap();
            let competitor = clients.writer(1);
            record(
                &recorder,
                stream,
                writer,
                0,
                Mut::Release(Epoch(1), None).into(),
            )
            .await
            .unwrap();
            record(
                &recorder,
                stream,
                competitor,
                1,
                Mut::Claim(Epoch(2), Tenure::Writer).into(),
            )
            .await
            .unwrap();
            recorder.finish(
                stream,
                invocation,
                session(0),
                Tenure::Writer,
                Mut::Append(Epoch(1), Lsn(1), records).into(),
                Err(JournalError::Fenced {
                    current: Epoch(2),
                    tenure: Tenure::Writer,
                }),
            );
            record(
                &recorder,
                stream,
                competitor,
                1,
                Obs::Read(Lsn(1), 1).into(),
            )
            .await
            .unwrap();
            recorder.assert_linearizable("GC4 definite refusal");
        });
    });
}

#[test]
fn control_nc_f_non_prefix_unavailable() {
    panics_at("GC5 unavailable prefix", || {
        block_on(async {
            let clients = memory();
            let recorder = Recorder::default();
            let writer = clients.writer(0);
            let stream = genesis(31).stream_id();
            recorder
                .create(writer, session(0), genesis(31))
                .await
                .unwrap();
            record(
                &recorder,
                stream,
                writer,
                0,
                Mut::Claim(Epoch(1), Tenure::Writer).into(),
            )
            .await
            .unwrap();
            let invocation = recorder.begin();
            let records = vec![
                Record::plain(&b"a"[..]),
                Record::plain(&b"b"[..]),
                Record::plain(&b"c"[..]),
            ];
            writer
                .append(
                    stream,
                    Epoch(1),
                    Lsn(1),
                    vec![records[0].clone(), records[2].clone()],
                )
                .await
                .unwrap();
            recorder.finish(
                stream,
                invocation,
                session(0),
                Tenure::Writer,
                Mut::Append(Epoch(1), Lsn(1), records).into(),
                Err(Unavailable),
            );
            record(&recorder, stream, writer, 0, Obs::Read(Lsn(1), 3).into())
                .await
                .unwrap();
            recorder.assert_linearizable("GC5 unavailable prefix");
        });
    });
}

async fn record(
    recorder: &Recorder,
    stream: StreamId,
    journal: &dyn Journal,
    client: usize,
    op: Op,
) -> Result<Value> {
    recorder
        .call(
            stream,
            session(client),
            Tenure::Writer,
            op.clone(),
            op.call(journal, stream),
        )
        .await
}
