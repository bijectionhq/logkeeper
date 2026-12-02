use std::fs;

use bytes::Bytes;
use rcgen::{CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, SanType};

use super::{*, mux::Mux};

const CLIENT: &str = "urn:logkeeper:client:writer";
const READ_ONLY: &str = "urn:logkeeper:client:reader";

fn test_sync_mode() -> SyncMode {
    #[cfg(feature = "testing")]
    {
        SyncMode::Fsync
    }
    #[cfg(not(feature = "testing"))]
    {
        SyncMode::Full
    }
}

pub(in crate::stream) fn ca(path: &Path) -> Issuer<'static, KeyPair> {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let name = path.file_stem().unwrap().to_str().unwrap();
    params.distinguished_name.push(DnType::CommonName, name);
    let key = KeyPair::generate().unwrap();
    fs::write(path, params.self_signed(&key).unwrap().pem()).unwrap();
    Issuer::new(params, key)
}

fn credentials(
    dir: &Path,
    name: &str,
    uri: &str,
    purpose: ExtendedKeyUsagePurpose,
    issuer: &Issuer<KeyPair>,
    roots: &Path,
) -> Credentials {
    credentials_with_usages(dir, name, uri, vec![purpose], issuer, roots)
}

pub(in crate::stream) fn credentials_with_usages(
    dir: &Path,
    name: &str,
    uri: &str,
    purposes: Vec<ExtendedKeyUsagePurpose>,
    issuer: &Issuer<KeyPair>,
    roots: &Path,
) -> Credentials {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::default();
    params.subject_alt_names = vec![SanType::URI(uri.try_into().unwrap())];
    params.extended_key_usages = purposes;
    let cert = params.signed_by(&key, issuer).unwrap();
    let certificate = dir.join(format!("{name}.pem"));
    let private_key = dir.join(format!("{name}.key"));
    fs::write(&certificate, cert.pem()).unwrap();
    fs::write(&private_key, key.serialize_pem()).unwrap();
    Credentials {
        certificate,
        private_key,
        ca: roots.to_owned(),
    }
}

#[test]
fn a_closed_runtime_refuses_the_first_unsent_mux_call() {
    let (complete, answer) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let handle = runtime.handle().clone();
        drop(runtime);

        let config = ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_protocol_versions(&[&TLS13])
            .unwrap()
            .with_root_certificates(RootCertStore::empty())
            .with_no_client_auth();
        let mux = Mux::new(
            KeeperId(1),
            "127.0.0.1:1".to_owned(),
            TlsConnector::from(Arc::new(config)),
            Duration::from_secs(1),
        );
        let request = MeasuredRequest::new(&Request::Check {
            stream: StreamId(1),
            epoch: Epoch(1),
        });
        let outcome = handle.block_on(mux.call(request));
        complete.send(outcome).unwrap();
    });
    let outcome = answer
        .recv_timeout(Duration::from_secs(5))
        .expect("a closed runtime must not spin trying to reopen the mux");
    worker.join().unwrap();
    assert!(matches!(outcome, Err(TransportError::Unreachable)));
}

#[tokio::test]
async fn loopback_mtls_checks_certificate_authority_uri_and_route() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let roots = dir.join("ca.pem");
    let other_roots = dir.join("other-ca.pem");
    let root = ca(&roots);
    let other = ca(&other_roots);
    let keeper = uuid::Uuid::from_u128(1);
    let id = KeeperId(keeper.as_u128());
    let server = credentials(
        dir,
        "keeper",
        &format!("{KEEPER_URI}{keeper}"),
        ExtendedKeyUsagePurpose::ServerAuth,
        &root,
        &roots,
    );
    let writer = credentials(
        dir,
        "writer",
        CLIENT,
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let refused = credentials(
        dir,
        "refused",
        "urn:logkeeper:client:refused",
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let reader = credentials(
        dir,
        "reader",
        READ_ONLY,
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let untrusted = credentials(
        dir,
        "untrusted",
        CLIENT,
        ExtendedKeyUsagePurpose::ClientAuth,
        &other,
        &roots,
    );
    assert!(
        server.server(KeeperId(9)).is_err(),
        "daemon accepted wrong keeper certificate"
    );
    assert!(
        writer.server(id).is_err(),
        "daemon accepted a client URI for a keeper"
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let path = dir.join("keeper.json");
    fs::write(&path, serde_json::to_vec(&serde_json::json!({
        "keeper": keeper, "listen": address, "data": dir.join("data"), "zone": "test-zone",
        "tls": { "certificate": server.certificate, "private_key": server.private_key, "ca": server.ca },
        "clients": [CLIENT, READ_ONLY],
        "writers": [CLIENT],
        "limits": { "stream_quota_bytes": 1024, "max_record_bytes": 128, "round_bytes_per_stream": 256, "round_requests": 64 },
        "history": { "keys": [crate::stream::keeper::test_history_key(dir, id)] }
    })).unwrap()).unwrap();
    let config = Config::read(&path).unwrap();
    assert_eq!(config.listen, address);
    let stop = CancellationToken::new();
    let mut task = tokio::spawn(config.serve(listener, stop.clone()));

    let provider = Arc::new(ring::default_provider());
    let verifier = KeeperVerifier {
        roots: writer.root_store().unwrap(),
        algorithms: provider.signature_verification_algorithms,
    };
    let mut retired = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13]).unwrap()
        .dangerous().with_custom_certificate_verifier(Arc::new(verifier))
        .with_client_auth_cert(certificates(&writer.certificate).unwrap(), writer.key().unwrap())
        .unwrap();
    retired.alpn_protocols = vec![b"logkeeper-stream-v2".to_vec()];
    retired.enable_sni = false;
    let rejected = TlsConnector::from(Arc::new(retired))
        .connect(ServerName::try_from("logkeeper").unwrap(), TcpStream::connect(address).await.unwrap())
        .await;
    assert!(matches!(
        rejected.err().and_then(|error| error.into_inner())
            .and_then(|error| error.downcast::<rustls::Error>().ok()).as_deref(),
        Some(rustls::Error::AlertReceived(rustls::AlertDescription::NoApplicationProtocol))
    ));

    let deadline = Duration::MAX;
    let address = address.to_string();
    let transport = TcpTransport::new(&writer, [(id, address.clone())], deadline).unwrap();
    let genesis = crate::stream::wire::test_genesis(11, [id, KeeperId(2), KeeperId(3)]);
    let stream = genesis.stream_id();
    let epoch = Epoch(1);
    let create = transport.call(
        id,
        Request::Create {
            genesis,
            roster: Vec::new(),
        },
    );
    let created = tokio::select! {
        reply = create => reply.unwrap(),
        server = &mut task => panic!("keeper stopped before serving create: {server:?}"),
    };
    assert_eq!(created, Reply::Created);
    let seal = Request::Seal {
        stream,
        epoch,
        proposal: 1,
        chain_head: LinkIndex(0),
        certified: None,
    };
    let Reply::Sealed { view, .. } = transport.call(id, seal).await.unwrap() else {
        panic!("TLS writer did not seal");
    };
    assert_eq!(
        view.promised,
        Some((epoch, Identity::from(CLIENT), 1)),
        "the promise must contain the authenticated certificate URI"
    );
    // The keeper is a member, so its replies carry shares of its committed head.
    assert!(matches!(
        transport
            .call(
                id,
                Request::Sync {
                    stream,
                    epoch,
                    floor: Lsn(1),
                    bookmark: None,
                    replay: None,
                    from: Lsn(1),
                    entries: records_entries(vec![]),
                    head: Lsn(0),
                    complete: true,
                    chain_head: LinkIndex(0),
                    certified: None,
                    leaves: Vec::new(),
                }
            )
            .await
            .unwrap(),
        Reply::Synced {
            tail: Lsn(0),
            admission: None,
            ..
        }
    ));
    assert!(matches!(
        transport
            .call(
                id,
                Request::Append {
                    stream,
                    epoch,
                    at: Lsn(1),
                    entries: records_entries(vec![Bytes::from_static(b"record")]),
                    head: Lsn(1),
                    chain_head: LinkIndex(0),
                    certified: None,
                }
            )
            .await
            .unwrap(),
        Reply::Appended {
            tail: Lsn(1),
            chain_tail: LinkIndex(0),
            admission: None,
            ..
        }
    ));
    let read = Request::Read {
        stream,
        from: Lsn(1),
        max: 1,
        wait_ms: 0,
    };
    let reader = TcpTransport::new(&reader, [(id, address.clone())], deadline).unwrap();
    assert!(matches!(
        reader.call(id, read.clone()).await.unwrap(),
        Reply::Records { .. }
    ));
    for request in [
        Request::Create {
            genesis: crate::stream::wire::test_genesis(12, [id, KeeperId(2), KeeperId(3)]),
            roster: Vec::new(),
        },
        Request::Seal {
            stream,
            epoch: Epoch(2),
            proposal: 1,
            chain_head: LinkIndex(0),
            certified: None,
        },
    ] {
        assert_eq!(
            reader.call(id, request).await.unwrap(),
            Reply::Refused(Refusal::Unauthorized),
            "reader reached a writer verb"
        );
    }
    assert_eq!(
        transport.call(id, read.clone()).await.unwrap(),
        Reply::Records {
            floor: Lsn(1),
            records: vec![(Lsn(1), Bytes::from_static(b"record"))],
            head: Lsn(1),
        }
    );
    let (tls, _) = writer.client().unwrap();
    let retired = tls.with_alpn(vec![b"logkeeper-stream/2".to_vec()]);
    let socket = TcpStream::connect(&address).await.unwrap();
    let name = ServerName::try_from("logkeeper").unwrap();
    let handshake = timeout(Duration::from_secs(5), retired.connect(name, socket))
        .await
        .unwrap();
    assert!(handshake.is_err(), "negotiated the retired stream protocol");

    let wrong_roots = Credentials {
        ca: other_roots,
        ..writer.clone()
    };
    for (credentials, label) in [
        (refused, "unauthorized URI"),
        (untrusted, "untrusted client authority"),
        (wrong_roots, "untrusted keeper authority"),
    ] {
        let denied = TcpTransport::new(&credentials, [(id, address.clone())], deadline).unwrap();
        assert!(
            matches!(
                denied.call(id, read.clone()).await,
                Err(TransportError::Protocol(_) | TransportError::Unreachable)
            ),
            "accepted {label}"
        );
    }
    let wrong = KeeperId(9);
    let wrongly_routed = TcpTransport::new(&writer, [(wrong, address)], deadline).unwrap();
    assert_eq!(
        wrongly_routed.call(wrong, read).await,
        Err(TransportError::Protocol(
            "keeper URI does not match route".into()
        ))
    );
    stop.cancel();
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn writer_round_trips_through_three_tls_keepers() {
    use journal_contract::{Journal, JournalError};

    use crate::stream::writer::Writer;

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let roots = dir.join("ca.pem");
    let root = ca(&roots);
    let writer_credentials = credentials(
        dir,
        "writer",
        CLIENT,
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let successor_uri = "urn:logkeeper:client:successor";
    let successor_credentials = credentials(
        dir,
        "successor",
        successor_uri,
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let reader_credentials = credentials(
        dir,
        "reader",
        READ_ONLY,
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let stop = CancellationToken::new();
    let mut routes = Vec::new();
    let mut tasks = Vec::new();
    for zone in 0..3 {
        let keeper = uuid::Uuid::from_u128(zone + 1);
        let name = format!("keeper-{zone}");
        let tls = credentials(
            dir,
            &name,
            &format!("{KEEPER_URI}{keeper}"),
            ExtendedKeyUsagePurpose::ServerAuth,
            &root,
            &roots,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap();
        let config = Config {
            keeper,
            listen,
            metrics_listen: None,
            data: dir.join(name),
            zone: format!("test-zone-{zone}"),
            tls,
            clients: vec![CLIENT.into(), successor_uri.into(), READ_ONLY.into()],
            writers: vec![CLIENT.into(), successor_uri.into()],
            publication_peers: None,
            limits: Limits::default(),
            history: test_history(dir, keeper),
            clock: None,
            sync_mode: test_sync_mode(),
            scrub: Default::default(),
        };
        tasks.push(tokio::spawn(config.serve(listener, stop.clone())));
        routes.push(format!("{keeper}@{listen}"));
    }

    let url = format!("logkeeper+tls://{}", routes.join(","));
    let open = |credentials: &Credentials| {
        let (transport, keepers) = TcpTransport::open(&url, credentials, Duration::MAX).unwrap();
        Writer::new(Arc::new(transport), keepers, crate::stream::wire::test_anchor()).unwrap()
    };
    let writer = open(&writer_credentials);
    let successor = open(&successor_credentials);
    let reader = open(&reader_credentials);
    // Placement comes from the roster of the verified journal chain.
    let genesis = writer.genesis().await.unwrap();
    let stream = writer.create(genesis).await.unwrap();
    assert_eq!(writer.seal(stream, Epoch(1)).await, Ok(Lsn(0)));
    let payload = Bytes::from_static(b"over TLS");
    assert_eq!(
        writer
            .append(stream, Epoch(1), Lsn(1), vec![payload.clone()])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(
        successor.seal(stream, Epoch(1)).await,
        Err(JournalError::Fenced { current: Epoch(1) }),
        "a different certificate identity must be fenced at the same epoch"
    );
    assert_eq!(writer.clone().seal(stream, Epoch(1)).await, Ok(Lsn(1)));
    let restarted = open(&writer_credentials);
    assert_eq!(
        restarted.seal(stream, Epoch(1)).await,
        Err(JournalError::Fenced { current: Epoch(1) })
    );
    assert_eq!(successor.seal(stream, Epoch(2)).await, Ok(Lsn(1)));
    assert_eq!(reader.head(stream).await, Ok(Lsn(1)));
    assert_eq!(
        reader
            .read(stream, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), payload)]
    );
    assert_eq!(
        reader.seal(stream, Epoch(3)).await,
        Err(JournalError::Unavailable)
    );
    assert_eq!(
        writer.append(stream, Epoch(1), Lsn(2), vec![Bytes::new()]).await,
        Err(JournalError::Fenced { current: Epoch(2) })
    );
    successor.trim(stream, Epoch(2), Lsn(1)).await.unwrap();
    assert_eq!(
        reader.read(stream, Lsn(1), 1, Duration::ZERO).await,
        Err(JournalError::Trimmed { floor: Lsn(2) })
    );
    successor.delete(stream).await.unwrap();
    assert_eq!(reader.head(stream).await, Err(JournalError::Deleted));

    stop.cancel();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
}

/// Forward TCP connections to `target` and count them.
async fn counting_proxy(target: SocketAddr) -> (SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let accepted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = accepted.clone();
    tokio::spawn(async move {
        while let Ok((mut client, _)) = listener.accept().await {
            count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tokio::spawn(async move {
                let mut server = TcpStream::connect(target).await?;
                tokio::io::copy_bidirectional(&mut client, &mut server).await
            });
        }
    });
    (address, accepted)
}

#[tokio::test]
async fn concurrent_calls_share_one_connection_and_envelopes_authorize_each_request() {
    use std::sync::atomic::Ordering::Relaxed;

    const CALLS: usize = 256;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let roots = dir.join("ca.pem");
    let root = ca(&roots);
    let keeper = uuid::Uuid::from_u128(7);
    let id = KeeperId(keeper.as_u128());
    let tls = credentials(
        dir,
        "keeper",
        &format!("{KEEPER_URI}{keeper}"),
        ExtendedKeyUsagePurpose::ServerAuth,
        &root,
        &roots,
    );
    let writer = credentials(
        dir,
        "writer",
        CLIENT,
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let reader = credentials(
        dir,
        "reader",
        READ_ONLY,
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let listen = listener.local_addr().unwrap();
    let limits = Limits {
        max_record_bytes: 4 * 1024 * 1024,
        ..Limits::default()
    };
    let config = Config {
        keeper,
        listen,
        metrics_listen: None,
        data: dir.join("data"),
        zone: "test-zone".into(),
        tls,
        clients: vec![CLIENT.into(), READ_ONLY.into()],
        writers: vec![CLIENT.into()],
        publication_peers: None,
        limits,
        history: test_history(dir, keeper),
        clock: None,
        sync_mode: test_sync_mode(),
        scrub: Default::default(),
    };
    let stop = CancellationToken::new();
    let task = tokio::spawn(config.serve(listener, stop.clone()));
    let (proxy, accepted) = counting_proxy(listen).await;
    let deadline = Duration::from_secs(30);
    let transport = TcpTransport::new(&writer, [(id, proxy.to_string())], deadline).unwrap();
    let ensemble = [id, KeeperId(2), KeeperId(3)];
    let genesis = |n: u128| crate::stream::wire::test_genesis(1000 + n, ensemble);

    let replies = futures::future::join_all((0..CALLS).map(|n| {
        transport.call(
            id,
            Request::Create {
                genesis: genesis(n as u128),
                roster: Vec::new(),
            },
        )
    }))
    .await;
    assert!(replies.iter().all(|reply| reply == &Ok(Reply::Created)));
    assert_eq!(
        accepted.load(Relaxed),
        1,
        "{CALLS} concurrent calls must share one keeper connection"
    );

    // Negative control: requests over the shared-connection size use exclusive channels.
    let large = Bytes::from(vec![0; SHARED_REQUEST_BYTES]);
    let before = accepted.load(Relaxed);
    let replies = futures::future::join_all((0..8u128).map(|n| {
        transport.call(
            id,
            Request::Append {
                stream: genesis(n).stream_id(),
                epoch: Epoch(1),
                at: Lsn(1),
                entries: records_entries(vec![large.clone()]),
                head: Lsn(0),
                chain_head: LinkIndex(0),
                certified: None,
            },
        )
    }))
    .await;
    assert!(replies.iter().all(Result::is_ok));
    assert!(
        accepted.load(Relaxed) - before > 1,
        "concurrent exclusive calls should have opened several connections"
    );

    let stream = genesis(0).stream_id();
    let observer = TcpTransport::new(&reader, [(id, proxy.to_string())], deadline).unwrap();
    // The idle time is a clock reading; compare the rest of the view.
    let idle = |reply: Reply| match reply {
        Reply::Envelope(mut replies) => {
            if let Some(Reply::Checked(view)) = replies.first_mut() {
                view.idle_ms = 0;
            }
            Reply::Envelope(replies)
        }
        reply => reply,
    };
    assert_eq!(
        idle(observer
            .call(
                id,
                Request::Envelope(vec![
                    Request::Check {
                        stream,
                        epoch: Epoch(0)
                    },
                    Request::Seal {
                        stream,
                        epoch: Epoch(1),
                        proposal: 1,
                        chain_head: LinkIndex(0),
                        certified: None,
                    },
                    Request::Read {
                        stream,
                        from: Lsn(1),
                        max: 1,
                        wait_ms: 0
                    },
                ])
            )
            .await
            .unwrap()),
        Reply::Envelope(vec![
            Reply::Checked(StreamView {
                promised: None,
                synced: None,
                tail: Lsn(0),
                head: Lsn(0),
                floor: Lsn(1),
                bookmark: None,
                replay: None,
                retained_bytes: Some(0),
                chain_tail: LinkIndex(0),
                chain_head: LinkIndex(0),
                certified: None,
                ledger_complete: true,
                idle_ms: 0,
                can_finish_publication: false,
            }),
            Reply::Refused(Refusal::Unauthorized),
            Reply::Records {
                floor: Lsn(1),
                records: Vec::new(),
                head: Lsn(0)
            },
        ]),
        "a read-only identity must be refused per request inside an envelope"
    );
    stop.cancel();
    task.await.unwrap().unwrap();
}

/// A keeper is lost for good. The repairer reconfigures the stream onto the
/// spare over mTLS, and a client that names the lost keeper in its URL still
/// starts and follows the change.
#[tokio::test]
async fn repair_moves_a_parked_stream_and_a_named_url_follows_it() {
    use journal_contract::Journal;

    use crate::stream::{
        repair::{Outcome, Repairer},
        wire::{test_anchor, test_genesis, test_member},
        writer::Writer,
    };

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let roots = dir.join("ca.pem");
    let root = ca(&roots);
    let repairer_uri = "urn:logkeeper:client:repair";
    let writer_credentials = credentials(
        dir,
        "writer",
        CLIENT,
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let repairer_credentials = credentials(
        dir,
        "repairer",
        repairer_uri,
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let zones = ["a", "b", "c", "c"];
    let mut keepers = Vec::new();
    for (index, zone) in zones.into_iter().enumerate() {
        let keeper = uuid::Uuid::from_u128(index as u128 + 1);
        let name = format!("keeper-{index}");
        let tls = credentials(
            dir,
            &name,
            &format!("{KEEPER_URI}{keeper}"),
            ExtendedKeyUsagePurpose::ServerAuth,
            &root,
            &roots,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap();
        let config = Config {
            keeper,
            listen,
            metrics_listen: None,
            data: dir.join(name),
            zone: zone.into(),
            tls,
            clients: vec![CLIENT.into(), repairer_uri.into()],
            writers: vec![CLIENT.into(), repairer_uri.into()],
            publication_peers: None,
            limits: Limits::default(),
            history: test_history(dir, keeper),
            clock: None,
            sync_mode: test_sync_mode(),
            scrub: Default::default(),
        };
        let stop = CancellationToken::new();
        let task = tokio::spawn(config.serve(listener, stop.clone()));
        keepers.push((keeper, listen, stop, task));
    }
    let entries: Vec<_> = keepers
        .iter()
        .map(|(keeper, listen, ..)| format!("{keeper}@{listen}"))
        .collect();
    let url = format!("logkeeper+tls://{}", entries.join(","));
    let ids: Vec<_> = keepers
        .iter()
        .map(|(keeper, ..)| KeeperId(keeper.as_u128()))
        .collect();

    // The application starts with three keepers and a spare in zone c.
    let (transport, named) =
        TcpTransport::open(&url, &writer_credentials, Duration::from_secs(5)).unwrap();
    assert_eq!(named, ids);
    let writer = Writer::new(Arc::new(transport), named, test_anchor()).unwrap();
    // The journal stream lives on the anchor's keepers; the spare enrolls in zone c.
    writer.create(test_anchor().genesis().clone()).await.unwrap();
    writer
        .seal(test_anchor().stream(), Epoch(1))
        .await
        .unwrap();
    writer
        .enroll(test_member(ids[3]), "c".into())
        .await
        .unwrap();
    let stream = writer
        .create(test_genesis(7, [ids[0], ids[1], ids[2]]))
        .await
        .unwrap();
    writer.seal(stream, Epoch(1)).await.unwrap();
    let payload = Bytes::from_static(b"before the loss");
    writer
        .append(stream, Epoch(1), Lsn(1), vec![payload.clone()])
        .await
        .unwrap();
    drop(writer);

    // Zone c loses its keeper for good.
    let (_, _, stop, task) = &mut keepers[2];
    stop.cancel();
    task.await.unwrap().unwrap();

    let routes = keepers
        .iter()
        .map(|(keeper, listen, ..)| (KeeperId(keeper.as_u128()), listen.to_string()));
    let repairer = Arc::new(
        TcpTransport::new(&repairer_credentials, routes, Duration::from_secs(5)).unwrap(),
    );
    let repair_writer = Writer::new(repairer.clone(), ids.clone(), test_anchor()).unwrap();
    let repairer = Repairer::new(repairer, repair_writer, ids.clone(), Duration::ZERO);
    let report = repairer.repair(ids[2], &[]).await;
    // The journal stream named the lost keeper too.
    assert_eq!(report.pending(), 0, "{report:?}");
    let repaired = report
        .outcomes
        .iter()
        .find_map(|(s, outcome)| match outcome {
            Outcome::Reconfigured { epoch } if *s == stream => Some(*epoch),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{report:?}"));

    // A fresh client still names the lost keeper first; opening does not need it.
    let (transport, named) =
        TcpTransport::open(&url, &writer_credentials, Duration::from_secs(5)).unwrap();
    let successor = Writer::new(Arc::new(transport), named, test_anchor()).unwrap();
    assert_eq!(
        successor
            // The repairer sealed `repaired`, so the successor seals above it.
            .seal(stream, Epoch(repaired.0 + 1))
            .await
            .map(|head| head >= Lsn(1)),
        Ok(true)
    );
    let page = successor
        .read(stream, Lsn(1), 1, Duration::ZERO)
        .await
        .unwrap();
    assert_eq!(page.records, [(Lsn(1), payload)]);
    // A keeper's identity comes from the URL, never from a connection.
    let unnamed = format!(
        "logkeeper+tls://{},{},{}",
        keepers[0].1, keepers[1].1, keepers[2].1
    );
    assert!(TcpTransport::open(&unnamed, &writer_credentials, Duration::from_secs(5)).is_err());
    for (_, _, stop, task) in keepers {
        stop.cancel();
        if !task.is_finished() {
            task.await.unwrap().unwrap();
        }
    }
}

#[test]
fn journal_urls_accept_named_entries_and_spares() {
    let [a, b, c, d] = [1, 2, 3, 4].map(uuid::Uuid::from_u128);
    let url = format!("logkeeper+tls://{a}@a:1,{b}@b:2,{c}@c:3,{d}@d:4");
    assert_eq!(
        parse_journal_url(&url).unwrap(),
        [
            (KeeperId(1), "a:1"),
            (KeeperId(2), "b:2"),
            (KeeperId(3), "c:3"),
            (KeeperId(4), "d:4")
        ]
    );
    for invalid in [
        format!("logkeeper+tls://{a}@a:1,{b}@b:2"),
        format!("logkeeper://{a}@a:1,{b}@b:2,{c}@c:3"),
        format!("logkeeper+tls://{a}@a:1,{b}@b:2,"),
        format!("logkeeper+tls://a:1,{b}@b:2,{c}@c:3"),
        format!("logkeeper+tls://nope@a:1,{b}@b:2,{c}@c:3"),
        format!("logkeeper+tls://00000000-0000-0000-0000-000000000000@a:1,{b}@b:2,{c}@c:3"),
        format!("logkeeper+tls://{a}@a:1/x,{b}@b:2,{c}@c:3"),
        format!("logkeeper+tls://{a}@a:1,{a}@b:2,{c}@c:3"),
    ] {
        assert!(parse_journal_url(&invalid).is_err(), "accepted {invalid}");
    }
}

/// A client starts while one keeper of its URL is unreachable: opening
/// contacts no keeper, the writer places, creates, writes and reads on the
/// two that answer, and reads rank the reachable keepers first.
#[tokio::test]
async fn a_client_starts_with_one_keeper_unreachable() {
    use journal_contract::Journal;

    use crate::stream::writer::Writer;

    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let roots = dir.join("ca.pem");
    let root = ca(&roots);
    let writer_credentials = credentials(
        dir,
        "writer",
        CLIENT,
        ExtendedKeyUsagePurpose::ClientAuth,
        &root,
        &roots,
    );
    let stop = CancellationToken::new();
    let mut entries = Vec::new();
    let mut tasks = Vec::new();
    for index in 0..3 {
        let keeper = uuid::Uuid::from_u128(index + 1);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let listen = listener.local_addr().unwrap();
        entries.push(format!("{keeper}@{listen}"));
        // The first keeper never starts: its port refuses connections.
        if index == 0 {
            drop(listener);
            continue;
        }
        let name = format!("keeper-{index}");
        let config = Config {
            keeper,
            listen,
            metrics_listen: None,
            data: dir.join(&name),
            zone: format!("zone-{index}"),
            tls: credentials(
                dir,
                &name,
                &format!("{KEEPER_URI}{keeper}"),
                ExtendedKeyUsagePurpose::ServerAuth,
                &root,
                &roots,
            ),
            clients: vec![CLIENT.into()],
            writers: vec![CLIENT.into()],
            publication_peers: None,
            limits: Limits::default(),
            history: test_history(dir, keeper),
            clock: None,
            sync_mode: test_sync_mode(),
            scrub: Default::default(),
        };
        tasks.push(tokio::spawn(config.serve(listener, stop.clone())));
    }
    let url = format!("logkeeper+tls://{}", entries.join(","));
    let (transport, keepers) =
        TcpTransport::open(&url, &writer_credentials, Duration::from_secs(5)).unwrap();
    let ids = [1, 2, 3].map(KeeperId);
    assert_eq!(keepers, ids);
    let transport = Arc::new(transport);
    let writer = Writer::new(
        transport.clone(),
        keepers,
        crate::stream::wire::test_anchor(),
    )
    .unwrap();
    let genesis = writer.genesis().await.unwrap();
    let stream = writer.create(genesis).await.unwrap();
    assert_eq!(writer.seal(stream, Epoch(1)).await, Ok(Lsn(0)));
    let payload = Bytes::from_static(b"two of three");
    assert_eq!(
        writer
            .append(stream, Epoch(1), Lsn(1), vec![payload.clone()])
            .await,
        Ok(Lsn(1))
    );
    assert_eq!(
        writer
            .read(stream, Lsn(1), 1, Duration::ZERO)
            .await
            .unwrap()
            .records,
        [(Lsn(1), payload)]
    );
    // The URL names the unreachable keeper first, but reads rank it last
    // once the reachable keepers answer.
    tokio::time::timeout(Duration::from_secs(5), async {
        while transport.read_order(ids)[2] != ids[0] {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the reachable keepers were never ranked first");
    stop.cancel();
    for task in tasks {
        task.await.unwrap().unwrap();
    }
}

fn test_history(dir: &Path, keeper: uuid::Uuid) -> HistoryConfig {
    HistoryConfig {
        keys: vec![crate::stream::keeper::test_history_key(
            dir,
            KeeperId(keeper.as_u128()),
        )],
    }
}
