use std::sync::Arc;

use super::*;
use crate::merkle::{PAGE, ReadError, StoredPage, Tree};

/// Keepers with history keys. Keepers 1..=3 form the journal ensemble.
struct Fleet {
    signers: Vec<Signer>,
}

const JOURNAL: JournalId = JournalId(0x10);

impl Fleet {
    fn new(keepers: usize) -> Self {
        Self {
            signers: (0..keepers).map(|_| Signer::generate().0).collect(),
        }
    }

    fn id(&self, index: usize) -> KeeperId {
        KeeperId(index as u128 + 1)
    }

    fn member(&self, index: usize) -> Member {
        Member {
            keeper: self.id(index),
            key: self.signers[index].public_key(),
            attestation: None,
        }
    }

    fn signer(&self, keeper: KeeperId) -> &Signer {
        &self.signers[keeper.0 as usize - 1]
    }

    fn anchor(&self) -> Anchor {
        Anchor::new(
            JOURNAL,
            [0, 1, 2].map(|index| Enrolled {
                member: self.member(index),
                zone: format!("zone-{index}"),
            }),
        )
        .unwrap()
    }

    /// Shares over `statement` from `signers`, each in a round with one other statement.
    fn shares(&self, statement: &Statement, signers: &[KeeperId]) -> Vec<Share> {
        let filler = Statement::Link([signers.len() as u8; 32]);
        signers
            .iter()
            .map(|&keeper| {
                sign_round(
                    self.signer(keeper),
                    keeper,
                    &[filler.clone(), statement.clone()],
                )
                .remove(1)
            })
            .collect()
    }

    fn certify(&self, link: Link, signers: &[KeeperId]) -> CertifiedLink {
        CertifiedLink {
            shares: self.shares(&link.commit(), signers),
            link,
        }
    }

    fn admission(&self, previous: Digest, member: Member, signer: KeeperId) -> Share {
        let statement = Statement::Admission { previous, member };
        sign_round(self.signer(signer), member.keeper, &[statement]).remove(0)
    }
}

fn keepers(ensemble: &Ensemble) -> [KeeperId; 3] {
    ensemble.map(|member| member.keeper)
}

fn writer() -> Identity {
    Identity::from_static("urn:logkeeper:client:writer")
}

fn seal(state: &Checkpoint, epoch: u64, at: u64) -> Link {
    next_link(
        state,
        Epoch(epoch),
        Lsn(at),
        LinkKind::Seal {
            proposal: 7,
            identity: writer(),
        },
    )
}

/// A stream on keepers 1..=3 at the journal genesis.
struct Stream {
    authority: Authority,
    chain: Chain,
}

impl Stream {
    fn new(fleet: &Fleet, anchor: &Anchor) -> Self {
        let ensemble = [0, 1, 2].map(|index| fleet.member(index));
        let genesis = genesis(JOURNAL, &writer(), 42, LinkIndex(0), &ensemble);
        let authority = Authority {
            journal: Vec::new(),
            links: Vec::new(),
            genesis,
        };
        let chain = authority.verify(anchor, authority.stream()).unwrap();
        Self { authority, chain }
    }

    fn id(&self) -> StreamId {
        self.authority.stream()
    }

    fn push(&mut self, link: CertifiedLink) -> std::result::Result<(), ProofError> {
        self.chain.extend(&link)?;
        self.authority.links.push(link);
        Ok(())
    }

    fn tip(&self) -> Checkpoint {
        self.chain.checkpoint()
    }

    fn seal(&mut self, fleet: &Fleet, epoch: u64, at: u64) {
        let tip = self.tip();
        let link = fleet.certify(seal(&tip, epoch, at), &keepers(&tip.ensemble)[..2]);
        self.push(link).unwrap();
    }

    /// Replaces `slot` with `member`, certified by the two other members.
    fn reconfigure(&mut self, fleet: &Fleet, slot: usize, member: Member, at: u64) {
        let tip = self.tip();
        let admission = fleet.admission(tip.digest, member, member.keeper);
        let link = next_link(
            &tip,
            tip.epoch,
            Lsn(at),
            LinkKind::Reconfigure {
                slot: slot as u8,
                member,
                admission,
            },
        );
        let signers: Vec<_> = (0..3)
            .filter(|index| *index != slot)
            .map(|index| tip.ensemble[index].keeper)
            .collect();
        self.push(fleet.certify(link, &signers)).unwrap();
    }

    fn head(
        &self,
        fleet: &Fleet,
        tree: &Tree<Leaf>,
        size: u64,
        link: u64,
        signers: &[KeeperId],
    ) -> Certificate {
        let state = self.chain.at(LinkIndex(link)).unwrap();
        let statement = Statement::Head(TreeHead {
            stream: self.id(),
            size,
            root: tree.root_at(size).unwrap(),
            link: LinkIndex(link),
            digest: state.digest,
        });
        Certificate {
            shares: fleet.shares(&statement, signers),
            statement,
        }
    }

    fn cut(&self, head: Certificate, tree: &Tree<Leaf>, end: u64) -> Cut {
        let size = head.statement.head().unwrap().size;
        Cut {
            head,
            end: Lsn(end),
            root: tree.root_at(end).unwrap(),
            path: if end == size {
                Vec::new()
            } else {
                tree.consistency(end, size).unwrap()
            },
            authority: self.authority.clone(),
        }
    }
}

fn leaf(stream: StreamId, at: u64, epoch: u64) -> Leaf {
    Leaf {
        stream,
        at: Lsn(at),
        writer_epoch: Epoch(epoch),
        payload_sha256: [at as u8; 32],
        timing: None,
    }
}

fn tree(stream: StreamId, epochs: &[u64]) -> Tree<Leaf> {
    let mut tree = Tree::default();
    for (index, epoch) in epochs.iter().enumerate() {
        tree.append(leaf(stream, index as u64 + 1, *epoch)).unwrap();
    }
    tree
}

#[test]
fn opening_receipt_binds_the_exact_namespace_key_and_placement() {
    use sha2::{Digest as _, Sha256};

    let fleet = Fleet::new(3);
    let anchor = fleet.anchor();
    let mut namespace = Stream::new(&fleet, &anchor);
    namespace.seal(&fleet, 1, 0);
    let key = StreamKey::new(JOURNAL.0, namespace.id(), [5; 32]).unwrap();
    let a = genesis(JOURNAL, &writer(), 73, LinkIndex(0), &anchor.ensemble());
    let b = genesis(JOURNAL, &Identity::from_static("urn:logkeeper:writer:peer"), 74, LinkIndex(0), &anchor.ensemble());
    let opening = OpeningClaim::new(key, &a).unwrap();
    let rival = OpeningClaim::new(key, &b).unwrap();
    assert_eq!(opening.key.stream_id(), rival.key.stream_id());
    assert_ne!(opening, rival);
    assert_ne!(a.stream_id(), b.stream_id());
    assert_eq!(OpeningClaim::decode(&opening.bytes()).unwrap(), opening);

    let mut leaf = leaf(namespace.id(), 1, 1);
    leaf.payload_sha256 = Sha256::digest(opening.bytes()).into();
    let mut records = Tree::default();
    records.append(leaf.clone()).unwrap();
    let head = namespace.head(&fleet, &records, 1, 1, &[fleet.id(0), fleet.id(1)]);
    let receipt = Inclusion { leaf, path: Vec::new(), cut: namespace.cut(head, &records, 1) };
    opening.verify(&anchor, &a, &receipt).unwrap();
    assert!(opening.verify(&anchor, &b, &receipt).is_err());
    assert!(rival.verify(&anchor, &b, &receipt).is_err());
    let foreign_key = StreamKey::new(JOURNAL.0, namespace.id(), [6; 32]).unwrap();
    assert_ne!(key.stream_id(), foreign_key.stream_id());
    assert!(OpeningClaim::new(foreign_key, &a).unwrap().verify(&anchor, &a, &receipt).is_err());
    let foreign_namespace = StreamKey::new(JOURNAL.0, StreamId(1), [5; 32]).unwrap();
    assert_ne!(key.stream_id(), foreign_namespace.stream_id());
    assert!(OpeningClaim::new(foreign_namespace, &a).unwrap().verify(&anchor, &a, &receipt).is_err());
}

#[test]
fn opening_range_checks_absence_against_the_frozen_root_after_copy() {
    use sha2::{Digest as _, Sha256};

    let fleet = Fleet::new(3);
    let anchor = fleet.anchor();
    let namespace = namespace_genesis(JOURNAL, &writer(), 50, LinkIndex(0), &anchor.ensemble());
    let placement = genesis(JOURNAL, &writer(), 51, LinkIndex(0), &anchor.ensemble());
    let address = |number| StreamKey::new(JOURNAL.0, namespace.stream_id(), [number; 32]).unwrap();
    let mut records = Vec::new();
    for number in 1..=16 {
        let mut lookup = OpeningLookup::new(address(number), Lsn(records.len() as u64));
        while let Some(at) = lookup.next_position() {
            let bytes: &Vec<u8> = &records[at.0 as usize - 1];
            lookup.read(bytes).unwrap();
        }
        records.push(lookup.insert(placement.clone()).unwrap().bytes());
    }
    let head = Lsn(records.len() as u64);
    let root = Some((head, Sha256::digest(records.last().unwrap()).into()));
    let witness = |key| {
        let mut lookup = OpeningLookup::new(key, head);
        let mut copied = Vec::new();
        while let Some(at) = lookup.next_position() {
            let bytes = records[at.0 as usize - 1].clone();
            lookup.read(&bytes).unwrap();
            copied.push((at, bytes));
        }
        copied
    };
    let [first, second] = OpeningRange::default().children().unwrap();
    for number in 1..=17 {
        let key = address(number);
        assert_ne!(first.contains(key), second.contains(key));
        let copied = witness(key);
        let observed = OpeningLookup::verify_absence(key, root, &copied);
        assert_eq!(observed, if number == 17 { Ok(()) } else { Err(ProofError::Genesis) });
    }

    let key = address(17);
    let mut copied = witness(key);
    copied[0].1[0] ^= 1;
    assert_eq!(OpeningLookup::verify_absence(key, root, &copied), Err(ProofError::Path));
    let [_, second_again] = OpeningRange::default().children().unwrap();
    let (bits, _) = second_again.parts();
    assert_eq!(OpeningRange::from_prefix(bits, 0), Err(ProofError::Path));
}

#[test]
fn stream_ids_match_the_contract_and_depend_on_every_genesis_byte() {
    let fleet = Fleet::new(3);
    let ensemble = [0, 1, 2].map(|index| fleet.member(index));
    let first = genesis(JOURNAL, &writer(), 1, LinkIndex(0), &ensemble);
    let second = genesis(JOURNAL, &writer(), 2, LinkIndex(0), &ensemble);
    assert_eq!(stream_id(&first), first.stream_id());
    assert_eq!(journal_contract::stream_id(&first), first.stream_id());
    assert_ne!(first.stream_id(), second.stream_id());
    let parsed = StreamGenesis::parse(&first).unwrap();
    assert_eq!(
        (
            parsed.journal,
            parsed.creator,
            parsed.nonce,
            parsed.roster_link,
            parsed.ensemble
        ),
        (JOURNAL, writer(), 1, LinkIndex(0), ensemble)
    );
    let mut bytes = first.as_bytes().to_vec();
    bytes.push(0);
    assert_eq!(
        StreamGenesis::parse(&Genesis::new(bytes.into())),
        Err(ProofError::Encoding)
    );
}

#[test]
fn a_genesis_must_hash_to_its_stream_and_name_roster_keys() {
    let fleet = Fleet::new(4);
    let anchor = fleet.anchor();
    let stream = Stream::new(&fleet, &anchor);
    let mut authority = stream.authority.clone();
    assert_eq!(
        authority.verify(&anchor, StreamId(stream.id().0 ^ 1)),
        Err(ProofError::Genesis),
        "a genesis whose digest does not match the ID"
    );
    // Keeper 4 holds a key, but the roster at link 0 does not enroll it.
    let outsider = [0, 1, 3].map(|index| fleet.member(index));
    authority.genesis = genesis(JOURNAL, &writer(), 42, LinkIndex(0), &outsider);
    assert_eq!(
        authority.verify(&anchor, authority.stream()),
        Err(ProofError::Genesis)
    );
    // A roster keeper with a key the roster does not hold.
    let mut forged = [0, 1, 2].map(|index| fleet.member(index));
    forged[2].key = fleet.member(3).key;
    authority.genesis = genesis(JOURNAL, &writer(), 42, LinkIndex(0), &forged);
    assert_eq!(
        authority.verify(&anchor, authority.stream()),
        Err(ProofError::Genesis)
    );
    // Another journal, and a roster link beyond the journal chain.
    let ensemble = [0, 1, 2].map(|index| fleet.member(index));
    for genesis in [
        genesis(JournalId(0x11), &writer(), 42, LinkIndex(0), &ensemble),
        genesis(JOURNAL, &writer(), 42, LinkIndex(1), &ensemble),
    ] {
        authority.genesis = genesis;
        assert_eq!(
            authority.verify(&anchor, authority.stream()),
            Err(ProofError::Genesis)
        );
    }
}

#[test]
fn the_journal_chain_enrolls_rotates_and_retires_keepers() {
    let fleet = Fleet::new(5);
    let anchor = fleet.anchor();
    let mut journal = JournalChain::new(&anchor);
    let signers = [fleet.id(0), fleet.id(1)];
    let operator = |journal: &JournalChain, kind| {
        let tip = journal.chain().checkpoint();
        let epoch = if tip.epoch.0 == 0 { 1 } else { tip.epoch.0 };
        next_link(&tip, Epoch(epoch), Lsn(0), kind)
    };
    let tip = journal.chain().checkpoint();
    journal
        .extend(&fleet.certify(seal(&tip, 1, 0), &signers))
        .unwrap();
    // Enroll keepers 4 and 5.
    for index in [3, 4] {
        let link = operator(
            &journal,
            LinkKind::Enroll {
                member: fleet.member(index),
                zone: format!("zone-{index}"),
            },
        );
        journal.extend(&fleet.certify(link, &signers)).unwrap();
    }
    assert_eq!(journal.roster_tip().len(), 5);
    assert_eq!(journal.roster(LinkIndex(1)).unwrap().len(), 3);
    // Rotate keeper 4's key.
    let rotated = Member {
        key: Signer::generate().0.public_key(),
        ..fleet.member(3)
    };
    let link = operator(
        &journal,
        LinkKind::Enroll {
            member: rotated,
            zone: "zone-3".into(),
        },
    );
    journal.extend(&fleet.certify(link, &signers)).unwrap();
    assert_eq!(
        journal.roster_tip().get(fleet.id(3)).unwrap().member,
        rotated
    );
    assert_eq!(
        journal
            .roster(LinkIndex(2))
            .unwrap()
            .get(fleet.id(3))
            .unwrap()
            .member,
        fleet.member(3)
    );
    // Enrolling another keeper with keeper 5's key is refused.
    let stolen = Member {
        keeper: KeeperId(99),
        ..fleet.member(4)
    };
    let link = operator(
        &journal,
        LinkKind::Enroll {
            member: stolen,
            zone: "zone-9".into(),
        },
    );
    assert_eq!(
        journal.extend(&fleet.certify(link, &signers)),
        Err(ProofError::Link)
    );
    // Retire keeper 5, then refuse retiring it again.
    let retire = |journal: &JournalChain| {
        operator(
            journal,
            LinkKind::Retire {
                keeper: fleet.id(4),
            },
        )
    };
    journal
        .extend(&fleet.certify(retire(&journal), &signers))
        .unwrap();
    assert!(journal.roster_tip().get(fleet.id(4)).is_none());
    assert_eq!(
        journal.extend(&fleet.certify(retire(&journal), &signers)),
        Err(ProofError::Link)
    );
    // A stream genesis verifies against the roster at its roster link.
    let rotated_ensemble = [fleet.member(0), fleet.member(1), rotated];
    let genesis = genesis(JOURNAL, &writer(), 1, LinkIndex(4), &rotated_ensemble);
    journal.genesis(genesis.stream_id(), &genesis).unwrap();
    let stale = self::genesis(
        JOURNAL,
        &writer(),
        1,
        LinkIndex(4),
        &[fleet.member(0), fleet.member(1), fleet.member(3)],
    );
    assert_eq!(
        journal.genesis(stale.stream_id(), &stale),
        Err(ProofError::Genesis)
    );
    // Journal-only links never appear in a stream chain.
    let mut stream = Stream::new(&fleet, &anchor);
    stream.seal(&fleet, 1, 0);
    let tip = stream.tip();
    let enroll = next_link(
        &tip,
        tip.epoch,
        Lsn(0),
        LinkKind::Enroll {
            member: fleet.member(3),
            zone: "zone-3".into(),
        },
    );
    assert_eq!(
        stream.push(fleet.certify(enroll, &signers)),
        Err(ProofError::Link)
    );
    // The journal stream's own authority carries the journal links.
    let authority = Authority {
        journal: Vec::new(),
        genesis: anchor.genesis().clone(),
        links: Vec::new(),
    };
    assert_eq!(
        authority
            .verify(&anchor, anchor.stream())
            .unwrap()
            .checkpoint()
            .index,
        LinkIndex(0)
    );
}

#[test]
fn certificates_need_two_distinct_genuine_members() {
    let fleet = Fleet::new(4);
    let ensemble = [0, 1, 2].map(|index| fleet.member(index));
    let statement = Statement::Link([9; 32]);
    let good = Certificate {
        shares: fleet.shares(&statement, &[fleet.id(0), fleet.id(2)]),
        statement: statement.clone(),
    };
    good.verify(&ensemble).unwrap();
    let with = |shares: Vec<Share>| Certificate {
        statement: statement.clone(),
        shares,
    };
    // Under quorum.
    assert_eq!(
        with(good.shares[..1].to_vec()).verify(&ensemble),
        Err(ProofError::Certificate)
    );
    // Duplicate signer.
    assert_eq!(
        with(vec![good.shares[0].clone(), good.shares[0].clone()]).verify(&ensemble),
        Err(ProofError::Certificate)
    );
    // Outsider: keeper 4 is not in the ensemble.
    let outsider = fleet.shares(&statement, &[fleet.id(3)]).remove(0);
    assert_eq!(
        with(vec![good.shares[0].clone(), outsider]).verify(&ensemble),
        Err(ProofError::Certificate)
    );
    // Forged: keeper 2's share signed with keeper 4's key.
    let mut forged = sign_round(fleet.signer(fleet.id(3)), fleet.id(1), &[statement.clone()]);
    assert_eq!(
        with(vec![good.shares[0].clone(), forged.remove(0)]).verify(&ensemble),
        Err(ProofError::Share)
    );
    // A share for another statement.
    let other = fleet
        .shares(&Statement::Link([8; 32]), &[fleet.id(1)])
        .remove(0);
    assert_eq!(
        with(vec![good.shares[0].clone(), other]).verify(&ensemble),
        Err(ProofError::Share)
    );
    // A bad round path, a wrong index and an index outside the round.
    let damages: [fn(&mut Share); 4] = [
        |share: &mut Share| share.path[0][0] ^= 1,
        |share: &mut Share| share.path.push([0; 32]),
        |share: &mut Share| share.index ^= 1,
        |share: &mut Share| share.index = share.round_size,
    ];
    for damage in damages {
        let mut shares = good.shares.clone();
        damage(&mut shares[1]);
        assert_eq!(with(shares).verify(&ensemble), Err(ProofError::Share));
    }
}

#[test]
fn rounds_sign_every_statement_once() {
    let fleet = Fleet::new(1);
    let statements: Vec<_> = (0..7u8).map(|byte| Statement::Link([byte; 32])).collect();
    let shares = sign_round(&fleet.signers[0], fleet.id(0), &statements);
    assert!(
        shares
            .windows(2)
            .all(|pair| pair[0].signature == pair[1].signature)
    );
    for (statement, share) in statements.iter().zip(&shares) {
        share
            .verify(statement, &fleet.signers[0].public_key())
            .unwrap();
        assert_eq!(
            Statement::decode(&statement.bytes()).as_ref(),
            Ok(statement)
        );
    }
    let member = fleet.member(0);
    for statement in [
        Statement::Head(TreeHead {
            stream: StreamId(3),
            size: 9,
            root: [1; 32],
            link: LinkIndex(2),
            digest: [2; 32],
        }),
        Statement::Admission {
            previous: [3; 32],
            member,
        },
    ] {
        assert_eq!(Statement::decode(&statement.bytes()), Ok(statement));
    }
}

#[test]
fn links_follow_the_chain_rules() {
    let fleet = Fleet::new(5);
    let anchor = fleet.anchor();
    let mut stream = Stream::new(&fleet, &anchor);
    stream.seal(&fleet, 2, 0);
    let tip = stream.tip();
    let signers = keepers(&tip.ensemble);
    // Seals must increase the epoch.
    for epoch in [1, 2] {
        assert_eq!(
            stream.push(fleet.certify(seal(&tip, epoch, 0), &signers[..2])),
            Err(ProofError::Link),
            "a non-increasing Seal"
        );
    }
    // Links must chain and must not move `at` backwards.
    let mut gap = seal(&tip, 3, 0);
    gap.index = LinkIndex(3);
    assert_eq!(
        stream.push(fleet.certify(gap, &signers[..2])),
        Err(ProofError::Link)
    );
    let mut forked = seal(&tip, 3, 0);
    forked.previous = [0; 32];
    assert_eq!(
        stream.push(fleet.certify(forked, &signers[..2])),
        Err(ProofError::Link)
    );
    stream.seal(&fleet, 3, 5);
    let tip = stream.tip();
    assert_eq!(
        stream.push(fleet.certify(seal(&tip, 4, 4), &signers[..2])),
        Err(ProofError::Link)
    );
    // A link certified by only one member.
    assert_eq!(
        stream.push(fleet.certify(seal(&tip, 4, 5), &signers[..1])),
        Err(ProofError::Certificate)
    );
    let reconfigure = |member: Member, slot: u8, admission: Share| {
        next_link(
            &tip,
            tip.epoch,
            Lsn(5),
            LinkKind::Reconfigure {
                slot,
                member,
                admission,
            },
        )
    };
    let joiner = fleet.member(3);
    // A bad admission: signed by another key, or over another previous link.
    for admission in [
        fleet.admission(tip.digest, joiner, fleet.id(4)),
        fleet.admission([0; 32], joiner, joiner.keeper),
    ] {
        assert_eq!(
            stream.push(fleet.certify(reconfigure(joiner, 2, admission), &signers[..2])),
            Err(ProofError::Link),
            "a bad admission"
        );
    }
    // A Reconfigure can change one slot only: an incoming member already
    // holding another slot would change two, and an unchanged slot changes none.
    let admission = |member: Member| fleet.admission(tip.digest, member, member.keeper);
    for (member, slot) in [(fleet.member(0), 2), (fleet.member(2), 2)] {
        assert_eq!(
            stream.push(fleet.certify(reconfigure(member, slot, admission(member)), &signers[..2])),
            Err(ProofError::Link),
            "a two-slot Reconfigure"
        );
    }
    // A Reconfigure at another epoch.
    let mut stale = reconfigure(joiner, 2, admission(joiner));
    stale.epoch = Epoch(2);
    assert_eq!(
        stream.push(fleet.certify(stale, &signers[..2])),
        Err(ProofError::Link)
    );
    // Nothing follows a Delete.
    let delete = next_link(&tip, tip.epoch, Lsn(5), LinkKind::Delete);
    stream.push(fleet.certify(delete, &signers[..2])).unwrap();
    assert!(stream.tip().deleted);
    let tip = stream.tip();
    assert_eq!(
        stream.push(fleet.certify(seal(&tip, 4, 5), &signers[..2])),
        Err(ProofError::Link),
        "a link after Delete"
    );
    // Links survive their canonical encoding.
    for link in &stream.authority.links {
        assert_eq!(Link::decode(&link.link.bytes()).as_ref(), Ok(&link.link));
    }
}

#[test]
fn heads_end_where_their_ensemble_hands_off() {
    let fleet = Fleet::new(4);
    let anchor = fleet.anchor();
    let mut stream = Stream::new(&fleet, &anchor);
    stream.seal(&fleet, 1, 0);
    let tree = tree(stream.id(), &[1; 8]);
    // Keeper 3 is replaced by keeper 4 after record 5.
    stream.reconfigure(&fleet, 2, fleet.member(3), 5);
    let old = [fleet.id(0), fleet.id(2)];
    let new = [fleet.id(1), fleet.id(3)];
    // A head under the old link at or below the hand-off verifies.
    let head = stream.head(&fleet, &tree, 5, 1, &old);
    stream.cut(head, &tree, 3).verify(&anchor).unwrap();
    // Above it, the old ensemble no longer governs: size > next.at.
    let head = stream.head(&fleet, &tree, 6, 1, &old);
    assert_eq!(
        stream.cut(head, &tree, 6).verify(&anchor),
        Err(ProofError::Head)
    );
    // The new link needs the new ensemble.
    let head = stream.head(&fleet, &tree, 8, 2, &new);
    stream.cut(head, &tree, 8).verify(&anchor).unwrap();
    let head = stream.head(&fleet, &tree, 8, 2, &old);
    assert_eq!(
        stream.cut(head, &tree, 8).verify(&anchor),
        Err(ProofError::Certificate)
    );
    // A head below its own link's position, and a forged root.
    let head = stream.head(&fleet, &tree, 4, 2, &new);
    assert_eq!(
        stream.cut(head, &tree, 4).verify(&anchor),
        Err(ProofError::Head)
    );
    let mut cut = stream.cut(stream.head(&fleet, &tree, 8, 2, &new), &tree, 4);
    cut.root[0] ^= 1;
    assert_eq!(cut.verify(&anchor), Err(ProofError::Path));
    // Another anchor rejects everything.
    let foreign = Fleet::new(3).anchor();
    assert!(
        stream
            .cut(stream.head(&fleet, &tree, 8, 2, &new), &tree, 8)
            .verify(&foreign)
            .is_err()
    );
}

#[test]
fn revocation_is_not_protection() {
    let fleet = Fleet::new(5);
    let anchor = fleet.anchor();
    let mut stream = Stream::new(&fleet, &anchor);
    stream.seal(&fleet, 1, 0);
    let retired_authority = stream.authority.clone();
    let retired_link = stream.tip().index.0;
    let retired_signers = [fleet.id(0), fleet.id(1)];

    // Both old signers leave after record 1.
    stream.reconfigure(&fleet, 0, fleet.member(3), 1);
    stream.reconfigure(&fleet, 1, fleet.member(4), 1);
    let current_signers = keepers(&stream.tip().ensemble);
    assert!(
        retired_signers
            .iter()
            .all(|id| !current_signers.contains(id))
    );

    let genuine_tree = tree(stream.id(), &[1, 1]);
    let genuine_head = head_of(&stream, &fleet, &genuine_tree, &current_signers[..2]);
    let genuine = stream.cut(genuine_head, &genuine_tree, 2);
    genuine.verify(&anchor).unwrap();

    let mut conflicting_tree = tree(stream.id(), &[1]);
    conflicting_tree
        .append(Leaf {
            payload_sha256: [0xff; 32],
            ..leaf(stream.id(), 2, 1)
        })
        .unwrap();
    let minority_head = stream.head(
        &fleet,
        &conflicting_tree,
        2,
        retired_link,
        &retired_signers[..1],
    );
    let mut conflicting = stream.cut(minority_head, &conflicting_tree, 2);
    conflicting.authority = retired_authority;
    assert_eq!(conflicting.verify(&anchor), Err(ProofError::Certificate));

    // A quorum of fixture keys can still certify a conflicting root under the old authority.
    conflicting.head = stream.head(&fleet, &conflicting_tree, 2, retired_link, &retired_signers);
    assert_eq!(conflicting.end, genuine.end);
    assert_ne!(conflicting.root, genuine.root);
    conflicting.verify(&anchor).unwrap();

    // Only the extended authority can apply the bound from the first move.
    conflicting.authority = stream.authority;
    assert_eq!(conflicting.verify(&anchor), Err(ProofError::Head));
}

#[test]
fn leaves_belong_to_the_writer_of_their_seal_interval() {
    let fleet = Fleet::new(3);
    let anchor = fleet.anchor();
    let mut stream = Stream::new(&fleet, &anchor);
    stream.seal(&fleet, 1, 0);
    // Epoch 3 adopted records 1..=4 and writes from 5.
    stream.seal(&fleet, 3, 4);
    let signers = [fleet.id(0), fleet.id(1)];
    let good = tree(stream.id(), &[1, 1, 1, 1, 3, 3]);
    let head = stream.head(&fleet, &good, 6, 2, &signers);
    let archive = Archive {
        cut: stream.cut(head.clone(), &good, 6),
        tree: good.clone(),
    };
    archive.verify(&anchor).unwrap();
    let inclusion = archive.inclusion(Lsn(5)).unwrap();
    assert_eq!(inclusion.verify(&anchor).unwrap().writer_epoch, Epoch(3));
    // Record 4 claims epoch 3 but lies at or below that seal's `at`.
    let bad = tree(stream.id(), &[1, 1, 1, 3, 3, 3]);
    let head = stream.head(&fleet, &bad, 6, 2, &signers);
    let archive = Archive {
        cut: stream.cut(head, &bad, 6),
        tree: bad,
    };
    assert_eq!(archive.verify(&anchor), Err(ProofError::Leaf));
    assert_eq!(
        archive.inclusion(Lsn(4)).unwrap().verify(&anchor),
        Err(ProofError::Leaf)
    );
    // A leaf of another stream.
    let mut inclusion = Archive {
        cut: stream.cut(head_of(&stream, &fleet, &good, &signers), &good, 6),
        tree: good.clone(),
    }
    .inclusion(Lsn(2))
    .unwrap();
    inclusion.leaf.stream = StreamId(1);
    assert_eq!(inclusion.verify(&anchor), Err(ProofError::Leaf));
}

fn head_of(stream: &Stream, fleet: &Fleet, tree: &Tree<Leaf>, signers: &[KeeperId]) -> Certificate {
    stream.head(fleet, tree, tree.size(), stream.tip().index.0, signers)
}

#[test]
fn consistency_crosses_a_reconfiguration() {
    let fleet = Fleet::new(4);
    let anchor = fleet.anchor();
    let mut stream = Stream::new(&fleet, &anchor);
    stream.seal(&fleet, 1, 0);
    let tree = tree(stream.id(), &[1; 300]);
    let earlier_head = stream.head(&fleet, &tree, 100, 1, &[fleet.id(0), fleet.id(1)]);
    stream.reconfigure(&fleet, 0, fleet.member(3), 120);
    let later_head = stream.head(&fleet, &tree, 300, 2, &[fleet.id(3), fleet.id(2)]);
    let earlier = stream.cut(earlier_head, &tree, 90);
    let later = stream.cut(later_head, &tree, 300);
    let proof = Consistency {
        path: tree.consistency(90, 300).unwrap(),
        earlier: earlier.clone(),
        later: later.clone(),
    };
    proof.verify(&anchor).unwrap();
    assert!(!earlier.same_prefix(&later));
    assert!(later.same_prefix(&stream.cut(later.head.clone(), &tree, 300)));
    assert_eq!(
        (later.journal(), later.stream(), later.end()),
        (JOURNAL, stream.id(), Lsn(300))
    );
    let mut forged = proof.clone();
    forged.path[0][0] ^= 1;
    assert_eq!(forged.verify(&anchor), Err(ProofError::Path));
}

#[test]
fn deleted_streams_end_at_the_delete() {
    let fleet = Fleet::new(3);
    let anchor = fleet.anchor();
    let mut stream = Stream::new(&fleet, &anchor);
    stream.seal(&fleet, 1, 0);
    let tip = stream.tip();
    let signers = [fleet.id(0), fleet.id(1)];
    stream
        .push(fleet.certify(
            next_link(&tip, tip.epoch, Lsn(3), LinkKind::Delete),
            &signers,
        ))
        .unwrap();
    let tree = tree(stream.id(), &[1; 4]);
    let head = stream.head(&fleet, &tree, 3, 2, &signers);
    stream.cut(head, &tree, 3).verify(&anchor).unwrap();
    let head = stream.head(&fleet, &tree, 4, 2, &signers);
    assert_eq!(
        stream.cut(head, &tree, 4).verify(&anchor),
        Err(ProofError::Head)
    );
}

#[test]
fn archives_round_trip_their_framing() {
    let fleet = Fleet::new(4);
    let anchor = fleet.anchor();
    let mut stream = Stream::new(&fleet, &anchor);
    stream.seal(&fleet, 1, 0);
    stream.reconfigure(&fleet, 1, fleet.member(3), 2);
    let mut tree = tree(stream.id(), &[1; 5]);
    tree.append(Leaf {
        timing: Some(Timing {
            exclusive_cutoff_micros: 20,
            receiver_certificate_sha256: [1; 32],
            quorum_sync_upper_micros: 10,
            evidence_sha256: [2; 32],
        }),
        ..leaf(stream.id(), 6, 1)
    })
    .unwrap();
    let head = head_of(&stream, &fleet, &tree, &[fleet.id(0), fleet.id(2)]);
    let archive = Archive {
        cut: stream.cut(head, &tree, 6),
        tree,
    };
    archive.verify(&anchor).unwrap();
    let mut bytes = Vec::new();
    archive.write_to(&mut bytes).unwrap();
    assert_eq!(&bytes[..8], b"LKARCHIV");
    let read = Archive::read_from(&mut bytes.as_slice()).unwrap();
    assert_eq!(read, archive);
    read.verify(&anchor).unwrap();
    // Truncated, extended and retagged files are refused.
    assert!(Archive::read_from(&mut &bytes[..bytes.len() - 1]).is_err());
    let mut extended = bytes.clone();
    extended.push(0);
    assert!(Archive::read_from(&mut extended.as_slice()).is_err());
    let mut retagged = bytes.clone();
    retagged[7] = b'X';
    assert!(Archive::read_from(&mut retagged.as_slice()).is_err());
    // A damaged leaf still frames, but no longer verifies.
    let last = bytes.len() - 80;
    bytes[last] ^= 1;
    if let Ok(damaged) = Archive::read_from(&mut bytes.as_slice()) {
        assert!(damaged.verify(&anchor).is_err());
    }
}

#[test]
fn verification_resumes_from_a_checkpoint() {
    let fleet = Fleet::new(4);
    let anchor = fleet.anchor();
    let mut stream = Stream::new(&fleet, &anchor);
    stream.seal(&fleet, 1, 0);
    let checkpoint = stream.tip();
    stream.reconfigure(&fleet, 2, fleet.member(3), 4);
    stream.seal(&fleet, 2, 6);
    let mut resumed = Chain::resume(checkpoint);
    for link in &stream.authority.links[1..] {
        resumed.extend(link).unwrap();
    }
    assert_eq!(resumed.checkpoint(), stream.tip());
    assert_eq!(resumed.checkpoint().digest(), stream.tip().digest());
    assert_ne!(checkpoint.digest(), stream.tip().digest());
    assert_eq!(resumed.epoch_of(Lsn(1)), Some(Epoch(1)));
    assert_eq!(resumed.epoch_of(Lsn(7)), Some(Epoch(2)));
    // Records at or before a checkpoint's position are unknown to a chain resumed there.
    assert_eq!(Chain::resume(stream.tip()).epoch_of(Lsn(3)), None);
    assert_eq!(stream.chain.epoch_of(Lsn(3)), Some(Epoch(1)));
    // A resumed chain refuses a link that does not follow it.
    let mut wrong = Chain::resume(checkpoint);
    assert_eq!(
        wrong.extend(&stream.authority.links[2]),
        Err(ProofError::Link)
    );
}

#[test]
fn anchors_round_trip_and_compare_independence() {
    let fleet = Fleet::new(6);
    let anchor = fleet.anchor();
    let mut bytes = Vec::new();
    anchor.write_to(&mut bytes).unwrap();
    assert_eq!(Anchor::read(&mut bytes.as_slice()).unwrap(), anchor);
    assert_eq!(anchor.journal(), JOURNAL);
    assert_eq!(anchor.stream(), anchor.genesis().stream_id());
    // Different keeper IDs still cannot reuse the other anchor's keys.
    let same_keys = Anchor::new(
        JournalId(0x20),
        [0, 1, 2].map(|index| Enrolled {
            member: Member {
                keeper: fleet.id(index + 3),
                ..fleet.member(index)
            },
            zone: "z".into(),
        }),
    )
    .unwrap();
    assert!(!anchor.independent_of(&same_keys));
    assert!(!anchor.independent_of(&anchor));
    let other = Fleet::new(6);
    let enrolled = |index| Enrolled {
        member: other.member(index),
        zone: "z".into(),
    };
    let shared_keeper = Anchor::new(JournalId(0x20), [0, 4, 5].map(enrolled)).unwrap();
    assert!(!anchor.independent_of(&shared_keeper));
    assert!(!shared_keeper.independent_of(&anchor));
    let shared_attestation = Anchor::new(
        JournalId(0x20),
        [3, 4, 5].map(|index| {
            let mut member = enrolled(index);
            if index == 3 {
                member.member.attestation = Some(fleet.member(0).key);
            }
            member
        }),
    )
    .unwrap();
    assert!(!anchor.independent_of(&shared_attestation));
    assert!(!shared_attestation.independent_of(&anchor));
    let disjoint = Anchor::new(JournalId(0x20), [3, 4, 5].map(enrolled)).unwrap();
    assert!(anchor.independent_of(&disjoint));
    assert!(disjoint.independent_of(&anchor));
    let same_journal = Anchor::new(JOURNAL, [3, 4, 5].map(enrolled)).unwrap();
    assert!(!anchor.independent_of(&same_journal));
    // Duplicate keepers and trailing bytes are refused.
    let duplicate = Anchor::new(
        JOURNAL,
        [0, 0, 1].map(|index| Enrolled {
            member: fleet.member(index),
            zone: "z".into(),
        }),
    );
    assert_eq!(duplicate, Err(ProofError::Anchor));
    bytes.push(0);
    assert!(Anchor::read(&mut bytes.as_slice()).is_err());
}

#[derive(Debug)]
struct Disk(Arc<[Leaf]>);

impl StoredPage<Leaf> for Disk {
    fn load(&self) -> std::io::Result<Arc<[Leaf]>> {
        Ok(self.0.clone())
    }
}

#[test]
fn the_paged_tree_rejects_stored_leaves_with_the_wrong_root() {
    let stream = StreamId(5);
    let mut paged = tree(stream, &[1; 2 * PAGE]);
    let root = paged.root();
    let page_root = paged.page_root(1).unwrap();
    let mut leaves = paged.page(1).unwrap().to_vec();
    leaves[3] = leaf(stream, PAGE as u64 + 4, 2);
    assert!(paged.store(1, page_root, Arc::new(Disk(leaves.into()))));

    assert!(matches!(
        paged.page(1),
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData
    ));
    assert!(matches!(
        paged.inclusion(Lsn(PAGE as u64 + 1), paged.size()),
        Err(ReadError::Page(error)) if error.kind() == std::io::ErrorKind::InvalidData
    ));
    assert_eq!(paged.root(), root);
}

#[test]
fn the_paged_tree_proves_every_size_with_stored_pages() {
    let stream = StreamId(5);
    let size = 2 * PAGE as u64 + 37;
    let mut paged = tree(stream, &vec![1; size as usize]);
    let flat: Vec<Digest> = paged.leaves().map(|leaf| leaf.unwrap().hash()).collect();
    for index in 0..paged.full_pages() {
        let leaves = paged.page(index).unwrap();
        let root = paged.page_root(index).unwrap();
        assert!(paged.store(index, root, Arc::new(Disk(leaves))));
    }
    assert_eq!(paged.stored_pages(), 2);
    assert_eq!(paged.root(), merkle::root(&flat));
    for size in [1, 2, 3, 255, 256, 257, 512, 513, size] {
        let root = paged.root_at(size).unwrap();
        assert_eq!(root, merkle::root(&flat[..size as usize]));
        for at in [1, size / 2 + 1, size] {
            let path = paged.inclusion(Lsn(at), size).unwrap();
            assert_eq!(path, merkle::path(&flat[..size as usize], at as usize - 1));
            merkle::verify_inclusion(at, flat[at as usize - 1], size, root, &path).unwrap();
        }
        for earlier in [0, 1, size / 3, size] {
            let path = paged.consistency(earlier, size).unwrap();
            merkle::verify_consistency(earlier, size, paged.root_at(earlier).unwrap(), root, &path)
                .unwrap();
        }
    }
    assert_eq!(
        paged.append(leaf(stream, size + 2, 1)),
        Err(ProofError::Position)
    );
    assert_eq!(
        paged.append(leaf(StreamId(6), size + 1, 1)),
        Err(ProofError::Leaf)
    );
}
