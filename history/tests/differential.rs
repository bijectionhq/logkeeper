//! Exercise the same raw proof and signature oracle in Rust and Lean.
use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use journal_history::attest::merkle::{self, Hasher, Parent};
use journal_history::attest::{
    Anchor, Archive, Authority, Certificate, CertifiedCut, CertifiedLink, Committed, Cut,
    DifferentialProof, Inclusion, JournalProof, Leaf, Link, RosterEntry, RosterRecord, Round,
    differential_verdict, sign_round_with,
};
use journal_history::kernel::{Genesis, Link as EntryLink, LinkKind, Member, Params, Q_CELL_MS, Tenure};
use journal_history::{CellId, PoolId, Scope, Digest, JournalId, KeeperId, LinkIndex, Lsn, Share, Signer, StreamId};

struct Structural;

impl Hasher for Structural {
    fn hash(bytes: &[u8]) -> Digest {
        let mut h = 0xcbf29ce484222325u64;
        for &byte in bytes {
            h = (h ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
        let mut digest = [0; 32];
        for word in digest.as_chunks_mut::<8>().0 {
            word.copy_from_slice(&h.to_be_bytes());
            h = h.wrapping_mul(0x9e3779b97f4a7c15).rotate_left(17);
        }
        digest
    }

    fn empty() -> Digest {
        Self::hash(&[])
    }

    fn leaf(bytes: &[u8]) -> Digest {
        Self::hash(&[&[0], bytes].concat())
    }
}

impl Parent for Structural {
    fn parent(left: Digest, right: Digest) -> Digest {
        Self::hash(&[&[1], &left[..], &right[..]].concat())
    }
}

fn leaf(bytes: &[u8]) -> Leaf {
    Leaf {
        payload_sha256: Structural::hash(bytes),
    }
}

/// A plain record's leaf (CONTRACT §5a: `RECORD tag | masking u8 | bytes`).
fn record_leaf(bytes: &[u8]) -> Leaf {
    leaf(&[b"logkeeper/record/v1\0".as_slice(), &[0], bytes].concat())
}

fn root(leaves: &[Leaf]) -> Digest {
    merkle::root::<Structural>(&leaf_hashes(leaves))
}

fn leaf_hashes(leaves: &[Leaf]) -> Vec<Digest> {
    leaves
        .iter()
        .map(|leaf| Structural::leaf(&leaf.bytes()))
        .collect()
}

fn genesis_digest(genesis: &Genesis) -> Digest {
    Structural::hash(&genesis.bytes().unwrap())
}

fn genesis_id(genesis: &Genesis) -> StreamId {
    StreamId(u128::from_be_bytes(
        genesis_digest(genesis)[..16].try_into().unwrap(),
    ))
}

fn link_digest(link: &Link) -> Digest {
    Structural::hash(&link.bytes().unwrap())
}

fn statement(link: &CertifiedLink) -> Committed {
    Committed {
        stream: link.link.stream,
        size: link.link.entry.at.0,
        root: link.root,
        link: link.link.index,
        digest: link_digest(&link.link),
    }
}

#[derive(Clone, Copy)]
struct SignatureFact {
    key: Digest,
    round: Round,
    signature: [u8; 64],
}

#[derive(Clone)]
enum Case {
    Cut(Cut),
    Inclusion(Inclusion),
    Archive(Archive),
}

impl Case {
    fn cut(&self) -> &Cut {
        match self {
            Self::Cut(cut) => cut,
            Self::Inclusion(inclusion) => &inclusion.cut,
            Self::Archive(archive) => &archive.cut,
        }
    }

    fn cut_mut(&mut self) -> &mut Cut {
        match self {
            Self::Cut(cut) => cut,
            Self::Inclusion(inclusion) => &mut inclusion.cut,
            Self::Archive(archive) => &mut archive.cut,
        }
    }

    fn verify(&self, anchor: &Anchor) -> bool {
        let proof = match self {
            Self::Cut(cut) => DifferentialProof::Cut(cut),
            Self::Inclusion(inclusion) => DifferentialProof::Inclusion(inclusion),
            Self::Archive(archive) => DifferentialProof::Archive(archive),
        };
        differential_verdict::<Structural>(anchor, proof)
    }

    fn portable(&self) -> (Self, Vec<u8>) {
        match self {
            Self::Cut(cut) => {
                let bytes = cut.bytes().unwrap();
                (Self::Cut(Cut::decode(&bytes).unwrap()), bytes)
            }
            Self::Inclusion(proof) => {
                let bytes = proof.bytes().unwrap();
                (Self::Inclusion(Inclusion::decode(&bytes).unwrap()), bytes)
            }
            Self::Archive(proof) => {
                let bytes = proof.bytes().unwrap();
                (Self::Archive(Archive::decode(&bytes).unwrap()), bytes)
            }
        }
    }
}

struct Fixture {
    anchor: Anchor,
    keys: Vec<Signer>,
    oracle: Vec<SignatureFact>,
    cases: Vec<Case>,
}

impl Fixture {
    fn new(n: u8, seed: u64) -> Self {
        let keys: Vec<_> = (0..=n)
            .map(|i| {
                let mut key_seed = [i; 32];
                key_seed[..8].copy_from_slice(&seed.to_be_bytes());
                Signer::from_seed(&key_seed)
            })
            .collect();
        let initial: Vec<_> = keys[..usize::from(n)]
            .iter()
            .enumerate()
            .map(|(i, key)| RosterEntry {
                member: Member {
                    keeper: KeeperId(i as u128 + 1),
                    key: key.public_key(),
                },
                zone: format!("z{}", i / usize::from(n / 2)),
                attestation: None,
            })
            .collect();
        let params = Params {
            n,
            quiet_ms: Q_CELL_MS,
            quota_bytes: 4096,
            max_record_bytes: 512,
            max_batch_bytes: 2048,
        };
        let anchor = Anchor::new(
            JournalId(u128::from(seed) + 1),
            params,
            Scope {
                cell: CellId::new("cell").unwrap(),
                pool: PoolId::new("pool").unwrap(),
            },
            initial,
        ).unwrap();
        let mut fixture = Self {
            anchor,
            keys,
            oracle: vec![],
            cases: vec![],
        };
        fixture.build(seed);
        fixture
    }

    fn cert(&mut self, statement: Committed, members: &[usize]) -> Certificate {
        let other = Committed {
            size: statement.size + 1,
            ..statement
        };
        let statements = [other, statement];
        let round_root =
            merkle::root::<Structural>(&statements.map(|stmt| Structural::leaf(&stmt.bytes())));
        let mut shares = Vec::new();
        for &i in members {
            let keeper = KeeperId(i as u128 + 1);
            let signer = &self.keys[i];
            let share = sign_round_with::<Structural>(signer, keeper, &statements).remove(1);
            self.oracle.push(SignatureFact {
                key: signer.public_key(),
                round: Round {
                    keeper,
                    size: 2,
                    root: round_root,
                },
                signature: share.signature,
            });
            shares.push(share);
        }
        Certificate { statement, shares }
    }

    fn link(
        &mut self,
        genesis: &Genesis,
        links: &[CertifiedLink],
        entry: EntryLink,
        root: Digest,
        members: &[usize],
    ) -> CertifiedLink {
        let link = Link {
            stream: genesis_id(genesis),
            index: LinkIndex(links.len() as u64 + 1),
            previous: links
                .last()
                .map_or_else(|| genesis_digest(genesis), |link| link_digest(&link.link)),
            entry,
        };
        let mut certified = CertifiedLink {
            link,
            root,
            shares: vec![],
        };
        certified.shares = self.cert(statement(&certified), members).shares;
        certified
    }

    fn build(&mut self, seed: u64) {
        let journal_genesis = self.anchor.genesis().clone();
        let n = usize::from(journal_genesis.params.n);
        let outgoing: Vec<_> = (0..=n / 2).collect();
        let spare = RosterEntry {
            member: Member {
                keeper: KeeperId(n as u128 + 1),
                key: self.keys[n].public_key(),
            },
            zone: "spare".into(),
            attestation: None,
        };
        let records = vec![RosterRecord::Enroll(spare.clone())];
        let roster_root = root(&[record_leaf(&records[0].bytes().unwrap())]);
        let seal = LinkKind::Seal {
            proposal: u128::from(seed) + 17,
            tenure: Tenure::Writer,
        };
        let journal_seal = self.link(
            &journal_genesis,
            &[],
            EntryLink {
                epoch: 1,
                at: Lsn(0),
                kind: seal.clone(),
            },
            Structural::empty(),
            &outgoing,
        );
        let roster_head = self.cert(
            Committed {
                size: 1,
                root: roster_root,
                ..statement(&journal_seal)
            },
            &outgoing,
        );
        let journal = JournalProof {
            links: vec![journal_seal],
            cut: Some(CertifiedCut {
                head: roster_head,
                end: Lsn(1),
                root: roster_root,
                path: vec![],
            }),
            roster_records: records,
        };
        let genesis = Genesis {
            nonce: u128::from(seed) + 1,
            ..journal_genesis
        };
        let leaves: Vec<_> = (0..3u64)
            .map(|i| leaf(&seed.wrapping_mul(3).wrapping_add(i).to_be_bytes()))
            .collect();

        let mut links = vec![self.link(
            &genesis,
            &[],
            EntryLink {
                epoch: 1,
                at: Lsn(0),
                kind: seal,
            },
            Structural::empty(),
            &outgoing,
        )];
        let end = self.link(
            &genesis,
            &links,
            EntryLink {
                epoch: 1,
                at: Lsn(3),
                kind: LinkKind::End { dispose: false },
            },
            root(&leaves),
            &outgoing,
        );
        let head = Certificate {
            statement: statement(&end),
            shares: end.shares.clone(),
        };
        let full = CertifiedCut {
            end: Lsn(3),
            root: head.statement.root,
            path: vec![],
            head,
        };
        links.push(end);
        let authority = Authority {
            journal,
            genesis,
            links,
        };
        let full_cut = Cut {
            authority,
            proof: full,
        };
        let hashes = leaf_hashes(&leaves);
        let mut partial = full_cut.clone();
        partial.proof.end = Lsn(1);
        partial.proof.root = hashes[0];
        partial.proof.path = vec![hashes[1], hashes[2]];
        let index = (seed % 3) as usize;
        self.cases = vec![
            Case::Cut(partial),
            Case::Inclusion(Inclusion {
                cut: full_cut.clone(),
                at: Lsn(index as u64 + 1),
                leaf: leaves[index],
                path: merkle::path::<Structural>(&hashes, index).unwrap(),
            }),
            Case::Archive(Archive {
                cut: full_cut,
                leaves,
            }),
        ];
    }
}

fn flip(bytes: &mut [u8], rnd: u64) {
    let n = bytes.len() * 8;
    let bit = (rnd as usize) % n;
    bytes[bit / 8] ^= 1 << (bit % 8);
}

fn mutate_case(case: &mut Case, family: usize, rnd: u64) {
    let proof = case.cut_mut();
    let share = (rnd as usize) % proof.proof.head.shares.len();
    let link = (rnd as usize) % proof.authority.links.len();
    match family {
        0 => flip(&mut proof.proof.head.statement.digest, rnd),
        1 => flip(&mut proof.proof.head.statement.root, rnd),
        2 => flip(&mut proof.proof.head.shares[share].signature, rnd),
        3 => proof.proof.head.shares.truncate(1),
        4 => proof.proof.head.shares[0] = proof.proof.head.shares[1].clone(),
        5 => proof.proof.head.shares[share].keeper = KeeperId(1),
        6 => proof.proof.head.shares[share].index ^= (rnd as u32) | 2,
        7 => proof.proof.head.shares[share].round_size ^= (rnd as u32) | 4,
        8 => proof.proof.head.shares[share].path.push([rnd as u8; 32]),
        9 => flip(&mut proof.authority.links[link].link.previous, rnd),
        10 => proof.authority.links.swap(0, link.max(1)),
        11 => proof.authority.genesis.nonce ^= u128::from(rnd | 1),
        12 => proof.authority.genesis.params.quiet_ms = rnd % Q_CELL_MS,
        13 => proof.authority.journal.roster_records.clear(),
        14 => proof.proof.end.0 = 4 + rnd % 20,
        15 => proof.proof.path.push([rnd as u8; 32]),
        16 => match case {
            Case::Cut(cut) => cut.proof.path.reverse(),
            Case::Inclusion(proof) => flip(&mut proof.leaf.payload_sha256, rnd),
            Case::Archive(proof) => proof.leaves.swap(0, 1),
        },
        17 => match case {
            Case::Cut(cut) => flip(&mut cut.proof.root, rnd),
            Case::Inclusion(proof) => proof.path.push([rnd as u8; 32]),
            Case::Archive(proof) => proof.leaves.truncate(2),
        },
        _ => unreachable!(),
    }
}

fn list<T>(values: &[T], out: &mut String, mut item: impl FnMut(&T, &mut String)) {
    out.push('[');
    for (i, value) in values.iter().enumerate() {
        if i != 0 {
            out.push(',');
        }
        item(value, out);
    }
    out.push(']');
}

fn hex(bytes: &[u8], out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push('"');
    for &byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 15)]));
    }
    out.push('"');
}

fn json_digest(digest: &Digest, out: &mut String) {
    hex(digest, out);
}

fn json_zone(zone: &str, out: &mut String) {
    // All zones in this generated corpus are simple ASCII placements.
    assert!(zone.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    write!(out, r#""{zone}""#).unwrap();
}

fn json_member_fields(member: &Member, zone: &str, out: &mut String) {
    out.push_str(r#""keeper":"#);
    hex(&member.keeper.0.to_be_bytes(), out);
    out.push_str(r#","key":"#);
    hex(&member.key, out);
    out.push_str(r#","zone":"#);
    json_zone(zone, out);
}

fn json_member(member: &Member, zone: &str, out: &mut String) {
    out.push('{');
    json_member_fields(member, zone, out);
    out.push('}');
}

fn json_roster_entry(entry: &RosterEntry, out: &mut String) {
    out.push('{');
    json_member_fields(&entry.member, &entry.zone, out);
    out.push_str(r#","attestation":"#);
    if let Some(key) = &entry.attestation {
        hex(key, out);
    } else {
        out.push_str("null");
    }
    out.push('}');
}

fn json_roster_record(record: &RosterRecord, out: &mut String) {
    match record {
        RosterRecord::Enroll(entry) => {
            out.push_str(r#"{"kind":"enroll","entry":"#);
            json_roster_entry(entry, out);
        }
        RosterRecord::Retire(keeper) => {
            out.push_str(r#"{"kind":"retire","keeper":"#);
            hex(&keeper.0.to_be_bytes(), out);
        }
        RosterRecord::Rotate(entry) => {
            out.push_str(r#"{"kind":"rotate","entry":"#);
            json_roster_entry(entry, out);
        }
        RosterRecord::Snapshot(entries) => {
            out.push_str(r#"{"kind":"snapshot","entries":["#);
            for (i, entry) in entries.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_roster_entry(entry, out);
            }
            out.push(']');
        }
    }
    out.push('}');
}

fn json_params(params: Params, out: &mut String) {
    write!(
        out,
        r#"{{"n":{},"quietMs":{},"quotaBytes":{},"maxRecordBytes":{},"maxBatchBytes":{}}}"#,
        params.n,
        params.quiet_ms,
        params.quota_bytes,
        params.max_record_bytes,
        params.max_batch_bytes,
    )
    .unwrap();
}

fn json_genesis(genesis: &Genesis, out: &mut String) {
    out.push_str(r#"{"journal":"#);
    hex(&genesis.journal.0.to_be_bytes(), out);
    out.push_str(r#","nonce":"#);
    hex(&genesis.nonce.to_be_bytes(), out);
    write!(
        out,
        r#","rosterAt":{},"base":{},"params":"#,
        genesis.roster_at.0, genesis.base.0
    )
    .unwrap();
    json_params(genesis.params, out);
    out.push_str(r#","members":"#);
    list(&genesis.members, out, |(member, zone), out| {
        json_member(member, zone, out)
    });
    out.push('}');
}

fn json_statement(stmt: &Committed, out: &mut String) {
    out.push_str(r#"{"stream":"#);
    hex(&stmt.stream.0.to_be_bytes(), out);
    write!(out, r#","size":{},"root":"#, stmt.size).unwrap();
    hex(&stmt.root, out);
    write!(out, r#","link":{},"digest":"#, stmt.link.0).unwrap();
    hex(&stmt.digest, out);
    out.push('}');
}

fn json_share(share: &Share, out: &mut String) {
    out.push_str(r#"{"keeper":"#);
    hex(&share.keeper.0.to_be_bytes(), out);
    write!(
        out,
        r#","roundSize":{},"index":{},"path":"#,
        share.round_size, share.index
    )
    .unwrap();
    list(&share.path, out, json_digest);
    out.push_str(r#","signature":"#);
    hex(&share.signature, out);
    out.push('}');
}

fn json_cert(statement: &Committed, shares: &[Share], out: &mut String) {
    out.push_str(r#"{"statement":"#);
    json_statement(statement, out);
    out.push_str(r#","shares":"#);
    list(shares, out, json_share);
    out.push('}');
}

fn json_link(certified: &CertifiedLink, out: &mut String) {
    let link = &certified.link;
    out.push_str(r#"{"link":{"stream":"#);
    hex(&link.stream.0.to_be_bytes(), out);
    write!(out, r#","index":{},"previous":"#, link.index.0).unwrap();
    hex(&link.previous, out);
    write!(
        out,
        r#","epoch":{},"at":{},"kind":"#,
        link.entry.epoch, link.entry.at.0
    )
    .unwrap();
    match &link.entry.kind {
        LinkKind::Seal { proposal, tenure } => {
            let tenure = match tenure {
                Tenure::Writer => "writer",
                Tenure::Custody => "custody",
            };
            write!(out, r#""seal","tenure":"{tenure}","proposal":"#).unwrap();
            hex(&proposal.to_be_bytes(), out);
        }
        LinkKind::Extend { next } => {
            out.push_str(r#""extend","next":"#);
            json_genesis(next, out);
        }
        LinkKind::Release { to } => {
            out.push_str(r#""release","to":"#);
            match to {
                Some(node) => hex(&node.0.to_be_bytes(), out),
                None => out.push_str("null"),
            }
        }
        LinkKind::Config { config } => write!(
            out,
            r#""config","share":"{:032x}","read_fanout":{}"#,
            config.share.0, config.read_fanout
        )
        .unwrap(),
        LinkKind::End { dispose } => write!(out, r#""end","dispose":{dispose}"#).unwrap(),
    }
    out.push_str(r#"},"root":"#);
    hex(&certified.root, out);
    out.push_str(r#","shares":"#);
    list(&certified.shares, out, json_share);
    out.push('}');
}

fn json_certified_cut(cut: &CertifiedCut, out: &mut String) {
    out.push_str(r#"{"head":"#);
    json_cert(&cut.head.statement, &cut.head.shares, out);
    write!(out, r#","end":{},"root":"#, cut.end.0).unwrap();
    hex(&cut.root, out);
    out.push_str(r#","path":"#);
    list(&cut.path, out, json_digest);
    out.push('}');
}

fn json_authority(authority: &Authority, out: &mut String) {
    out.push_str(r#"{"journal":{"links":"#);
    list(&authority.journal.links, out, json_link);
    out.push_str(r#","cut":"#);
    if let Some(cut) = &authority.journal.cut {
        json_certified_cut(cut, out);
    } else {
        out.push_str("null");
    }
    out.push_str(r#","records":"#);
    list(&authority.journal.roster_records, out, json_roster_record);
    out.push_str(r#"},"genesis":"#);
    json_genesis(&authority.genesis, out);
    out.push_str(r#","links":"#);
    list(&authority.links, out, json_link);
    out.push('}');
}

fn json_fact(fact: &SignatureFact, out: &mut String) {
    out.push_str(r#"{"key":"#);
    hex(&fact.key, out);
    out.push_str(r#","keeper":"#);
    hex(&fact.round.keeper.0.to_be_bytes(), out);
    write!(out, r#","roundSize":{},"root":"#, fact.round.size).unwrap();
    hex(&fact.round.root, out);
    out.push_str(r#","signature":"#);
    hex(&fact.signature, out);
    out.push('}');
}

fn json_case(fixture: &Fixture, case: &Case) -> String {
    let kind = match case {
        Case::Cut(_) => "cut",
        Case::Inclusion(_) => "inclusion",
        Case::Archive(_) => "archive",
    };
    let mut out = format!(r#"{{"kind":"{kind}","anchor":{{"journal":"#);
    hex(&fixture.anchor.genesis().journal.0.to_be_bytes(), &mut out);
    out.push_str(r#","params":"#);
    json_params(fixture.anchor.genesis().params, &mut out);
    out.push_str(r#","initial":"#);
    list(fixture.anchor.initial(), &mut out, json_roster_entry);
    out.push_str(r#"},"authority":"#);
    json_authority(&case.cut().authority, &mut out);
    out.push_str(r#","proof":"#);
    json_certified_cut(&case.cut().proof, &mut out);
    match case {
        Case::Cut(_) => {}
        Case::Inclusion(proof) => {
            write!(out, r#","at":{},"leaf":"#, proof.at.0).unwrap();
            hex(&proof.leaf.payload_sha256, &mut out);
            out.push_str(r#","path":"#);
            list(&proof.path, &mut out, json_digest);
        }
        Case::Archive(proof) => {
            out.push_str(r#","leaves":"#);
            list(&proof.leaves, &mut out, |leaf, out| {
                hex(&leaf.payload_sha256, out)
            });
        }
    }
    out.push_str(r#","signatures":"#);
    list(&fixture.oracle, &mut out, json_fact);
    out.push('}');
    out
}

fn replay(count: usize, mut submit: impl FnMut(&Fixture, &Case, bool)) {
    let mut remaining = count;
    let mut seed = 0u64;
    let mut rng = 0x9e3779b97f4a7c15u64;
    loop {
        let n = if seed.is_multiple_of(2) { 3 } else { 5 };
        let fixture = Fixture::new(n, seed);
        // A mutation that leaves a case's bytes unchanged (such as naming a
        // share's own keeper) is no mutant: honest bytes count as seen.
        let mut seen = HashSet::new();
        for case in &fixture.cases {
            let (case, bytes) = case.portable();
            assert!(
                case.verify(&fixture.anchor),
                "honest fixture {seed} rejected"
            );
            submit(&fixture, &case, true);
            seen.insert(bytes);
        }
        for i in 0..270 {
            if remaining == 0 {
                break;
            }
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let mut mutated = fixture.cases[i % fixture.cases.len()].clone();
            mutate_case(&mut mutated, i / fixture.cases.len() % 18, rng);
            let (mutated, bytes) = mutated.portable();
            if !seen.insert(bytes) {
                continue;
            }
            let verdict = mutated.verify(&fixture.anchor);
            assert!(!verdict, "mutant {seed}:{i} accepted");
            submit(&fixture, &mutated, verdict);
            remaining -= 1;
        }
        if remaining == 0 {
            break;
        }
        seed += 1;
    }
}

fn compare_with_lean(count: usize) {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let lean = manifest.parent().unwrap().join("verification/lean");
    let lake = std::env::var_os("LK_LAKE").map_or_else(
        || PathBuf::from(std::env::var_os("HOME").unwrap()).join(".elan/bin/lake"),
        PathBuf::from,
    );
    // Build output stays on the terminal. The running executable reserves
    // stdout for the verdict corresponding to each input line.
    let status = Command::new(&lake)
        .args(["build", "attest_exec"])
        .current_dir(&lean)
        .status()
        .expect("start Lean build");
    assert!(status.success(), "build attest_exec: {status}");
    let mut child = Command::new(&lake)
        .args(["exe", "attest_exec"])
        .current_dir(&lean)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("start attest_exec");
    let mut input = BufWriter::new(child.stdin.take().unwrap());
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut rows = 0usize;
    replay(count, |fixture, case, expected| {
        writeln!(input, "{}", json_case(fixture, case)).expect("write proof to Lean");
        input.flush().expect("flush proof to Lean");
        let mut line = String::new();
        assert_ne!(
            output.read_line(&mut line).expect("read Lean verdict"),
            0,
            "missing Lean verdict at row {rows}"
        );
        let received = match line.trim() {
            "true" => true,
            "false" => false,
            other => panic!("invalid Lean verdict at row {rows}: {other:?}"),
        };
        assert_eq!(received, expected, "Rust/Lean disagreement at row {rows}");
        rows += 1;
    });
    drop(input);
    let mut trailing = String::new();
    assert_eq!(
        output.read_line(&mut trailing).unwrap(),
        0,
        "extra Lean verdict: {trailing}"
    );
    assert!(child.wait().expect("wait for attest_exec").success());
    println!(
        "differential: {count} mutants, {} honest proofs, 0 disagreements",
        rows - count
    );
}

fn smoke() {
    replay(54, |_, _, _| {});
    println!("differential: Rust corpus smoke passed");
}

fn main() {
    let args: Vec<_> = std::env::args()
        .skip(1)
        .filter(|arg| arg != "--quiet" && !arg.starts_with("--test-threads="))
        .collect();
    let started = std::time::Instant::now();
    match args.as_slice() {
        [] => smoke(),
        [flag, count] if flag == "--mutants" => {
            let count = count
                .parse()
                .expect("--mutants requires a nonnegative integer");
            compare_with_lean(count);
        }
        [filter] if !filter.starts_with('-') => {
            if !"differential".contains(filter) {
                return;
            }
            smoke();
        }
        _ => panic!("usage: differential [--mutants COUNT]"),
    }
    println!("test differential ... ok");
    println!(
        "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in {:.2}s",
        started.elapsed().as_secs_f64(),
    );
}
