//! A portable record of the independently observed reduced keeper core.

use journal_history::{Anchor, Consistency, Cut, Inclusion};

use super::*;

pub(super) const POSITIONS: [(Lsn, &str); 3] = [
    (Lsn(2), "checkpoint"),
    (Lsn(3), "protected_receipt"),
    (Lsn(4), "retained_tail"),
];

#[derive(Clone, Debug, Eq, PartialEq)]
struct Holder {
    keeper: KeeperId,
    bytes: Bytes,
}

/// The exact bytes served at each protected position and credited only to an
/// independently reachable original voter.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Core {
    eligible: [KeeperId; 2],
    holders: [Vec<Holder>; 3],
}

impl Core {
    pub(super) async fn observe(
        transport: &dyn Transport,
        cut: &Cut,
        anchor: &Anchor,
        eligible: [KeeperId; 2],
        proofs: &[Inclusion],
    ) -> Self {
        let authority = cut.verified(anchor).unwrap();
        let head = cut.head.statement.head().unwrap();
        let governing = authority.at(head.link).unwrap().ensemble;
        assert_ne!(eligible[0], eligible[1]);
        let mut holders: [Vec<Holder>; 3] = std::array::from_fn(|_| Vec::new());
        for keeper in eligible {
            assert!(governing.iter().any(|member| member.keeper == keeper));
            let stream = cut.stream();
            assert!(
                matches!(transport.call(keeper, Request::Check { stream, epoch: Epoch(0) }).await,
                Ok(Reply::Checked(view)) if view.head == cut.end() && view.floor == POSITIONS[0].0)
            );
            let damages = transport
                .call(
                    keeper,
                    Request::Damaged {
                        cursor: StreamId(0),
                        max: DAMAGED_MAX,
                    },
                )
                .await
                .unwrap();
            let Reply::Damaged { streams } = damages else {
                panic!("expected a scrub inventory")
            };
            let damaged = streams
                .into_iter()
                .find_map(|(id, at)| (id == stream).then_some(at))
                .unwrap_or_default();
            for (index, ((at, _), proof)) in POSITIONS.iter().zip(proofs).enumerate() {
                assert!(proof.cut.same_prefix(cut));
                let expected = proof.verify(anchor).unwrap();
                assert_eq!(expected.at, *at);
                match transport.call(keeper, read_request(stream, *at)).await {
                    Ok(Reply::Records { records, .. }) if records.len() == 1 => {
                        let (position, bytes) = records.into_iter().next().unwrap();
                        assert_eq!(position, *at);
                        assert!(!damaged.contains(at));
                        assert_eq!(
                            expected.payload_sha256,
                            <[u8; 32]>::from(Sha256::digest(&bytes))
                        );
                        holders[index].push(Holder { keeper, bytes });
                    }
                    otherwise => assert!(
                        damaged.contains(at),
                        "unclassified holder {keeper:?}/{at:?}: {otherwise:?}"
                    ),
                }
            }
        }
        Self { eligible, holders }
    }

    pub(super) fn missing(&self) -> Vec<Lsn> {
        POSITIONS
            .iter()
            .zip(&self.holders)
            .filter_map(|((at, _), holders)| holders.is_empty().then_some(*at))
            .collect()
    }
}

pub(super) struct Case {
    pub core: Core,
    pub cut: Cut,
    pub anchor: Anchor,
    pub original: Vec<Inclusion>,
    pub recovered: Vec<Inclusion>,
    pub advance: Option<Consistency>,
    pub restored_records: usize,
    pub refusal_code: Option<&'static str>,
}

fn artifact_id(stream: StreamId, at: Lsn) -> String {
    format!("journal:{:032x}:{}", stream.0, at.0)
}

fn keeper_id(keeper: KeeperId) -> String {
    format!("{:032x}", keeper.0)
}

fn hex(digest: [u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Compare actual witness inventories before writing them. The second fixture
/// changes one readable premise, preserving every unrelated authenticated byte.
pub(super) fn finish_pair(recovered: Case, refused: Case, root: Option<&std::path::Path>) {
    assert!(recovered.cut.same_prefix(&refused.cut));
    assert_eq!(recovered.anchor, refused.anchor);
    let mut missing_receipt = recovered.core.clone();
    assert_eq!(missing_receipt.holders[1].len(), 1);
    missing_receipt.holders[1].clear();
    assert_eq!(missing_receipt, refused.core);
    for (before, after) in recovered.original.iter().zip(&refused.original) {
        assert_eq!(
            before.verify(&recovered.anchor).unwrap(),
            after.verify(&refused.anchor).unwrap()
        );
    }
    assert_eq!(recovered.refusal_code, None);
    assert!(refused.refusal_code.is_some());
    assert_eq!(refused.core.missing(), [Lsn(3)]);
    let Some(root) = root else { return };
    fs::create_dir_all(root).unwrap();
    fs::create_dir(root.join("proofs")).unwrap();
    fs::create_dir(root.join("holders")).unwrap();
    let mut anchor = Vec::new();
    recovered.anchor.write_to(&mut anchor).unwrap();
    fs::write(root.join("anchor.bin"), anchor).unwrap();
    let stream = recovered.cut.stream();
    let chain = recovered.cut.verified(&recovered.anchor).unwrap();
    let head = recovered.cut.head.statement.head().unwrap();
    let mut ensemble = chain
        .at(head.link)
        .unwrap()
        .ensemble
        .map(|member| keeper_id(member.keeper));
    ensemble.sort_unstable();
    let observations = [
        archive(root, &recovered, "reduced_core", "recovered"),
        archive(root, &refused, "missing_prerequisite", "refused"),
    ];
    let bundle = json!({
        "schema_version": 1, "owner": "logkeeper", "seed": 0,
        "stream_id": format!("{:032x}", stream.0),
        "anchor": "anchor.bin", "quorum": journal_history::CERTIFICATE_SIGNERS,
        "cut": {"position": recovered.cut.end().0, "root_sha256": hex(recovered.cut.root()),
            "authority_link": head.link.0, "ensemble": ensemble},
        "observations": observations,
    });
    fs::write(
        root.join("record.json"),
        serde_json::to_vec_pretty(&bundle).unwrap(),
    )
    .unwrap();
}

fn archive(root: &std::path::Path, case: &Case, mode: &str, verdict: &str) -> Value {
    let stream = case.cut.stream();
    let protected: Vec<_> = POSITIONS.iter().zip(&case.original).enumerate().map(|(index, ((at, role), proof))| {
        let leaf = proof.verify(&case.anchor).unwrap();
        let before = format!("proofs/{mode}-{role}.proof");
        fs::write(root.join(&before), proof.bytes()).unwrap();
        let after = case.recovered.get(index).map(|proof| {
            let name = format!("proofs/{mode}-{role}-recovered.proof");
            fs::write(root.join(&name), proof.bytes()).unwrap();
            name
        });
        let holders: Vec<_> = case.core.holders[index].iter().map(|holder| {
            let keeper = keeper_id(holder.keeper);
            let bytes = format!("holders/{mode}-{keeper}-{role}.bin");
            fs::write(root.join(&bytes), &holder.bytes).unwrap();
            json!({"keeper": keeper, "bytes": bytes})
        }).collect();
        json!({"artifact_id": artifact_id(stream, *at), "role": role, "position": at.0,
            "epoch": leaf.writer_epoch.0, "proof": before, "recovered_proof": after,
            "leaf_sha256": hex(leaf.hash()), "payload_sha256": hex(leaf.payload_sha256), "holders": holders})
    }).collect();
    let mut milestones = vec![
        "certified_cut_verified",
        "eligible_routes_checked",
        "holder_payloads_authenticated",
    ];
    let mut result = json!({
        "mode": mode, "verdict": verdict,
        "eligible_keepers": case.core.eligible.map(keeper_id),
        "required": POSITIONS.map(|(at, _)| artifact_id(stream, at)),
        "missing": case.core.missing().into_iter().map(|at| artifact_id(stream, at)).collect::<Vec<_>>(),
        "protected": protected,
        "work": {"eligible_route_checks": case.core.eligible.len(), "scrub_inventory_checks": case.core.eligible.len(),
            "protected_position_reads": case.core.eligible.len() * POSITIONS.len(),
            "original_proofs": case.original.len(), "recovered_proofs": case.recovered.len(),
            "restored_records": case.restored_records},
    });
    if let Some(refusal) = case.refusal_code {
        result["refusal_code"] = json!(refusal);
        milestones.push("missing_receipt_refused");
    }
    if let Some(bridge) = &case.advance {
        let earlier = "proofs/reduced-core-append-earlier.cut";
        let later = "proofs/reduced-core-append-later.cut";
        fs::write(root.join(earlier), bridge.earlier.bytes()).unwrap();
        fs::write(root.join(later), bridge.later.bytes()).unwrap();
        result["append_consistency_proof"] = json!({
            "earlier_cut": earlier, "later_cut": later,
            "path": bridge.path.iter().copied().map(hex).collect::<Vec<_>>(),
        });
        milestones.extend(["original_cut_recovered", "new_append_bridged"]);
    }
    result["milestones"] = json!(milestones);
    result
}
