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
    }
}

async fn session(
    service: Arc<dyn SegmentService>,
    budget: Budget,
    idle: Duration,
) -> (
    h2::client::SendRequest<Bytes>,
    JoinHandle<io::Result<()>>,
    JoinHandle<Result<(), h2::Error>>,
) {
    let (client, server) = tokio::io::duplex(128 * 1024);
    let server = tokio::spawn(async move { serve_streams(server, caller(), service, &budget, idle).await });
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
    sender.clone().ready().await.unwrap().send_request(head, false).unwrap()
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
    let service = Arc::new(Blocked { entered: Notify::new(), release: Mutex::new(blocker) });
    let (sender, _, _) = session(service.clone(), Budget::new(32 * 1024), IDLE_TIMEOUT).await;
    let first = send(&sender, 0).await;
    timeout(DEADLINE, service.entered.notified()).await.unwrap();

    let second = send(&sender, 1).await;
    assert_eq!(receive(second).await, SegReply::Refused(SegRefusal::Malformed));
    release.send(()).unwrap();
    assert_eq!(receive(first).await, SegReply::Refused(SegRefusal::NotFound));
}

#[tokio::test]
async fn a_disconnected_call_holds_its_bytes_until_the_decision_exits() {
    let (release, blocker) = mpsc::channel();
    let service = Arc::new(Blocked { entered: Notify::new(), release: Mutex::new(blocker) });
    let budget = Budget::new(8 * 1024);
    let (first, server, _) = session(service.clone(), budget.clone(), IDLE_TIMEOUT).await;
    let (second, _, _) = session(service.clone(), budget.clone(), IDLE_TIMEOUT).await;
    let blocked = send(&first, 0).await;
    timeout(DEADLINE, service.entered.notified()).await.unwrap();

    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
    drop(blocked);
    let (refused, _body) = begin(&second, 1).await;
    assert_eq!(timeout(DEADLINE, refused).await.unwrap().unwrap_err().reason(), Some(Reason::REFUSED_STREAM));
    release.send(()).unwrap();
    timeout(DEADLINE, async {
        while budget.request(1).is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(receive(send(&second, 1).await).await, SegReply::Refused(SegRefusal::Malformed));
}

#[tokio::test(start_paused = true)]
async fn the_keeper_closes_an_idle_socket_with_a_live_client_handle() {
    let (_release, blocker) = mpsc::channel();
    let service = Arc::new(Blocked { entered: Notify::new(), release: Mutex::new(blocker) });
    let (sender, server, client) = session(service, Budget::new(8 * 1024), IDLE_TIMEOUT).await;
    timeout(IDLE_TIMEOUT + HANDSHAKE_TIMEOUT + DEADLINE, server).await.unwrap().unwrap().unwrap();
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

    let budget = Budget::new(192 * 1024);
    let (sender, _, _) = session(Arc::new(LargeReply), budget.clone(), IDLE_TIMEOUT).await;
    let response = timeout(DEADLINE, send(&sender, 1).await).await.unwrap().unwrap();
    let len = body_len(response.headers()).unwrap();
    assert!(len > 64 * 1024);
    assert!(budget.reply(32 * 1024).is_none());
    let body = timeout(DEADLINE, receive_body(response.into_body(), len)).await.unwrap().unwrap();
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
