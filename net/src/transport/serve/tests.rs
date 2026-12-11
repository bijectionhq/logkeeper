use logkeeper_proto::{OwnerReply, OwnerRequest};
use std::sync::{Mutex, mpsc};

use logkeeper_contract::{NodeId, PoolId, Scope};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use tokio::{sync::Notify, task::JoinHandle};

use super::*;
use crate::kwire::SEGMENT_URI;

const DEADLINE: Duration = Duration::from_secs(2);

struct Blocked {
    entered: Notify,
    release: Mutex<mpsc::Receiver<()>>,
}

impl SegmentService for Blocked {
    fn step(&self, _: &Caller, request: SegRequest) -> io::Result<SegReply> {
        let SegRequest::Witness { nonce, .. } = request else {
            panic!("expected a witness request");
        };
        let refusal = if nonce == [0; 32] {
            self.entered.notify_one();
            let _ = self.release.lock().unwrap().recv();
            SegRefusal::NotFound
        } else {
            SegRefusal::Malformed
        };
        Ok(SegReply::Refused(refusal))
    }
}

fn caller() -> Caller {
    Caller {
        key: [0; 32],
        node: NodeId(1),
        scope: Scope {
            cell: CellId::new("c").unwrap(),
            pool: PoolId::new("p").unwrap(),
        },
        domain: Some(logkeeper_contract::DomainId::new("domain").unwrap()),
    }
}

async fn session(
    service: Arc<dyn SegmentService>,
    budget: TransportBudget,
    idle: Duration,
) -> (
    h2::client::SendRequest<Bytes>,
    JoinHandle<io::Result<()>>,
    JoinHandle<Result<(), h2::Error>>,
) {
    session_holding(service, budget, idle, HELD_PER_CONNECTION).await
}

async fn session_holding(
    service: Arc<dyn SegmentService>,
    budget: TransportBudget,
    idle: Duration,
    held: usize,
) -> (
    h2::client::SendRequest<Bytes>,
    JoinHandle<io::Result<()>>,
    JoinHandle<Result<(), h2::Error>>,
) {
    session_until(service, budget, idle, held, PeerExpiry::through(u64::MAX)).await
}

/// A session whose peer is authenticated until `peer` (SPEC §7.4).
async fn session_until(
    service: Arc<dyn SegmentService>,
    budget: TransportBudget,
    idle: Duration,
    held: usize,
    peer: PeerExpiry,
) -> (
    h2::client::SendRequest<Bytes>,
    JoinHandle<io::Result<()>>,
    JoinHandle<Result<(), h2::Error>>,
) {
    let (client, server) = tokio::io::duplex(128 * 1024);
    let server = tokio::spawn(async move {
        serve_streams(server, caller(), peer, service, &budget, idle, held).await
    });
    let (sender, connection) = h2::client::handshake(client).await.unwrap();
    (sender, server, tokio::spawn(connection))
}

async fn begin(
    sender: &h2::client::SendRequest<Bytes>,
    len: u32,
) -> (h2::client::ResponseFuture, h2::SendStream<Bytes>) {
    let head = Request::post(SEGMENT_URI)
        .header(CONTENT_LENGTH, len)
        .body(())
        .unwrap();
    sender
        .clone()
        .ready()
        .await
        .unwrap()
        .send_request(head, false)
        .unwrap()
}

async fn send(sender: &h2::client::SendRequest<Bytes>, value: u8) -> h2::client::ResponseFuture {
    let body = Bytes::from(wire::encode_request(&SegRequest::Witness {
        cell: caller().scope.cell,
        nonce: [value; 32],
    }));
    let (response, mut send) = begin(sender, body.len() as u32).await;
    send_body(&mut send, body).await.unwrap();
    response
}

async fn receive(response: h2::client::ResponseFuture) -> SegReply {
    let response = timeout(DEADLINE, response).await.unwrap().unwrap();
    let len = body_len(response.headers()).unwrap();
    let body = receive_body(response.into_body(), len).await.unwrap();
    wire::decode_reply(&body).unwrap()
}

#[tokio::test]
async fn a_later_stream_completes_while_the_first_decision_is_blocked() {
    let (release, blocker) = mpsc::channel();
    let service = Arc::new(Blocked {
        entered: Notify::new(),
        release: Mutex::new(blocker),
    });
    let (sender, _, _) = session(
        service.clone(),
        TransportBudget::new(32 * 1024),
        IDLE_TIMEOUT,
    )
    .await;
    let first = send(&sender, 0).await;
    timeout(DEADLINE, service.entered.notified()).await.unwrap();

    let second = send(&sender, 1).await;
    assert_eq!(
        receive(second).await,
        SegReply::Refused(SegRefusal::Malformed)
    );
    release.send(()).unwrap();
    assert_eq!(
        receive(first).await,
        SegReply::Refused(SegRefusal::NotFound)
    );
}

#[tokio::test]
async fn a_disconnected_call_holds_its_bytes_until_the_decision_exits() {
    let (release, blocker) = mpsc::channel();
    let service = Arc::new(Blocked {
        entered: Notify::new(),
        release: Mutex::new(blocker),
    });
    let budget = TransportBudget::new(8 * 1024);
    let (first, server, _) = session(service.clone(), budget.clone(), IDLE_TIMEOUT).await;
    let (second, _, _) = session(service.clone(), budget.clone(), IDLE_TIMEOUT).await;
    let blocked = send(&first, 0).await;
    timeout(DEADLINE, service.entered.notified()).await.unwrap();

    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    drop(blocked);
    let (refused, _body) = begin(&second, 1).await;
    assert_eq!(
        timeout(DEADLINE, refused)
            .await
            .unwrap()
            .unwrap_err()
            .reason(),
        Some(Reason::REFUSED_STREAM)
    );
    release.send(()).unwrap();
    timeout(DEADLINE, async {
        while budget.request(1).is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        receive(send(&second, 1).await).await,
        SegReply::Refused(SegRefusal::Malformed)
    );
}

#[tokio::test(start_paused = true)]
async fn the_keeper_closes_an_idle_socket_with_a_live_client_handle() {
    let (_release, blocker) = mpsc::channel();
    let service = Arc::new(Blocked {
        entered: Notify::new(),
        release: Mutex::new(blocker),
    });
    let (sender, server, client) =
        session(service, TransportBudget::new(8 * 1024), IDLE_TIMEOUT).await;
    timeout(IDLE_TIMEOUT + HANDSHAKE_TIMEOUT + DEADLINE, server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let _ = timeout(DEADLINE, client).await.unwrap().unwrap();
    assert!(sender.ready().await.is_err());
}

#[tokio::test]
async fn a_flow_controlled_reply_keeps_its_byte_charge_until_the_stream_releases_it() {
    use logkeeper_contract::{Lsn, Record};
    use logkeeper_proto::{Fencing, SegState};

    struct LargeReply;
    impl SegmentService for LargeReply {
        fn step(&self, _: &Caller, _: SegRequest) -> io::Result<SegReply> {
            Ok(SegReply::Records {
                state: SegState {
                    fencing: Fencing::Open,
                    accepted: Lsn(1),
                    commit: Lsn(1),
                    last_masking: Lsn(0),
                    base: Lsn(1),
                    tip: None,
                    signed: None,
                },
                chain: [0; 32],
                records: vec![(Lsn(1), Record::plain(vec![0; 80 * 1024], [0; 32]))],
                seals: Vec::new(),
                plain_prefix: Vec::new(),
            })
        }
    }

    let budget = TransportBudget::new(192 * 1024);
    let (sender, _, _) = session(Arc::new(LargeReply), budget.clone(), IDLE_TIMEOUT).await;
    let response = timeout(DEADLINE, send(&sender, 1).await)
        .await
        .unwrap()
        .unwrap();
    let len = body_len(response.headers()).unwrap();
    assert!(len > 64 * 1024);
    assert!(budget.reply(32 * 1024).is_none());
    let body = timeout(DEADLINE, receive_body(response.into_body(), len))
        .await
        .unwrap()
        .unwrap();
    let SegReply::Records { records, .. } = wire::decode_reply(&body).unwrap() else {
        panic!("expected records");
    };
    assert_eq!(records[0].1.bytes.len(), 80 * 1024);
    timeout(DEADLINE, async {
        while budget.reply(96 * 1024).is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

/// Wait until the wall clock is past `through`.
async fn past(through: u64) {
    loop {
        let now = wall_ms();
        if now > through {
            return;
        }
        sleep(Duration::from_millis(through + 1 - now)).await;
    }
}

/// SPEC §7.4: at its peer's certificate end the connection decides nothing
/// more. A decision already running delivers its reply; a request after the
/// end is refused, by GOAWAY or the definite busy refusal, and never
/// decided; the keeper then closes and says why.
#[tokio::test]
async fn at_its_peers_certificate_end_a_connection_decides_nothing_more_and_closes() {
    let (release, blocker) = mpsc::channel();
    let service = Arc::new(Blocked {
        entered: Notify::new(),
        release: Mutex::new(blocker),
    });
    let through = wall_ms() + 300;
    let (sender, server, _) = session_until(
        service.clone(),
        TransportBudget::new(32 * 1024),
        IDLE_TIMEOUT,
        HELD_PER_CONNECTION,
        PeerExpiry::through(through),
    )
    .await;
    let running = send(&sender, 0).await;
    timeout(DEADLINE, service.entered.notified()).await.unwrap();
    past(through).await;

    // Decided, nonce 1 would be `Malformed`.
    let late = async {
        let body = Bytes::from(wire::encode_request(&SegRequest::Witness {
            cell: caller().scope.cell,
            nonce: [1; 32],
        }));
        let head = Request::post(SEGMENT_URI)
            .header(CONTENT_LENGTH, body.len() as u32)
            .body(())
            .unwrap();
        let (response, mut send) = sender.clone().ready().await?.send_request(head, false)?;
        if let Err(error) = send_body(&mut send, body).await {
            drop(send);
            return Err(response.await.err().unwrap_or(error));
        }
        let response = response.await?;
        let len = body_len(response.headers()).unwrap();
        Ok::<_, h2::Error>(
            wire::decode_reply(&receive_body(response.into_body(), len).await.unwrap()).unwrap(),
        )
    };
    match timeout(DEADLINE, late).await.unwrap() {
        Ok(reply) => assert_eq!(reply, SegReply::Refused(SegRefusal::PeerExpired)),
        Err(error) => assert!(
            error.is_go_away() || error.reason() == Some(Reason::REFUSED_STREAM),
            "{error}"
        ),
    }

    release.send(()).unwrap();
    assert_eq!(
        receive(running).await,
        SegReply::Refused(SegRefusal::NotFound)
    );
    let error = timeout(DEADLINE, server)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert!(wall_ms() > through);
}

/// SPEC §7.4: a peer certificate valid for longer keeps its connection.
#[tokio::test]
async fn before_its_peers_certificate_end_a_connection_serves_on() {
    let (_release, blocker) = mpsc::channel();
    let service = Arc::new(Blocked {
        entered: Notify::new(),
        release: Mutex::new(blocker),
    });
    let through = wall_ms() + 60_000;
    let (sender, server, _) = session_until(
        service,
        TransportBudget::new(32 * 1024),
        IDLE_TIMEOUT,
        HELD_PER_CONNECTION,
        PeerExpiry::through(through),
    )
    .await;
    sleep(Duration::from_millis(300)).await;
    assert_eq!(
        receive(send(&sender, 1).await).await,
        SegReply::Refused(SegRefusal::Malformed)
    );
    assert!(!server.is_finished());
}

mod held {
    //! Held reads on a connection: they wait for the service's wake-up, end
    //! at their bound, are capped per connection, and a cancelled stream or
    //! a closed connection drops the waiter.

    use std::sync::atomic::{AtomicUsize, Ordering};

    use logkeeper_contract::{AdvanceStream, FeedKeyRange, KeeperId, OwnerCursor};
    use logkeeper_proto::OwnerHold;
    use tokio::sync::watch;

    use super::*;
    use crate::segment::Hold;

    /// Holds position reads until its tail passes them; the tail's watch is
    /// the wake-up, and `waiting` counts live wake-ups.
    struct Holding {
        tail: watch::Sender<u64>,
        waiting: Arc<AtomicUsize>,
    }

    struct Waiting(Arc<AtomicUsize>);

    impl Drop for Waiting {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    fn at(seq: u64) -> OwnerCursor {
        let stream = AdvanceStream {
            scope: caller().scope,
            birth: 1,
            range: FeedKeyRange::default(),
        };
        OwnerCursor {
            stream,
            owner: KeeperId(1),
            generation: 7,
            seq,
        }
    }

    impl Holding {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                tail: watch::Sender::new(0),
                waiting: Arc::default(),
            })
        }

        fn waiting(&self) -> usize {
            self.waiting.load(Ordering::SeqCst)
        }

        fn passed(tail: u64, request: &SegRequest) -> Option<SegReply> {
            let SegRequest::Owner(OwnerRequest::Tail {
                hold: Some(hold), ..
            }) = request
            else {
                panic!("expected a held position read");
            };
            hold.passed_by(&at(tail))
                .then(|| SegReply::Owner(OwnerReply::Tail(at(tail))))
        }
    }

    impl SegmentService for Holding {
        fn step(&self, _: &Caller, request: SegRequest) -> io::Result<SegReply> {
            Ok(Self::passed(*self.tail.borrow(), &request)
                .unwrap_or(SegReply::Owner(OwnerReply::Elapsed)))
        }

        fn hold(&self, _: &Caller, request: SegRequest) -> io::Result<Hold> {
            let mut changed = self.tail.subscribe();
            if let Some(reply) = Self::passed(*changed.borrow_and_update(), &request) {
                return Ok(Hold::Answer(reply));
            }
            self.waiting.fetch_add(1, Ordering::SeqCst);
            let waiting = Waiting(Arc::clone(&self.waiting));
            Ok(Hold::Wait(Box::pin(async move {
                let _waiting = waiting;
                let _ = changed.changed().await;
            })))
        }
    }

    async fn send_held(
        sender: &h2::client::SendRequest<Bytes>,
        after: u64,
        bound_ms: u32,
    ) -> h2::client::ResponseFuture {
        let request = SegRequest::Owner(OwnerRequest::Tail {
            stream: at(after).stream,
            epoch: 1,
            hold: Some(OwnerHold::after(&at(after), bound_ms)),
        });
        let body = Bytes::from(wire::encode_request(&request));
        let (response, mut send) = begin(sender, body.len() as u32).await;
        send_body(&mut send, body).await.unwrap();
        response
    }

    async fn settle(service: &Holding, waiting: usize) {
        timeout(DEADLINE, async {
            while service.waiting() != waiting {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_held_read_waits_for_its_wake_up_and_answers_the_new_tail() {
        let service = Holding::new();
        let (sender, _, _) = session(
            service.clone(),
            TransportBudget::new(32 * 1024),
            IDLE_TIMEOUT,
        )
        .await;
        let mut held = send_held(&sender, 0, 10_000).await;
        settle(&service, 1).await;
        assert!(
            timeout(Duration::from_millis(50), &mut held).await.is_err(),
            "the read is held"
        );

        service.tail.send_replace(1);
        assert_eq!(
            receive(held).await,
            SegReply::Owner(OwnerReply::Tail(at(1)))
        );
        assert_eq!(service.waiting(), 0);
        // A cursor the tail already passed is answered at once.
        assert_eq!(
            receive(send_held(&sender, 0, 10_000).await).await,
            SegReply::Owner(OwnerReply::Tail(at(1)))
        );
        assert_eq!(service.waiting(), 0);
    }

    #[tokio::test]
    async fn a_held_read_answers_elapsed_when_its_bound_runs_out() {
        let service = Holding::new();
        let (sender, _, _) = session(
            service.clone(),
            TransportBudget::new(32 * 1024),
            IDLE_TIMEOUT,
        )
        .await;
        let started = Instant::now();
        assert_eq!(
            receive(send_held(&sender, 0, 50).await).await,
            SegReply::Owner(OwnerReply::Elapsed)
        );
        assert!(started.elapsed() >= Duration::from_millis(50));
        assert_eq!(service.waiting(), 0, "the elapsed read dropped its wake-up");
    }

    #[tokio::test]
    async fn a_connection_refuses_held_reads_past_its_cap_and_a_cancelled_read_frees_its_place() {
        let service = Holding::new();
        let (sender, _, _) = session_holding(
            service.clone(),
            TransportBudget::new(32 * 1024),
            IDLE_TIMEOUT,
            1,
        )
        .await;
        let first = send_held(&sender, 0, 10_000).await;
        settle(&service, 1).await;
        assert_eq!(
            receive(send_held(&sender, 0, 10_000).await).await,
            SegReply::Refused(SegRefusal::Busy),
            "past the cap a held read is refused at once, not queued",
        );

        // Cancellation: dropping the call resets its stream, and the keeper
        // drops the waiter and the connection's place.
        drop(first);
        settle(&service, 0).await;
        let second = send_held(&sender, 0, 10_000).await;
        settle(&service, 1).await;
        service.tail.send_replace(1);
        assert_eq!(
            receive(second).await,
            SegReply::Owner(OwnerReply::Tail(at(1)))
        );
    }

    /// SPEC §7.4: at its peer's certificate end a held read is answered at
    /// once with the definite busy refusal, and its waiter dropped.
    #[tokio::test]
    async fn a_held_read_is_refused_at_its_peers_certificate_end() {
        let service = Holding::new();
        let through = wall_ms() + 300;
        let (sender, server, _) = session_until(
            service.clone(),
            TransportBudget::new(32 * 1024),
            IDLE_TIMEOUT,
            HELD_PER_CONNECTION,
            PeerExpiry::through(through),
        )
        .await;
        let held = send_held(&sender, 0, 10_000).await;
        settle(&service, 1).await;
        assert_eq!(
            receive(held).await,
            SegReply::Refused(SegRefusal::PeerExpired)
        );
        assert!(wall_ms() > through);
        settle(&service, 0).await;
        let error = timeout(DEADLINE, server)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    #[tokio::test]
    async fn a_closed_connection_drops_its_held_reads() {
        let service = Holding::new();
        let (sender, server, _) = session(
            service.clone(),
            TransportBudget::new(32 * 1024),
            IDLE_TIMEOUT,
        )
        .await;
        let held = send_held(&sender, 0, 10_000).await;
        settle(&service, 1).await;
        server.abort();
        settle(&service, 0).await;
        drop(held);
    }
}
