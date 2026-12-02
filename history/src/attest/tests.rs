use std::collections::BTreeMap;

use crate::kernel::{Genesis, Link as EntryLink, LinkKind, Member, Params, QUIET_MIN_MS, Tenure};
use crate::{Epoch, JournalId, KeeperId, LinkIndex, Lsn, Page, ProofError, Signer};

use super::merkle::{self, Sha256Tree};
use super::stamp::{Stamp, verify_stamps};
use super::*;

struct Fixture {
    anchor: Anchor,
    genesis: Genesis,
    keys: Vec<Signer>,
    initial: Vec<RosterEntry>,
}

impl Fixture {
    fn new(n: u8) -> Self {
        let keys: Vec<_> = (1..=12).map(|i| Signer::from_seed(&[i; 32])).collect();
        let initial: Vec<_> = keys[..usize::from(n)]
            .iter()
            .enumerate()
            .map(|(i, key)| RosterEntry {
                member: Member {
                    keeper: KeeperId(i as u128 + 1),
                    key: key.public_key(),
                },
                zone: format!("zone-{}", i / usize::from(n / 2)),
                attestation: Some(keys[i + 6].public_key()),
            })
            .collect();
        let params = Params {
            n,
            quiet_ms: QUIET_MIN_MS,
            quota_bytes: 4096,
            max_record_bytes: 512,
            max_batch_bytes: 2048,
        };
        let anchor = Anchor::new(JournalId(1), params, initial.clone()).unwrap();
        let genesis = Genesis {
            nonce: 1,
            creator: [21; 32],
            ..anchor.genesis().clone()
        };
        Self {
            anchor,
            genesis,
            keys,
            initial,
        }
    }

    fn cert(&self, statement: Committed, signers: &[usize]) -> Certificate {
        Certificate {
            statement,
            shares: signers
                .iter()
                .map(|&i| {
                    sign_round(&self.keys[i], KeeperId(i as u128 + 1), &[statement]).remove(0)
                })
                .collect(),
        }
    }

    fn authority(&self) -> Authority {
        Authority {
            journal: JournalProof::default(),
            genesis: self.genesis.clone(),
            links: vec![],
        }
    }

    fn link(
        &self,
        authority: &Authority,
        epoch: u64,
        size: u64,
        kind: LinkKind,
        leaves: &[Leaf],
        signers: &[usize],
    ) -> CertifiedLink {
        let link = Link {
            stream: authority.genesis.stream_id().unwrap(),
            index: LinkIndex(authority.links.len() as u64 + 1),
            previous: authority.links.last().map_or_else(
                || authority.genesis.digest().unwrap(),
                |certified| certified.link.digest().unwrap(),
            ),
            entry: EntryLink {
                epoch,
                at: Lsn(size),
                kind,
            },
        };
        let mut certified = CertifiedLink {
            link,
            root: root(leaves),
            shares: vec![],
        };
        certified.shares = self.cert(certified.statement().unwrap(), signers).shares;
        certified
    }

    fn journal(&self, records: Vec<RosterRecord>) -> JournalProof {
        let leaves: Vec<_> = records
            .iter()
            .map(|record| Leaf::new(&record.bytes().unwrap()))
            .collect();
        let mut authority = Authority {
            journal: JournalProof::default(),
            genesis: self.anchor.genesis().clone(),
            links: vec![],
        };
        let signers: Vec<_> = (0..usize::from(self.genesis.params.n / 2 + 1)).collect();
        let seal = self.link(&authority, 1, 0, seal(), &[], &signers);
        let mut statement = seal.statement().unwrap();
        authority.links.push(seal);
        statement.size = leaves.len() as u64;
        statement.root = root(&leaves);
        JournalProof {
            links: authority.links,
            cut: Some(CertifiedCut {
                head: self.cert(statement, &signers),
                end: Lsn(statement.size),
                root: statement.root,
                path: vec![],
            }),
            roster_records: records,
        }
    }

    fn archived(&self) -> Archive {
        let leaves = [
            Leaf::new(b"first"),
            Leaf::new(b"second"),
            Leaf::new(b"third"),
        ];
        let mut authority = self.authority();
        let first = self.link(&authority, 1, 0, seal(), &[], &[0, 1]);
        authority.links.push(first);
        let second = self.link(&authority, 2, 1, seal(), &leaves[..1], &[0, 1]);
        authority.links.push(second);
        let end = self.link(&authority, 2, 3, LinkKind::End, &leaves, &[0, 1]);
        let stmt = end.statement().unwrap();
        let head = Certificate {
            statement: stmt,
            shares: end.shares.clone(),
        };
        authority.links.push(end);
        let proof = CertifiedCut {
            head,
            end: Lsn(3),
            root: stmt.root,
            path: vec![],
        };
        Archive {
            cut: Cut { authority, proof },
            leaves: leaves.to_vec(),
        }
    }
}

fn root(leaves: &[Leaf]) -> crate::Digest {
    merkle::root::<Sha256Tree>(&leaves.iter().map(Leaf::hash).collect::<Vec<_>>())
}

fn seal() -> LinkKind {
    LinkKind::Seal {
        proposal: 7,
        tenure: Tenure::Writer,
    }
}

#[test]
fn verify_authority_returns_zones() {
    let fixture = Fixture::new(5);
    let mut authority = fixture.authority();
    let new = RosterEntry {
        member: Member {
            keeper: KeeperId(6),
            key: fixture.keys[5].public_key(),
        },
        zone: "zone-3".into(),
        attestation: None,
    };
    authority.journal = fixture.journal(vec![RosterRecord::Enroll(new.clone())]);
    authority
        .links
        .push(fixture.link(&authority, 1, 0, seal(), &[], &[0, 1, 2]));
    let reconfigure = fixture.link(
        &authority,
        1,
        0,
        LinkKind::Reconfigure {
            slot: 0,
            member: new.member,
            zone: new.zone,
            roster_at: Lsn(1),
        },
        &[],
        &[0, 1, 2],
    );
    authority.links.push(reconfigure);
    let stream = authority.genesis.stream_id().unwrap();
    let chain = crate::verify_authority(&fixture.anchor, stream, &authority).unwrap();
    assert_eq!(
        chain.zones().map(String::as_str).collect::<Vec<_>>(),
        ["zone-3", "zone-0", "zone-1", "zone-1", "zone-2"]
    );
    assert_eq!(chain.ensemble()[0].0, new.member);
    assert_eq!(chain.params(), fixture.genesis.params);
    assert_eq!(chain.end(), None);
    assert_eq!(chain.epoch_lower_bound(), Epoch(1));
    assert_eq!(chain.trust_base().len(), 6);
    assert!(chain.trust_base().contains(&fixture.keys[4].public_key()));
    assert_eq!(
        authority,
        Authority::decode(&authority.bytes().unwrap()).unwrap()
    );
}

#[test]
fn inclusion_derives_epoch_and_salvage_checks_payloads() {
    let fixture = Fixture::new(3);
    let archive = fixture.archived();
    let verified = verify_archive(&fixture.anchor, &archive).unwrap();
    let hashes: Vec<_> = archive.leaves.iter().map(Leaf::hash).collect();
    for (i, writer_epoch) in [Epoch(1), Epoch(2), Epoch(2)].into_iter().enumerate() {
        let inclusion = Inclusion {
            cut: archive.cut.clone(),
            at: Lsn(i as u64 + 1),
            leaf: archive.leaves[i],
            path: merkle::path::<Sha256Tree>(&hashes, i).unwrap(),
        };
        let portable = Inclusion::decode(&inclusion.bytes().unwrap()).unwrap();
        assert_eq!(
            verify_inclusion(&fixture.anchor, &portable)
                .unwrap()
                .writer_epoch(),
            writer_epoch
        );
    }
    let page = Page {
        floor: Lsn(2),
        head: Lsn(3),
        records: vec![(Lsn(2), "second".into()), (Lsn(3), "third".into())],
    };
    let checked = page_matches(&verified, &page).unwrap();
    assert_eq!(checked.page().records, page.records);
    assert_eq!(checked.end(), Lsn(3));
    let mut bad = page;
    bad.records[1].1 = "forged".into();
    assert!(matches!(
        page_matches(&verified, &bad),
        Err(ProofError::Leaf)
    ));
    bad.records[1].0 = Lsn(2);
    assert!(matches!(
        page_matches(&verified, &bad),
        Err(ProofError::Position)
    ));

    let mut earlier = archive.cut.clone();
    earlier.proof.end = Lsn(1);
    earlier.proof.root = hashes[0];
    earlier.proof.path = vec![hashes[1], hashes[2]];
    let old = verify_cut(&fixture.anchor, &earlier).unwrap();
    assert_eq!(
        pick_survivor(&[old, verified.cut().clone()]).unwrap().end(),
        Lsn(3)
    );
}

const SALVAGE_KEEPERS: usize = 5;

struct SalvageReplica {
    records: Vec<(Lsn, Vec<u8>)>,
    leaves: Vec<Leaf>,
    stored_cut: Cut,
}

impl SalvageReplica {
    fn replicate(&mut self, committed: &[(Lsn, Vec<u8>)]) {
        for (at, bytes) in &committed[self.records.len()..] {
            self.records.push((*at, bytes.clone()));
            self.leaves.push(Leaf::new(bytes));
        }
    }
}

fn check_majority_loss(
    anchor: &Anchor,
    replicas: &[SalvageReplica; SALVAGE_KEEPERS],
    oracle: &[(Lsn, Vec<u8>)],
    coverage: &mut BTreeMap<u64, usize>,
) {
    // Enumerate every loss of three keepers. Salvage can access only the two
    // survivors' stored proofs and local data.
    for (first, replica) in replicas.iter().enumerate() {
        for other in &replicas[first + 1..] {
            let survivors = [replica, other];
            let verified = survivors.map(|survivor| {
                let cut = Cut::decode(&survivor.stored_cut.bytes().unwrap()).unwrap();
                let checked_cut = verify_cut(anchor, &cut).unwrap();
                let end = checked_cut.end();
                let size = end.0 as usize;
                let archive = verify_archive(
                    anchor,
                    &Archive {
                        cut,
                        leaves: survivor.leaves[..size].to_vec(),
                    },
                )
                .unwrap();
                assert_eq!(archive.cut(), &checked_cut);
                assert!(size <= oracle.len());

                let mut recovered = Vec::new();
                for records in survivor.records[..size].chunks(2) {
                    let mut page = Page {
                        floor: Lsn(1),
                        head: end,
                        records: records
                            .iter()
                            .map(|(at, bytes)| (*at, bytes.clone().into()))
                            .collect(),
                    };
                    let checked_page = page_matches(&archive, &page).unwrap();
                    assert_eq!(checked_page.end(), end);
                    recovered.extend(
                        checked_page
                            .page()
                            .records
                            .iter()
                            .map(|(at, bytes)| (*at, bytes.to_vec())),
                    );

                    page.records[0].1 = "damaged record".into();
                    assert!(matches!(
                        page_matches(&archive, &page),
                        Err(ProofError::Leaf)
                    ));
                }
                assert_eq!(recovered, oracle[..size]);

                if let Some((at, bytes)) = survivor.records.get(size) {
                    let past_cut = Page {
                        floor: Lsn(1),
                        head: end,
                        records: vec![(*at, bytes.clone().into())],
                    };
                    assert!(matches!(
                        page_matches(&archive, &past_cut),
                        Err(ProofError::Position)
                    ));
                }
                checked_cut
            });
            let best = pick_survivor(&verified).unwrap().end();
            assert_eq!(
                best,
                survivors
                    .map(|replica| replica.stored_cut.proof.end)
                    .into_iter()
                    .max()
                    .unwrap()
            );
            assert!(best.0 <= oracle.len() as u64);
            *coverage.entry(oracle.len() as u64 - best.0).or_default() += 1;
        }
    }
}

#[test]
fn majority_loss_salvage_verifies_survivor_cuts_and_pages() {
    let fixture = Fixture::new(SALVAGE_KEEPERS as u8);
    let mut authority = fixture.authority();
    let seal = fixture.link(&authority, 1, 0, seal(), &[], &[0, 1, 2]);
    let statement = seal.statement().unwrap();
    authority.links.push(seal);
    let initial_proof = CertifiedCut {
        head: fixture.cert(statement, &[0, 1, 2]),
        end: Lsn(0),
        root: statement.root,
        path: vec![],
    };
    let mut replicas = std::array::from_fn(|_| SalvageReplica {
        records: vec![],
        leaves: vec![],
        stored_cut: Cut {
            authority: authority.clone(),
            proof: initial_proof.clone(),
        },
    });
    let mut oracle = Vec::new();
    let mut coverage = BTreeMap::new();

    for round in 0..SALVAGE_KEEPERS {
        let at = Lsn(round as u64 + 1);
        let signers = [0, 1, 2].map(|offset| (round + offset) % SALVAGE_KEEPERS);
        oracle.push((at, format!("committed record {}", at.0).into_bytes()));
        for signer in signers {
            replicas[signer].replicate(&oracle);
        }
        let root = root(&replicas[signers[0]].leaves);
        let proof = CertifiedCut {
            head: fixture.cert(
                Committed {
                    size: at.0,
                    root,
                    ..statement
                },
                &signers,
            ),
            end: at,
            root,
            path: vec![],
        };

        // A quorum has committed, but nobody has stored the assembled cut yet.
        check_majority_loss(&fixture.anchor, &replicas, &oracle, &mut coverage);
        for recipient in [round, (round + 3) % SALVAGE_KEEPERS] {
            replicas[recipient].replicate(&oracle);
            replicas[recipient].stored_cut.proof = proof.clone();
            check_majority_loss(&fixture.anchor, &replicas, &oracle, &mut coverage);
        }
    }
    assert!(coverage.contains_key(&0));
    assert!(coverage.keys().any(|&uncovered| uncovered > 0));
    println!(
        "majority-loss salvage coverage (records beyond best verified cut → loss schedules): {coverage:?}"
    );
}

#[test]
fn stamp_returns_verified_members_and_extrema() {
    let fixture = Fixture::new(3);
    let auth = fixture.authority();
    let chain =
        verify_authority(&fixture.anchor, auth.genesis.stream_id().unwrap(), &auth).unwrap();
    let challenge = [42; 32];
    let stamps = [
        Stamp::sign(&fixture.keys[7], challenge, KeeperId(2), 14, 17),
        Stamp::sign(&fixture.keys[6], challenge, KeeperId(1), 9, 15),
    ];
    let verified = verify_stamps(&chain, &challenge, &stamps).unwrap();
    assert_eq!(verified.bound(), (9, 17));
    assert_eq!(
        verified
            .members()
            .iter()
            .map(|member| member.keeper)
            .collect::<Vec<_>>(),
        [KeeperId(2), KeeperId(1)]
    );
    assert_eq!(Stamp::decode(&stamps[0].bytes()), Ok(stamps[0]));
    assert!(verify_stamps(&chain, &challenge, &stamps[..1]).is_err());
    assert!(verify_stamps(&chain, &challenge, &[stamps[0]; 2]).is_err());
    assert!(verify_stamps(&chain, &[0; 32], &stamps).is_err());
    let mut forged = stamps;
    forged[1].upper_micros += 1;
    assert!(verify_stamps(&chain, &challenge, &forged).is_err());
    forged[1] = Stamp::sign(&fixture.keys[6], challenge, KeeperId(1), 20, 10);
    assert!(verify_stamps(&chain, &challenge, &forged).is_err());
}

#[test]
fn control_nv1_nv2_nv3_quorum() {
    let fixture = Fixture::new(3);
    let cut = fixture.archived().cut;
    let valid = &cut.proof.head;
    for signers in [&[0][..], &[0, 0], &[0, 3]] {
        let mut changed = cut.clone();
        changed.proof.head = fixture.cert(valid.statement, signers);
        assert!(verify_cut(&fixture.anchor, &changed).is_err());
    }
    let mut changed = cut.clone();
    changed.proof.head = fixture.cert(valid.statement, &[1, 2]);
    assert!(verify_cut(&fixture.anchor, &changed).is_ok());
}

#[test]
fn control_nv4_nv5_nv6_nv10_chain() {
    let fixture = Fixture::new(3);
    let archive = fixture.archived();
    let original = &archive.cut.authority;
    let verify = |auth: &Authority| {
        verify_authority(&fixture.anchor, fixture.genesis.stream_id().unwrap(), auth)
    };
    let mut prefix = original.clone();
    prefix.links.truncate(1);
    let mut bad = fixture.link(&prefix, 2, 1, seal(), &archive.leaves[..1], &[0, 1]);
    bad.link.previous[0] ^= 1;
    bad.shares = fixture.cert(bad.statement().unwrap(), &[0, 1]).shares;
    let mut changed = prefix.clone();
    changed.links.push(bad);
    assert!(verify(&changed).is_err());

    let equal_epoch = fixture.link(&prefix, 1, 1, seal(), &archive.leaves[..1], &[0, 1]);
    prefix.links.push(equal_epoch);
    assert!(verify(&prefix).is_err());
    for (size, kind, epoch) in [(3, LinkKind::End, 2), (4, seal(), 3)] {
        let mut changed = original.clone();
        let next = fixture.link(&changed, epoch, size, kind, &archive.leaves, &[0, 1]);
        changed.links.push(next);
        assert!(verify(&changed).is_err());
    }

    let mut cut = archive.cut.clone();
    let earlier_link = original.links[0].statement().unwrap();
    cut.proof.head = fixture.cert(
        Committed {
            size: 3,
            root: cut.proof.root,
            ..earlier_link
        },
        &[0, 1],
    );
    assert!(verify_cut(&fixture.anchor, &cut).is_err());
}

#[test]
fn control_nv7_nv8_nv9_roster_binding() {
    let fixture = Fixture::new(3);
    let mut auth = fixture.authority();
    auth.links
        .push(fixture.link(&auth, 1, 0, seal(), &[], &[0, 1]));
    let mut incoming = RosterEntry {
        member: Member {
            keeper: KeeperId(4),
            key: fixture.keys[3].public_key(),
        },
        zone: "new-zone".into(),
        attestation: None,
    };
    let enrollment = RosterRecord::Enroll(incoming.clone());
    auth.journal = fixture.journal(vec![
        enrollment.clone(),
        RosterRecord::Retire(incoming.member.keeper),
    ]);
    let stream = fixture.genesis.stream_id().unwrap();
    for (slot, epoch, at) in [(3, 1, 1), (0, 2, 1), (0, 1, 2)] {
        let mut changed = auth.clone();
        changed.links.push(fixture.link(
            &auth,
            epoch,
            0,
            LinkKind::Reconfigure {
                slot,
                member: incoming.member,
                zone: incoming.zone.clone(),
                roster_at: Lsn(at),
            },
            &[],
            &[0, 1],
        ));
        assert!(verify_authority(&fixture.anchor, stream, &changed).is_err());
    }
    let moved = fixture.link(
        &auth,
        1,
        0,
        LinkKind::Reconfigure {
            slot: 0,
            member: incoming.member,
            zone: incoming.zone.clone(),
            roster_at: Lsn(1),
        },
        &[],
        &[0, 1],
    );
    let mut changed = auth.clone();
    changed.links.push(moved);
    assert_eq!(
        verify_authority(&fixture.anchor, stream, &changed)
            .unwrap()
            .ensemble()[0]
            .0,
        incoming.member
    );
    changed.journal.roster_records[0] = RosterRecord::Enroll(RosterEntry {
        zone: "forged".into(),
        ..incoming.clone()
    });
    assert!(verify_authority(&fixture.anchor, stream, &changed).is_err());

    incoming.zone = fixture.initial[1].zone.clone();
    auth.journal = fixture.journal(vec![RosterRecord::Enroll(incoming.clone())]);
    auth.links.push(fixture.link(
        &auth,
        1,
        0,
        LinkKind::Reconfigure {
            slot: 0,
            member: incoming.member,
            zone: incoming.zone,
            roster_at: Lsn(1),
        },
        &[],
        &[0, 1],
    ));
    assert!(verify_authority(&fixture.anchor, stream, &auth).is_err());
}

#[test]
fn enrollment_is_permanent_and_rotation_preserves_history() {
    let fixture = Fixture::new(3);
    let old = fixture.initial[0].clone();
    let mut new = old.clone();
    new.member.key = fixture.keys[3].public_key();
    let history = vec![
        RosterRecord::Rotate(new.clone()),
        RosterRecord::Retire(old.member.keeper),
    ];
    let mut auth = fixture.authority();
    let stream = auth.genesis.stream_id().unwrap();
    auth.journal = fixture.journal(history.clone());
    let chain = verify_authority(&fixture.anchor, stream, &auth).unwrap();
    assert!(chain.roster_at(Lsn(0)).unwrap().any(|entry| *entry == old));
    assert!(chain.roster_at(Lsn(1)).unwrap().any(|entry| *entry == new));
    assert!(
        chain
            .roster_at(Lsn(2))
            .unwrap()
            .all(|entry| entry.member.keeper != old.member.keeper)
    );
    let mut reuse = history;
    reuse.push(RosterRecord::Enroll(new));
    auth.journal = fixture.journal(reuse);
    assert!(verify_authority(&fixture.anchor, stream, &auth).is_err());
}

#[test]
fn control_nv11_nv14_nv17_nv18_encodings_and_path() {
    let fixture = Fixture::new(3);
    let archive = fixture.archived();
    let mut bytes = archive.bytes().unwrap();
    assert_eq!(Archive::decode(&bytes), Ok(archive.clone()));
    bytes.push(0);
    assert_eq!(Archive::decode(&bytes), Err(ProofError::Encoding));

    let mut statement = archive.cut.proof.head.statement.bytes();
    statement.push(0);
    assert_eq!(Committed::decode(&statement), Err(ProofError::Encoding));

    let mut cut = archive.cut.clone();
    cut.proof.path.push([0; 32]);
    assert!(verify_cut(&fixture.anchor, &cut).is_err());

    let stream = fixture.anchor.stream();
    assert_eq!(
        verify_authority(&fixture.anchor, stream, &archive.cut.authority),
        Err(ProofError::Genesis)
    );
}

#[test]
fn produced_merkle_paths_verify_for_every_small_tree_shape() {
    use super::merkle::Hasher;

    let hashes: Vec<_> = (0..21u8).map(|i| Sha256Tree::leaf(&[i])).collect();
    for size in 1..=hashes.len() {
        let hashes = &hashes[..size];
        let last = merkle::root::<Sha256Tree>(hashes);
        assert_eq!(last, crate::merkle::root(hashes));
        for index in 0..size {
            let path = merkle::path::<Sha256Tree>(hashes, index).unwrap();
            assert_eq!(path, crate::merkle::path(hashes, index));
            assert_eq!(
                merkle::root_from_path::<Sha256Tree>(
                    index as u64 + 1,
                    hashes[index],
                    size as u64,
                    &path
                ),
                Ok(last),
            );
            let mut trailing = path;
            trailing.push([0; 32]);
            assert!(
                merkle::root_from_path::<Sha256Tree>(
                    index as u64 + 1,
                    hashes[index],
                    size as u64,
                    &trailing
                )
                .is_err()
            );
        }
        for earlier in 0..=size {
            let first = merkle::root::<Sha256Tree>(&hashes[..earlier]);
            let path: Vec<_> = crate::merkle::consistency_ranges(earlier as u64, size as u64)
                .unwrap()
                .into_iter()
                .map(|range| {
                    merkle::root::<Sha256Tree>(&hashes[range.start as usize..range.end as usize])
                })
                .collect();
            assert_eq!(
                merkle::verify_consistency::<Sha256Tree>(
                    earlier as u64,
                    size as u64,
                    first,
                    last,
                    &path
                ),
                Ok(())
            );
        }
    }
}

#[test]
fn control_nv16_domains_are_prefix_free() {
    use super::framing::*;

    let domains = [
        COMMITTED,
        LEAF,
        LINK,
        GENESIS,
        ANCHOR,
        ROUND,
        ROSTER,
        CERTIFICATE,
        CERTIFIED_LINK,
        AUTHORITY,
        CUT,
        INCLUSION,
        ARCHIVE,
        STAMP,
    ];
    for (i, domain) in domains.iter().enumerate() {
        assert!(domain.starts_with(b"logkeeper/"));
        assert!(domain.ends_with(b"\0"));
        for other in &domains[i + 1..] {
            assert!(!domain.starts_with(other) && !other.starts_with(domain));
        }
    }
}

#[test]
fn standalone_certificates_round_trip_and_reject_misframing() {
    let archive = Fixture::new(3).archived();
    let certificate = archive.cut.proof.head;
    let certified_link = archive.cut.authority.links.last().unwrap();
    let mut certificate_bytes = certificate.bytes().unwrap();
    let mut link_bytes = certified_link.bytes().unwrap();

    assert_eq!(Certificate::decode(&certificate_bytes), Ok(certificate));
    assert_eq!(&CertifiedLink::decode(&link_bytes).unwrap(), certified_link);
    assert_eq!(Certificate::decode(&link_bytes), Err(ProofError::Encoding));
    assert_eq!(
        CertifiedLink::decode(&certificate_bytes),
        Err(ProofError::Encoding)
    );

    certificate_bytes.push(0);
    link_bytes.push(0);
    assert_eq!(
        Certificate::decode(&certificate_bytes),
        Err(ProofError::Encoding)
    );
    assert_eq!(
        CertifiedLink::decode(&link_bytes),
        Err(ProofError::Encoding)
    );
}

#[test]
fn retired_key_theft_witness_respects_the_quorum_assumption() {
    let fixture = Fixture::new(3);
    let mut authority = fixture.authority();
    let spare = RosterEntry {
        member: Member {
            keeper: KeeperId(4),
            key: fixture.keys[3].public_key(),
        },
        zone: "spare".into(),
        attestation: None,
    };
    authority.journal = fixture.journal(vec![RosterRecord::Enroll(spare.clone())]);
    let seal = fixture.link(&authority, 1, 0, seal(), &[], &[0, 1]);
    let first = seal.statement().unwrap();
    authority.links.push(seal);
    let moved = fixture.link(
        &authority,
        1,
        1,
        LinkKind::Reconfigure {
            slot: 0,
            member: spare.member,
            zone: spare.zone,
            roster_at: Lsn(1),
        },
        &[Leaf::new(b"genuine")],
        &[0, 1],
    );

    // Claim a new root under the retired ensemble beyond the move's size.
    let forged = Committed {
        size: 3,
        root: root(&[Leaf::new(b"forged")]),
        ..first
    };
    let mut cut = Cut {
        authority,
        proof: CertifiedCut {
            head: fixture.cert(forged, &[0]),
            end: Lsn(forged.size),
            root: forged.root,
            path: vec![],
        },
    };
    assert!(verify_cut(&fixture.anchor, &cut).is_err());
    cut.proof.head = fixture.cert(forged, &[0, 1]);
    assert!(verify_cut(&fixture.anchor, &cut).is_ok());

    // A longer authority can additionally apply its next-link bound.
    cut.authority.links.push(moved);
    assert!(verify_cut(&fixture.anchor, &cut).is_err());
}

#[test]
fn certificate_collection_filters_before_deduplicating() {
    let fixture = Fixture::new(3);
    let archive = fixture.archived();
    let certificate = archive.cut.proof.head;
    let mut malformed = certificate.shares[0].clone();
    malformed.signature[0] ^= 1;
    let candidates = [
        malformed,
        certificate.shares[0].clone(),
        certificate.shares[1].clone(),
    ];
    assert_eq!(
        collect_certificate(certificate.statement, &fixture.genesis.members, candidates),
        Some(certificate.clone()),
    );
    assert_eq!(
        verify_certificate(
            &fixture.genesis.members,
            &certificate.statement,
            &certificate.shares
        ),
        Ok(()),
    );
    let mut repeated_key = fixture.genesis.members.clone();
    repeated_key[1].0.key = repeated_key[0].0.key;
    assert!(
        verify_certificate(&repeated_key, &certificate.statement, &certificate.shares).is_err()
    );
}

#[test]
fn inclusion_before_any_seal_fails_closed() {
    let fixture = Fixture::new(3);
    let leaf = Leaf::new(b"forged");
    let statement = Committed {
        stream: fixture.genesis.stream_id().unwrap(),
        size: 1,
        root: leaf.hash(),
        link: LinkIndex(0),
        digest: fixture.genesis.digest().unwrap(),
    };
    let inclusion = Inclusion {
        cut: Cut {
            authority: fixture.authority(),
            proof: CertifiedCut {
                head: fixture.cert(statement, &[0, 1]),
                end: Lsn(1),
                root: statement.root,
                path: vec![],
            },
        },
        at: Lsn(1),
        leaf,
        path: vec![],
    };
    assert!(matches!(
        verify_inclusion(&fixture.anchor, &inclusion),
        Err(ProofError::Leaf)
    ));
}

#[test]
fn attestation_codecs_keep_v1_bytes() {
    use sha2::{Digest as _, Sha256};

    let fixture = Fixture::new(3);
    let mut archive = fixture.archived();
    let enrolled = RosterEntry {
        member: Member {
            keeper: KeeperId(4),
            key: fixture.keys[3].public_key(),
        },
        zone: "zone-é".into(),
        attestation: None,
    };
    let rotated = RosterEntry {
        member: Member {
            key: fixture.keys[4].public_key(),
            ..enrolled.member
        },
        attestation: Some(fixture.keys[5].public_key()),
        ..enrolled.clone()
    };
    let authority = &mut archive.cut.authority;
    authority.journal = fixture.journal(vec![
        RosterRecord::Enroll(enrolled.clone()),
        RosterRecord::Rotate(rotated),
        RosterRecord::Retire(enrolled.member.keeper),
    ]);
    let reconfigure = fixture.link(
        authority,
        2,
        3,
        LinkKind::Reconfigure {
            slot: 1,
            member: enrolled.member,
            zone: enrolled.zone,
            roster_at: Lsn(1),
        },
        &archive.leaves,
        &[0, 1],
    );
    authority.links.push(reconfigure);
    let inclusion = Inclusion {
        cut: archive.cut.clone(),
        at: Lsn(2),
        leaf: archive.leaves[1],
        path: vec![[23; 32]],
    };

    let archive_bytes = archive.bytes().unwrap();
    let inclusion_bytes = inclusion.bytes().unwrap();
    assert_eq!(Archive::decode(&archive_bytes), Ok(archive));
    assert_eq!(Inclusion::decode(&inclusion_bytes), Ok(inclusion));

    let mut hash = Sha256::new();
    hash.update(fixture.anchor.bytes());
    hash.update(archive_bytes);
    hash.update(inclusion_bytes);
    let actual: [u8; 32] = hash.finalize().into();
    // The pre-refactor v1 codec produced this digest.
    assert_eq!(
        actual,
        [
            139, 62, 67, 0, 233, 231, 65, 180, 194, 166, 255, 207, 254, 80, 45, 196, 210, 155, 156,
            18, 224, 212, 78, 100, 202, 14, 218, 194, 127, 200, 63, 214
        ]
    );
}
