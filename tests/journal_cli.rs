#![cfg(feature = "testing")]

use journal_history::{KeeperId, Signer};
use logkeeper::stream::journal::{sign_possession, verify_possession};

#[test]
fn enrollment_possession_binds_the_keeper_and_key() {
    let keeper = KeeperId(1);
    let signer = Signer::from_seed(&[1; 32]);
    let key = signer.public_key();
    let signature = sign_possession(keeper, &signer);
    assert!(verify_possession(keeper, &key, &signature));
    assert!(!verify_possession(KeeperId(2), &key, &signature));
    assert!(!verify_possession(
        keeper,
        &Signer::from_seed(&[2; 32]).public_key(),
        &signature,
    ));
    assert!(!verify_possession(
        keeper,
        &key,
        &signer.sign(&[&b"logkeeper/committed\0"[..], &keeper.0.to_be_bytes(), &key].concat()),
    ));
}

mod kernel_bootstrap {
    use std::{collections::BTreeMap, sync::Mutex, time::Duration};

    use journal_contract::BoxFuture;
    use journal_history::{
        JournalId, KeeperId, Signer, StreamId,
        kernel::{IdentityId, Params, QUIET_MIN_MS},
    };
    use logkeeper::stream::{
        journal::kernel,
        kwire::{JoinRole, KReply, KRequest, Reply, Request, Transport, TransportError},
    };

    struct Bootstrap {
        enrollments: BTreeMap<KeeperId, Reply>,
        joins: Mutex<Vec<(KeeperId, StreamId)>>,
    }

    impl Transport for Bootstrap {
        fn identity_id(&self) -> IdentityId {
            [1; 32]
        }

        fn call(
            &self,
            keeper: KeeperId,
            request: Request,
        ) -> BoxFuture<'_, Result<Reply, TransportError>> {
            Box::pin(async move {
                match request {
                    Request::Enrollment => self
                        .enrollments
                        .get(&keeper)
                        .cloned()
                        .ok_or(TransportError::Unreachable),
                    Request::Kernel {
                        stream,
                        kernel:
                            KRequest::Join {
                                genesis,
                                role: JoinRole::Create,
                            },
                        certified: None,
                    } => {
                        assert_eq!(genesis.stream_id().unwrap(), stream);
                        assert!(
                            genesis
                                .members
                                .iter()
                                .any(|(member, _)| member.keeper == keeper)
                        );
                        self.joins.lock().unwrap().push((keeper, stream));
                        Ok(Reply::kernel(KReply::Joined))
                    }
                    _ => panic!("unexpected bootstrap request"),
                }
            })
        }
    }

    const PARAMS: Params = Params {
        n: 5,
        quiet_ms: QUIET_MIN_MS,
        quota_bytes: 4096,
        max_record_bytes: 1024,
        max_batch_bytes: 2048,
    };

    fn bootstrap() -> Bootstrap {
        let enrollments = (1..=5)
            .zip(["a", "a", "b", "b", "c"])
            .map(|(id, zone)| {
                let keeper = KeeperId(id);
                let signer = Signer::from_seed(&[id as u8; 32]);
                (
                    keeper,
                    kernel::enrollment(keeper, &signer, None, zone).unwrap(),
                )
            })
            .collect();
        Bootstrap {
            enrollments,
            joins: Mutex::default(),
        }
    }

    #[tokio::test]
    async fn journal_init_uses_five_possession_checked_keepers() {
        let transport = bootstrap();
        let keepers: Vec<_> = transport.enrollments.keys().copied().collect();
        let anchor = kernel::init(
            &transport,
            &keepers,
            JournalId(1),
            PARAMS,
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        assert_eq!(anchor.genesis().params, PARAMS);
        let joins = transport.joins.into_inner().unwrap();
        assert_eq!(
            joins,
            keepers
                .iter()
                .map(|&keeper| (keeper, anchor.stream()))
                .collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn journal_init_refuses_a_bad_possession_before_any_join() {
        let mut transport = bootstrap();
        let Some(Reply::Enrollment { possession, .. }) =
            transport.enrollments.get_mut(&KeeperId(3))
        else {
            panic!("missing enrollment");
        };
        possession[0] ^= 1;
        let keepers: Vec<_> = transport.enrollments.keys().copied().collect();
        let error = kernel::init(
            &transport,
            &keepers,
            JournalId(1),
            PARAMS,
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(transport.joins.into_inner().unwrap().is_empty());
    }
}

mod offline_proofs {
    use std::{fs, path::Path, process::Command};

    use journal_history::{
        JournalId, KeeperId, LinkIndex, Lsn, Signer,
        attest::{
            Anchor, Archive, Authority, Certificate, CertifiedCut, CertifiedLink, Committed, Cut,
            JournalProof, Leaf, Link, RosterEntry, RosterRecord, merkle, sign_round,
        },
        kernel::{Link as KernelLink, LinkKind, Member, Params, QUIET_MIN_MS, Tenure},
    };

    fn certificate(statement: Committed, signers: &[(KeeperId, &Signer)]) -> Certificate {
        let shares = signers
            .iter()
            .flat_map(|(keeper, signer)| sign_round(signer, *keeper, &[statement]))
            .collect();
        Certificate { statement, shares }
    }

    fn link_certificate(
        link: Link,
        leaves: &[Leaf],
        outgoing: &[(KeeperId, &Signer)],
    ) -> CertifiedLink {
        let mut link = CertifiedLink {
            link,
            root: merkle::root::<merkle::Sha256Tree>(
                &leaves.iter().map(Leaf::hash).collect::<Vec<_>>(),
            ),
            shares: Vec::new(),
        };
        link.shares = certificate(link.statement().unwrap(), outgoing).shares;
        link
    }

    fn verify(verb: &str, anchor: &Path, proof: &Path) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_logkeeper"))
            .args(["journal", "kernel", verb, "--anchor"])
            .arg(anchor)
            .arg("--proof")
            .arg(proof)
            .output()
            .unwrap()
    }

    #[test]
    fn old_cut_and_archive_verify_after_rotation_retirement_and_end() {
        let signers: Vec<_> = (1..=7).map(|id| Signer::from_seed(&[id; 32])).collect();
        let member = |id: u128, signer: usize| Member {
            keeper: KeeperId(id),
            key: signers[signer].public_key(),
        };
        let entry = |id, signer, zone: &str| RosterEntry {
            member: member(id, signer),
            zone: zone.to_string(),
            attestation: None,
        };
        let initial = [(1, "a"), (2, "a"), (3, "b"), (4, "b"), (5, "c")]
            .into_iter()
            .map(|(id, zone)| entry(id, id as usize - 1, zone))
            .collect();
        let params = Params {
            n: 5,
            quiet_ms: QUIET_MIN_MS,
            quota_bytes: 4096,
            max_record_bytes: 1024,
            max_batch_bytes: 2048,
        };
        let anchor = Anchor::new(JournalId(1), params, initial).unwrap();
        let stream = anchor.stream();
        let outgoing = [
            (KeeperId(1), &signers[0]),
            (KeeperId(2), &signers[1]),
            (KeeperId(3), &signers[2]),
        ];
        let incoming = [
            (KeeperId(6), &signers[6]),
            (KeeperId(2), &signers[1]),
            (KeeperId(3), &signers[2]),
        ];
        let records = vec![
            RosterRecord::Enroll(entry(6, 5, "a")),
            RosterRecord::Rotate(entry(6, 6, "a")),
            RosterRecord::Retire(KeeperId(1)),
        ];
        let leaves: Vec<_> = records
            .iter()
            .map(|record| Leaf::new(&record.bytes().unwrap()))
            .collect();
        let seal = link_certificate(
            Link {
                stream,
                index: LinkIndex(1),
                previous: anchor.genesis().digest().unwrap(),
                entry: KernelLink {
                    epoch: 1,
                    at: Lsn(0),
                    kind: LinkKind::Seal {
                        proposal: 1,
                        tenure: Tenure::Writer,
                    },
                },
            },
            &[],
            &outgoing,
        );
        let moved = link_certificate(
            Link {
                stream,
                index: LinkIndex(2),
                previous: seal.link.digest().unwrap(),
                entry: KernelLink {
                    epoch: 1,
                    at: Lsn(2),
                    kind: LinkKind::Reconfigure {
                        slot: 0,
                        member: member(6, 6),
                        zone: "a".into(),
                        roster_at: Lsn(2),
                    },
                },
            },
            &leaves[..2],
            &outgoing,
        );
        let end = link_certificate(
            Link {
                stream,
                index: LinkIndex(3),
                previous: moved.link.digest().unwrap(),
                entry: KernelLink {
                    epoch: 1,
                    at: Lsn(3),
                    kind: LinkKind::End,
                },
            },
            &leaves,
            &incoming,
        );
        let journal_cut = CertifiedCut {
            head: certificate(end.statement().unwrap(), &incoming),
            end: Lsn(3),
            root: end.root,
            path: Vec::new(),
        };
        let old_root = leaves[0].hash();
        let old_head = certificate(
            Committed {
                stream,
                size: 1,
                root: old_root,
                link: LinkIndex(1),
                digest: seal.link.digest().unwrap(),
            },
            &outgoing,
        );
        let links = vec![seal, moved, end];
        let authority = Authority {
            journal: JournalProof {
                links: links.clone(),
                cut: Some(journal_cut),
                roster_records: records,
            },
            genesis: anchor.genesis().clone(),
            links,
        };
        let cut = Cut {
            authority,
            proof: CertifiedCut {
                head: old_head,
                end: Lsn(1),
                root: old_root,
                path: Vec::new(),
            },
        };
        let mut archive = Archive {
            cut: cut.clone(),
            leaves: leaves[..1].to_vec(),
        };
        let directory = tempfile::tempdir().unwrap();
        let anchor_path = directory.path().join("anchor");
        let cut_path = directory.path().join("cut");
        let archive_path = directory.path().join("archive");
        let anchor_bytes = anchor.bytes();
        let cut_bytes = cut.bytes().unwrap();
        let archive_bytes = archive.bytes().unwrap();
        assert_eq!(
            Anchor::decode(&anchor_bytes).expect("anchor round trip"),
            anchor
        );
        assert_eq!(Cut::decode(&cut_bytes).expect("cut round trip"), cut);
        assert_eq!(
            Archive::decode(&archive_bytes).expect("archive round trip"),
            archive
        );
        fs::write(&anchor_path, anchor_bytes).unwrap();
        fs::write(&cut_path, cut_bytes).unwrap();
        fs::write(&archive_path, archive_bytes).unwrap();
        for (verb, path) in [("verify-cut", &cut_path), ("verify-archive", &archive_path)] {
            let result = verify(verb, &anchor_path, path);
            assert!(
                result.status.success(),
                "{verb} failed with {}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(
                String::from_utf8(result.stdout).unwrap(),
                format!("{:032x} 1\n", stream.0)
            );
        }
        archive.leaves[0].payload_sha256[0] ^= 1;
        fs::write(&archive_path, archive.bytes().unwrap()).unwrap();
        assert!(
            !verify("verify-archive", &anchor_path, &archive_path)
                .status
                .success()
        );
    }
}

mod lifecycle {
    use std::{fs, path::Path, process::Command};

    use journal_history::{
        KeeperId, Lsn,
        attest::{Anchor, Cut, verify_cut},
    };
    use logkeeper::stream::{
        journal::kernel::ClientTransport,
        testing::next::{Cluster, HARNESS_WRITER, Options},
        transport,
    };

    async fn command(verb: &str, flags: &[(&str, &str)]) -> String {
        let mut command = Command::new(env!("CARGO_BIN_EXE_logkeeper"));
        command.arg("journal");
        if verb != "init" {
            command.arg("kernel");
        }
        command.arg(verb);
        for &(flag, value) in flags {
            command.args([flag, value]);
        }
        let output = tokio::task::spawn_blocking(move || command.output())
            .await
            .unwrap()
            .unwrap();
        assert!(
            output.status.success(),
            "{verb}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn text(path: &Path) -> &str {
        path.to_str().unwrap()
    }

    fn uuid(keeper: KeeperId) -> String {
        uuid::Uuid::from_u128(keeper.0).to_string()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn journal_init_enroll_rotate_reconfigure_retire_end_and_verify() {
        let options = Options {
            keepers: 5,
            ..Options::default()
                .spares(1)
                .zones(["a", "a", "b", "b", "c", "a"])
                .uninitialized()
        };
        let mut cluster = Cluster::start(options).await.unwrap();
        let directory = tempfile::tempdir().unwrap();
        let credentials = cluster.credentials(HARNESS_WRITER).unwrap();
        fs::copy(
            &credentials.certificate,
            directory.path().join("certificate.pem"),
        )
        .unwrap();
        fs::copy(
            &credentials.private_key,
            directory.path().join("private-key.pem"),
        )
        .unwrap();
        fs::copy(&credentials.ca, directory.path().join("ca.pem")).unwrap();

        let url = cluster.url();
        let keepers = cluster.keepers();
        let routes = transport::journal_url_entries(&url).unwrap();
        let bootstrap = keepers
            .iter()
            .map(|keeper| routes.iter().find(|(id, _)| id == keeper).unwrap().clone())
            .collect::<Vec<_>>();
        let bootstrap_url = transport::named_url(&bootstrap);
        let mut wrong_routes = bootstrap.clone();
        wrong_routes[0].0 = cluster.spares()[0];
        assert!(
            ClientTransport::discover(
                &credentials,
                &transport::named_url(&wrong_routes),
                std::time::Duration::from_secs(5),
            )
            .await
            .is_err(),
            "a named route must match the keeper's TLS identity"
        );
        let unnamed_url = format!(
            "logkeeper+tls://{}",
            bootstrap
                .iter()
                .map(|(_, address)| address.as_str())
                .collect::<Vec<_>>()
                .join(",")
        );
        let file = directory.path().join("journal.anchor");
        let tls = text(directory.path());
        let anchor_path = text(&file);
        assert_eq!(
            command(
                "init",
                &[
                    ("--url", &unnamed_url),
                    ("--tls", tls),
                    ("--out", anchor_path)
                ]
            )
            .await,
            bootstrap_url
        );
        let anchor = Anchor::decode(&fs::read(&file).unwrap()).unwrap();
        let outgoing = uuid(anchor.initial()[0].member.keeper);
        let spare = cluster.spares()[0];
        let incoming = uuid(spare);
        let flags = [
            ("--url", url.as_str()),
            ("--tls", tls),
            ("--anchor", anchor_path),
        ];

        assert_eq!(
            command("enroll", &[&flags[..], &[("--keeper", &incoming)]].concat()).await,
            "1"
        );
        let old_cut = directory.path().join("old.cut");
        let old_archive = directory.path().join("old.archive");
        command("cut", &[&flags[..], &[("--out", text(&old_cut))]].concat()).await;
        command(
            "archive",
            &[&flags[..], &[("--out", text(&old_archive))]].concat(),
        )
        .await;

        cluster.rotate_history_key(spare).await.unwrap();
        let rotated_url = cluster.url();
        let rotated = [
            ("--url", rotated_url.as_str()),
            ("--tls", tls),
            ("--anchor", anchor_path),
        ];
        assert_eq!(
            command(
                "rotate",
                &[&rotated[..], &[("--keeper", &incoming)]].concat()
            )
            .await,
            "2"
        );
        command(
            "reconfigure",
            &[&rotated[..], &[("--slot", "0"), ("--keeper", &incoming)]].concat(),
        )
        .await;
        assert_eq!(
            command(
                "retire",
                &[&rotated[..], &[("--keeper", &outgoing)]].concat()
            )
            .await,
            "3"
        );
        command("end", &[&rotated[..], &[("--size", "3")]].concat()).await;

        for (verb, proof) in [("verify-cut", &old_cut), ("verify-archive", &old_archive)] {
            assert_eq!(
                command(verb, &[("--anchor", anchor_path), ("--proof", text(proof))]).await,
                format!("{:032x} 1", anchor.stream().0)
            );
        }
        let terminal = directory.path().join("end.cut");
        command(
            "cut",
            &[&rotated[..], &[("--out", text(&terminal))]].concat(),
        )
        .await;
        let cut = Cut::decode(&fs::read(terminal).unwrap()).unwrap();
        assert_eq!(
            verify_cut(&anchor, &cut).unwrap().chain().end(),
            Some(Lsn(3))
        );
        cluster.shutdown().await.unwrap();
    }
}
