//! Local IDEAL §0 Logkeeper measurement harness over 3 live mTLS keepers
//! (`SegmentStore` WAL on disk), real `keyhome::SegmentKeys` (dual-bucket
//! unversioned key home + cached pool KEK), and an in-memory head register.
//!
//! Measures:
//! 1. Append latency within a zone (loopback mTLS): 1-record and 32-record
//!    batches (256 B and 4 KiB payloads), with full durability
//!    (`F_FULLFSYNC` on Apple platforms).
//! 2. Fresh-read latency (`Log::fresh`, warm mTLS connections).
//! 3. Segment roll cost (`Log::reseal`: fence + repair + parallel `K_S` create
//!    in dual-bucket `KeyHome` + 3-keeper genesis + head CAS).
//! 4. Segment drop cost (`Log::drop_segment`: `admit_drop` + `Checkpoint::verify`
//!    + `K_S` tombstone in dual-bucket `KeyHome` + 3-keeper `Drop`).
//!
//! Run with:
//!   cargo run --release --features key-home --example log-measure

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use keyhome::{
    FileKeyBucket, FileKms, KeyHome, MemoryKeyBucket, MemoryKms, SegmentKeys as KeyHomeSegmentKeys,
};
use logkeeper::MemoryRegisters;
use logkeeper::TransportPort;
use logkeeper::{KeeperSet, Log, LogConfig};
use logkeeper_contract::{
    Birth, CellId, ColdImage, DbId, DbRef, Digest32, FeedKey, FetchedRoot, Head, HeadVersion,
    KeeperId as ContractKeeperId, Lsn, Member, Next, PoolId, Record, RootBasis, RootFetch,
    SegmentRef, Writer, Zone, root_digest,
};
use logkeeper_net::{NodeIdentity, StaticDiscovery, connect};
use logkeeper_server::Config;
use parking_lot::Mutex;
use rcgen::{
    BasicConstraints, CertificateParams, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, SanType,
};
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

// The benchmark uses opaque commitments without opening them.
const PLAIN_COMMIT: Digest32 = [0; 32];

struct MapRoots(Mutex<HashMap<(DbRef, Digest32), FetchedRoot>>);

impl MapRoots {
    fn new() -> Self {
        Self(Mutex::new(HashMap::new()))
    }

    fn put(&self, root: Bytes, db: DbRef, through: Lsn, chain: Digest32, basis: RootBasis) {
        let dig = root_digest(&root);
        self.0.lock().insert(
            (db.clone(), dig),
            FetchedRoot {
                bytes: root,
                db,
                through,
                chain,
                basis,
            },
        );
    }
}

impl RootFetch for MapRoots {
    fn fetch_root(&self, db: &DbRef, digest: &Digest32) -> Option<FetchedRoot> {
        self.0.lock().get(&(db.clone(), *digest)).cloned()
    }
}

fn ca_pem() -> (Issuer<'static, KeyPair>, String) {
    let mut params = CertificateParams::default();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let key = KeyPair::generate().expect("ca key");
    let cert = params.self_signed(&key).expect("ca cert");
    let pem = cert.pem();
    (Issuer::new(params, key), pem)
}

fn cert_pem(issuer: &Issuer<'_, KeyPair>, id: u128, cell: &str, pool: &str) -> (String, String) {
    let key = KeyPair::generate().expect("node key");
    let mut params = CertificateParams::default();
    let uuid = uuid::Uuid::from_u128(id);
    params.subject_alt_names = [
        format!("urn:logkeeper:node:{uuid}"),
        format!("urn:logkeeper:cell:{cell}"),
        format!("urn:logkeeper:pool:{pool}"),
    ]
    .into_iter()
    .chain(default_domain(pool))
    .map(|uri| SanType::URI(uri.try_into().expect("san")))
    .collect();
    params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    let cert = params.signed_by(&key, issuer).expect("sign cert");
    (cert.pem(), key.serialize_pem())
}

struct Stats {
    n: usize,
    p50_us: f64,
    p95_us: f64,
    p99_us: f64,
    max_us: f64,
    ops_per_sec: f64,
}

fn summarize(samples: &[Duration], elapsed: Duration) -> Stats {
    let mut us: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1e6).collect();
    us.sort_by(|a, b| a.total_cmp(b));
    let at = |q: f64| -> f64 {
        let idx = ((us.len() as f64 - 1.0) * q).round() as usize;
        us[idx.min(us.len() - 1)]
    };
    Stats {
        n: us.len(),
        p50_us: at(0.50),
        p95_us: at(0.95),
        p99_us: at(0.99),
        max_us: *us.last().unwrap_or(&0.0),
        ops_per_sec: us.len() as f64 / elapsed.as_secs_f64(),
    }
}

fn print_row(label: &str, s: &Stats) {
    println!(
        "{label:<46} n={:<4} p50={:>8.1}us p95={:>8.1}us p99={:>8.1}us max={:>9.1}us ({:>8.1} ops/s)",
        s.n, s.p50_us, s.p95_us, s.p99_us, s.max_us, s.ops_per_sec
    );
}

fn hot_seg(head: &Head) -> SegmentRef {
    match head {
        Head::Hot { genesis, .. } => SegmentRef::new(genesis.clone()),
        other => panic!("expected Hot head, got {other:?}"),
    }
}

async fn run_suite(label: &str, file_keyhome: bool) {
    let dir = tempfile::tempdir().expect("tempdir");
    let (issuer, ca_pem_str) = ca_pem();
    let ca_path = dir.path().join("ca.pem");
    std::fs::write(&ca_path, &ca_pem_str).expect("write ca");

    let stop = CancellationToken::new();
    let mut servers = Vec::new();
    let mut discovery_entries = Vec::new();
    let mut members = Vec::new();

    for k in 1u128..=3 {
        let zone = Zone::new(format!("z{k}")).expect("keeper zone");
        let (cert, key) = cert_pem(&issuer, k, "c", PoolId::KEEPERS);
        let cert_path = dir.path().join(format!("k{k}.pem"));
        let key_path = dir.path().join(format!("k{k}.key"));
        std::fs::write(&cert_path, &cert).expect("write cert");
        std::fs::write(&key_path, &key).expect("write key");

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        discovery_entries.push((ContractKeeperId(k), addr.to_string()));
        members.push(Member {
            keeper: ContractKeeperId(k),
            zone: zone.clone(),
        });

        let cfg = Config {
            keeper: uuid::Uuid::from_u128(k),
            listen: addr,
            extra_listen: Vec::new(),
            in_flight_memory_mib: 256,
            metrics_listen: None,
            metrics_bearer_token_file: None,
            data: dir.path().join(format!("keeper-{k}")),
            zone,
            certificate: cert_path,
            private_key: key_path,
            ca: ca_path.clone(),
            quiet_ms: 1_000,
            capacity: 4096,
            draining: false,
            segment_expiry_secs: 3600,
            hints: None,
            advance_directory: None,
            identity_reload_ms: 60_000,
        };
        servers.push(tokio::spawn(cfg.serve(vec![listener], stop.clone())));
    }

    let (primary, secondary, kms): (
        Arc<dyn logkeeper_proto::Bucket>,
        Arc<dyn logkeeper_proto::Bucket>,
        Arc<dyn keyhome::Kms>,
    ) = if file_keyhome {
        (
            Arc::new(FileKeyBucket::new("kh-primary", dir.path().join("kh-a"))),
            Arc::new(FileKeyBucket::new("kh-secondary", dir.path().join("kh-b"))),
            Arc::new(FileKms::open(dir.path().join("kms.key")).expect("kms")),
        )
    } else {
        (
            Arc::new(MemoryKeyBucket::new("kh-primary")),
            Arc::new(MemoryKeyBucket::new("kh-secondary")),
            Arc::new(MemoryKms::new(keyhome::Key32::new([0x5A; 32]))),
        )
    };
    let key_home = Arc::new(
        KeyHome::open("bench", primary, secondary)
            .await
            .expect("open keyhome"),
    );
    let seg_keys = Arc::new(KeyHomeSegmentKeys::new(key_home, kms));

    // Writer and reader nodes in cell `c`, pool `p`.
    let make_log = |node_id: u128,
                    registers: Arc<MemoryRegisters>,
                    roots: Arc<MapRoots>,
                    keys: Arc<KeyHomeSegmentKeys>| {
        let (cert, key) = cert_pem(&issuer, node_id, "c", "p");
        let identity =
            NodeIdentity::from_pem_bytes(cert.as_bytes(), key.as_bytes(), ca_pem_str.as_bytes())
                .expect("node identity");
        let verifier = Arc::new(identity.identity_verifier());
        let port = Arc::new(TransportPort::new(connect(
            identity,
            Arc::new(StaticDiscovery::new(discovery_entries.clone())),
        )));
        Log::new(
            port,
            registers,
            keys,
            KeeperSet::new(members.clone()),
            CellId::new("c").unwrap(),
            logkeeper_contract::DomainId::new("domain").unwrap(),
            PoolId::new("p").unwrap(),
            LogConfig::new(Duration::from_millis(1_000)),
            verifier,
            roots,
        )
        .expect("log")
    };

    let registers = Arc::new(MemoryRegisters::new());
    let roots = Arc::new(MapRoots::new());
    let writer = make_log(100, registers.clone(), roots.clone(), seg_keys.clone());
    let reader = make_log(101, registers.clone(), roots.clone(), seg_keys.clone());

    let db = DbRef {
        cell: CellId::new("c").unwrap(),
        pool: PoolId::new("p").unwrap(),
        db: DbId(1),
    };
    let cold = writer
        .birth(
            &db,
            Birth {
                image: ColdImage::empty(Bytes::from_static(b"empty")),
                feed_key: FeedKey::for_database(db.db),
                after: HeadVersion(0),
            },
        )
        .await
        .expect("birth");
    let (head, seg_writer) = writer
        .seal(&db, cold.version, Next::Hot { checkpoint: None })
        .await
        .expect("wake")
        .into_parts();
    // The segment's only writer: every append, checkpoint and roll goes through it.
    let mut seg_writer: Box<dyn Writer> = seg_writer.expect("a wake installs a writer");
    let mut seg = hot_seg(&head.value);
    let mut next_lsn = Lsn(1);

    println!("\n=== {label} (3 live mTLS keepers on loopback) ===");

    // Warmup connections and pool KEK cache.
    for _ in 0..20 {
        seg_writer
            .send(next_lsn, vec![Record::plain(vec![0xAA; 256], PLAIN_COMMIT)])
            .unwrap()
            .await
            .expect("warmup append");
        next_lsn.0 += 1;
    }
    for _ in 0..20 {
        let _ = reader.fresh(&db).await.expect("warmup fresh");
    }

    // 1. Append latency: 1 record x 256 B
    {
        let iters = 200;
        let payload = Bytes::from(vec![0x11; 256]);
        let mut samples = Vec::with_capacity(iters);
        let t0 = Instant::now();
        for _ in 0..iters {
            let s = Instant::now();
            seg_writer
                .send(next_lsn, vec![Record::plain(payload.clone(), PLAIN_COMMIT)])
                .unwrap()
                .await
                .expect("append 1x256B");
            samples.push(s.elapsed());
            next_lsn.0 += 1;
        }
        print_row(
            "append 1 rec x 256 B (1 quorum RTT)",
            &summarize(&samples, t0.elapsed()),
        );
    }

    // 2. Append latency: 1 record x 4 KiB
    {
        let iters = 200;
        let payload = Bytes::from(vec![0x22; 4096]);
        let mut samples = Vec::with_capacity(iters);
        let t0 = Instant::now();
        for _ in 0..iters {
            let s = Instant::now();
            seg_writer
                .send(next_lsn, vec![Record::plain(payload.clone(), PLAIN_COMMIT)])
                .unwrap()
                .await
                .expect("append 1x4KiB");
            samples.push(s.elapsed());
            next_lsn.0 += 1;
        }
        print_row(
            "append 1 rec x 4 KiB (1 quorum RTT)",
            &summarize(&samples, t0.elapsed()),
        );
    }

    // 3. Append latency: 32 records x 256 B (8 KiB batch)
    {
        let iters = 200;
        let payload = Bytes::from(vec![0x33; 256]);
        let mut samples = Vec::with_capacity(iters);
        let t0 = Instant::now();
        for _ in 0..iters {
            let batch: Vec<Record> = (0..32)
                .map(|_| Record::plain(payload.clone(), PLAIN_COMMIT))
                .collect();
            let s = Instant::now();
            seg_writer
                .send(next_lsn, batch)
                .unwrap()
                .await
                .expect("append 32x256B");
            samples.push(s.elapsed());
            next_lsn.0 += 32;
        }
        print_row(
            "append 32 recs x 256 B batch",
            &summarize(&samples, t0.elapsed()),
        );
    }

    // 4. Fresh-read latency (Log::fresh)
    {
        let iters = 300;
        let mut samples = Vec::with_capacity(iters);
        let t0 = Instant::now();
        for _ in 0..iters {
            let s = Instant::now();
            let fresh = reader.fresh(&db).await.expect("fresh");
            assert!(matches!(fresh, logkeeper_contract::Fresh::Hot { .. }));
            samples.push(s.elapsed());
        }
        print_row(
            "fresh read (head GET + 1 quorum Query RTT)",
            &summarize(&samples, t0.elapsed()),
        );
    }

    // 5. Segment roll (reseal) + drop_segment cost (dual FileBucket KeyHome + 3 mTLS keepers)
    {
        let iters = 50;
        let mut roll_samples = Vec::with_capacity(iters);
        let mut drop_samples = Vec::with_capacity(iters);
        let t_roll = Instant::now();
        let mut drop_total = Duration::ZERO;
        for i in 0..iters {
            // Write one record on the current segment so checkpoint covers E(S).
            let app = seg_writer
                .send(next_lsn, vec![Record::plain(vec![0x44; 256], PLAIN_COMMIT)])
                .unwrap()
                .await
                .expect("pre-roll append");
            let end_lsn = next_lsn;
            next_lsn.0 += 1;

            let root = Bytes::from(format!("root-roll-{i}"));
            let cp = seg_writer
                .checkpoint(end_lsn, root_digest(&root), Lsn(0))
                .expect("checkpoint");
            roots.put(
                root,
                db.clone(),
                end_lsn,
                app.chain,
                RootBasis::Checkpoint(Box::new(cp.clone())),
            );

            let old_seg = seg.clone();
            let s_roll = Instant::now();
            seg_writer = seg_writer.reseal(Some(cp.clone())).await.expect("reseal");
            roll_samples.push(s_roll.elapsed());
            seg = seg_writer.segment().clone();

            let s_drop = Instant::now();
            writer
                .drop_segment(&old_seg, &cp)
                .await
                .expect("drop_segment");
            let d = s_drop.elapsed();
            drop_samples.push(d);
            drop_total += d;
        }
        let roll_total: Duration = roll_samples.iter().copied().sum();
        print_row(
            "segment roll (reseal: fence+K_S+genesis+CAS)",
            &summarize(&roll_samples, roll_total),
        );
        print_row(
            "segment drop (verify+K_S tombstone+3x Drop)",
            &summarize(&drop_samples, drop_total),
        );
        let _ = t_roll;
    }

    stop.cancel();
    for s in servers {
        let _ = s.await;
    }
}

#[tokio::main(worker_threads = 4)]
async fn main() {
    run_suite("Dual FileKeyBucket + FileKms KeyHome", true).await;
    run_suite("MemoryKeyBucket + MemoryKms KeyHome", false).await;
}

/// The storage domain SAN a test certificate of `pool` names: one for a data
/// pool, none for a reserved pool (R88).
fn default_domain(pool: &str) -> Option<String> {
    (pool != "keepers" && pool != "control").then(|| "urn:logkeeper:domain:domain".to_owned())
}
