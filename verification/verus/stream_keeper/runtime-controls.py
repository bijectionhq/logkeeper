#!/usr/bin/env python3
"""Run isolated Rust mutations against the keeper's I/O tests."""

import argparse
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[3]
GUARD = Path.home() / "code/codesign-agents/guarded-cargo.py"
KEEPER_TEST = "stream::keeper::tests::"
TLS_TEST = "stream::transport::tests::loopback_mtls_checks_certificate_authority_uri_and_route"

# name, source, existing text, substituted text, exact test, expected panic text
CONTROLS = [
    (
        "ignore-staged-prefix-charge", "keeper/state.rs",
        "range_charge(&staging.records, staging.from, first, end),",
        "0,",
        KEEPER_TEST + "sync_charges_only_the_retained_and_staged_prefixes_it_keeps",
        "quota includes the staged prefix",
    ),
    (
        "reject-sync-at-skipped-floor", "keeper/rules.rs",
        "if *from > Lsn(image_tail.0 + 1) && *from != floor {",
        "if *from > Lsn(image_tail.0 + 1) {",
        KEEPER_TEST + "complete_sync_can_skip_past_an_empty_keeper",
        "the skipped prefix is absent from the request and local history",
    ),
    (
        "one-sync-per-request", "keeper/mod.rs",
        "            let identity = work.seal_identity().cloned();",
        "            self.wal.write_round(&buffer).await?;\n            buffer = Round::default();\n"
        "            let identity = work.seal_identity().cloned();",
        KEEPER_TEST + "group_commit_covers_multiple_streams_in_one_sync", "two streams must share one covering sync",
    ),
    (
        "ignore-failed-sync", "keeper/mod.rs",
        "        self.wal.write_round(&buffer).await?;\n        for &id in &changed {",
        "        let covering_sync = self.wal.write_round(&buffer).await;\n        for &id in &changed {",
        KEEPER_TEST + "sync_failure_publishes_neither_the_ack_nor_a_read_of_staged_data",
        "reply escaped a failed sync",
    ),
    (
        "uncapped-stream", "keeper/mod.rs",
        "self.limits.round_bytes_per_stream - *charge",
        "codec::MAX_FRAME_BYTES",
        KEEPER_TEST + "round_cap_is_enforced_even_for_a_record_larger_than_the_cap", "a stream exceeded its byte cap",
    ),
    (
        "stop-at-first-trimmed", "writer/read.rs",
        "            Err(error @ JournalError::Deleted) => return Err(error),",
        "            Err(error @ (JournalError::Deleted | JournalError::Trimmed { .. })) => return Err(error),",
        "stream::writer::tests::single_keeper_read_serves_committed_records_below_a_remote_floor",
        "a reachable keeper still retains the committed record",
    ),
    (
        "skip-read-wait", "keeper/mod.rs",
        "(wait && max != 0 && from > through)", "(wait && false && max != 0 && from > through)",
        KEEPER_TEST + "read_waits_for_commit_and_times_out_at_the_end", "read completed before commit",
    ),
    (
        "skip-read-wakeup", "keeper/mod.rs",
        "self.streams[&id].changed.send_replace(());", "let _ = id;",
        KEEPER_TEST + "read_waits_for_commit_and_times_out_at_the_end", "read did not recheck after commit",
    ),
    (
        "shorten-read-wait", "keeper/mod.rs",
        "let deadline = tokio::time::Instant::now() + wait;",
        "let deadline = tokio::time::Instant::now() + wait.min(Duration::from_millis(1));",
        KEEPER_TEST + "read_waits_for_commit_and_times_out_at_the_end", "read resampled before deadline",
    ),
    (
        "ignore-authenticated-identity", "keeper/rules.rs",
        ".is_some_and(|(current, owner, _)| *current == epoch && owner == identity)",
        ".is_some_and(|(current, ..)| *current == epoch)",
        KEEPER_TEST + "append_requires_current_sync_next_position_or_an_identical_retry",
        "keeper admitted an append from a different identity",
    ),
    (
        "drop-wal-identity", "keeper/wal.rs",
        "Ok(Some(Identity::from(uri)))",
        'Ok(Some(Identity::from("urn:logkeeper:client:wrong")))',
        KEEPER_TEST + "replacement_ensemble_survives_wal_recovery",
        "replay must preserve the authenticated certificate identity",
    ),
    (
        "drop-wal-replacement", "keeper/wal.rs",
        "        states\n            .entry(id)",
        "        if matches!(request, Request::Replace { .. }) { continue; }\n        states\n            .entry(id)",
        KEEPER_TEST + "replacement_ensemble_survives_wal_recovery",
        "replay must preserve the new ensemble",
    ),
    (
        "ignore-wal-crc", "keeper/wal.rs",
        "if wal_bytes::decode_frame(&frame, max).is_none() {\n        return Ok(damaged_stream(",
        "if wal_bytes::decode_frame(&frame, max).is_none() && false {\n        return Ok(damaged_stream(",
        KEEPER_TEST + "recovery_cuts_interleaved_torn_tail_and_keeps_the_other_stream", "torn record was replayed",
    ),
    (
        "cut-middle-segment", "keeper/wal.rs", "if !tail {", "if !tail && false {",
        KEEPER_TEST + "recovery_refuses_damage_before_the_last_segment", "middle segment damage was accepted",
    ),
    (
        "replay-covered-wal", "keeper/wal.rs",
        "for (expected, (&seq, segment)) in (first..).zip(paths.range(first..)) {",
        "let first = *paths.first_key_value().unwrap().0;\n"
        "        for (expected, (&seq, segment)) in (first..).zip(paths.range(first..)) {",
        KEEPER_TEST + "checkpoint_boundary_controls_wal_replay", "covered WAL was applied again",
    ),
    (
        "ignore-extent-crc", "keeper/state.rs",
        "if !check_extent(*crc, &bytes) {",
        "if !check_extent(*crc, &bytes) && false {",
        KEEPER_TEST + "corrupt_extent_cannot_supply_a_read", "called `Result::unwrap_err()` on an `Ok` value",
    ),
    (
        "change-packed-bytes", "keeper/checkpoint.rs",
        ".write_all(&payload)?;",
        ".write_all(&if self.rewrite { bytes::Bytes::from(payload.repeat(2)) } else { payload.clone() })?;",
        KEEPER_TEST + "checkpoint_pack_writes_and_reopens_exact_extents",
        "pack write changed the payload bytes",
    ),
    (
        "accept-trailing-index-bytes", "keeper/checkpoint.rs",
        "if remaining != 0 {", "if remaining != 0 && false {",
        KEEPER_TEST + "checkpoint_index_requires_every_byte",
        "index opened with trailing bytes",
    ),
    (
        "per-stream-checkpoint-sync", "keeper/checkpoint.rs",
        "                file.write_all(&stream.body)?;",
        "                file.write_all(&stream.body)?;\n                sync_file(file.get_ref())?;",
        KEEPER_TEST + "rotation_sync_count_is_independent_of_dirty_streams",
        "rotation sync count depends on dirty stream count",
    ),
    (
        "delete-without-compaction", "keeper/wal.rs",
        "        let rewrite = delete\n            || index.compaction_due()\n"
        "            || dirty.iter().any(|id| states[id].deleted);",
        "        let _ = delete;\n        let rewrite = index.compaction_due();",
        KEEPER_TEST + "delete_rotates_and_removes_only_its_payloads", "deleted stream kept a shared pack",
    ),
    (
        "early-delete-ack", "keeper/mod.rs",
        "            let erased = (state.deleted && !deleted).then_some(id);",
        "            let erased = None;",
        KEEPER_TEST + "delete_joins_its_compaction_without_blocking_other_rounds",
        "delete replied before the tombstone and erasure checkpoint",
    ),
    (
        "inline-delete-compaction", "keeper/mod.rs",
        "                .start_rotation(&self.streams, !self.deletions.is_empty())?;",
        "                .start_rotation(&self.streams, !self.deletions.is_empty())?;\n"
        "            self.wal.finish_rotation()?;",
        KEEPER_TEST + "delete_joins_its_compaction_without_blocking_other_rounds",
        "delete blocked the keeper round thread on compaction",
    ),
    (
        "retire-wal-before-index", "keeper/wal.rs",
        "    index.write(&root, next, snapshots, rewrite)?;\n"
        "    #[cfg(feature = \"testing\")]\n"
        "    if let Some(io) = &effects {\n"
        "        io.wait(\"checkpoint.retire\").await?;\n"
        "    }\n"
        "    retire_segments(&segment_dir, next)?;",
        "    retire_segments(&segment_dir, next)?;\n"
        "    index.write(&root, next, snapshots, rewrite)?;",
        KEEPER_TEST + "failed_index_publication_leaves_covered_wal_for_recovery",
        "covered WAL was retired before index publication",
    ),
    (
        "inline-startup-compaction", "keeper/wal.rs",
        "        Ok((wal, states))",
        "        #[cfg(test)]\n        if wal.bootstrap { wal.rotate(&states)?; }\n        Ok((wal, states))",
        KEEPER_TEST + "replay_and_new_rounds_do_not_wait_for_startup_compaction",
        "startup checkpoint ran synchronously",
    ),
    (
        "uncapped-segment", "keeper/wal.rs",
        "let limit = self.segment_bytes;",
        "let limit = self.segment_bytes + SEGMENT_BYTES;",
        KEEPER_TEST + "segment_rollover_caps_files_and_keeps_interleaved_fragments",
        "segment exceeded its byte cap",
    ),
    (
        "discard-continuation", "keeper/wal.rs",
        "if flags == CONTINUED {\n            if at_start {\n                continue;",
        "if flags == CONTINUED {\n            if at_start {\n                fragments.clear();\n                continue;",
        KEEPER_TEST + "segment_rollover_caps_files_and_keeps_interleaved_fragments",
        "cross-segment fragment was lost",
    ),
    (
        "ignore-unpublished-pack", "keeper/checkpoint.rs",
        "        if !self.references(next) {", "        if false && !self.references(next) {",
        KEEPER_TEST + "startup_reuses_a_checkpoint_boundary_with_an_unpublished_pack",
        "orphan pack blocked recovery",
    ),
    (
        "reset-replay-charge", "keeper/wal.rs",
        "            uncheckpointed,", "            uncheckpointed: 0,",
        KEEPER_TEST + "startup_reuses_a_checkpoint_boundary_with_an_unpublished_pack",
        "reopen lost the WAL suffix charge",
    ),
    (
        "early-recovered-delete-ack", "keeper/mod.rs",
        "self.recovering || self.rotating_deletions.contains_key(&id)",
        "self.rotating_deletions.contains_key(&id)",
        KEEPER_TEST + "recovered_delete_retry_waits_for_obsolete_pack_cleanup",
        "recovered delete replied before durable cleanup",
    ),
    (
        "admit-mutations-during-wal-backlog", "keeper/mod.rs",
        "Decision::Persist if backlogged =>", "Decision::Persist if backlogged && false =>",
        KEEPER_TEST + "wal_backlog_keeps_observations_running_without_growing_replay",
        "the keeper admitted a new mutation above the recovery bound",
    ),
    (
        "keep-mixed-packs", "keeper/wal.rs",
        "            || index.compaction_due()",
        "            || (false && index.compaction_due())",
        KEEPER_TEST + "rotation_reclaims_mixed_packs_with_excess_discarded_bytes",
        "excess discarded bytes still pin the mixed pack",
    ),
    (
        "publish-before-choice", "writer/append.rs",
        "head: Lsn(append_head(self.head.0, last.0)),", "head: last,",
        "stream::writer::tests::publishing_on_first_accept_would_expose_a_history_takeover_can_discard",
        "single-keeper read exposed an unchosen record",
    ),
    (
        "reopen-as-another-keeper", "keeper/wal.rs",
        "id == keeper.0.to_be_bytes() && !paths.is_empty()", "id.len() == 16 && !paths.is_empty()",
        KEEPER_TEST + "existing_keeper_directory_rejects_identity_change_and_missing_wal", "assertion failed",
    ),
    (
        "bypass-seal-policy", "keeper/rules.rs", "if !view.seal_allowed {", "if !view.seal_allowed && false {",
        KEEPER_TEST + "nomination_policy_can_refuse_a_seal", "right: Refused(Unauthorized)",
    ),
    (
        "single-survivor", "keeper/sweep.rs",
        "let (left, right) = tokio::join!(\n"
        "            self.seal(transport, first, next),\n"
        "            self.seal(transport, second, next)\n"
        "        );",
        "let (left, right) = tokio::join!(\n"
        "            self.seal(transport, first, next),\n"
        "            self.seal(transport, second, next)\n"
        "        );\n"
        "        let (second, right) = match (&left, right) {\n"
        "            (Ok(left), Err(_)) => (first, Ok(left.clone())),\n"
        "            (_, right) => (second, right),\n"
        "        };",
        KEEPER_TEST + "sweeper_uses_two_survivors_and_activates_the_trimmed_learner",
        "matches!(outcome, Err(SweepError::Transport",
    ),
    (
        "sync-activates-learner", "keeper/state.rs",
        "self.view.synced = Some(epoch);", "self.view.synced = Some(epoch);\n                    self.view.learner = false;",
        KEEPER_TEST + "replacement_fences_stale_routes_and_resumes_a_split_install", "sync alone activated a replacement",
    ),
    (
        "stale-seal", "keeper/rules.rs",
        "if *ensemble != state.ensemble {\n                    return wrong_ensemble(state);\n                }\n                if let Some(links)",
        "if *ensemble != state.ensemble && false {\n                    return wrong_ensemble(state);\n                }\n                if let Some(links)",
        KEEPER_TEST + "replacement_fences_stale_routes_and_resumes_a_split_install", "stale route gained a promise",
    ),
    (
        "stale-delete", "keeper/rules.rs",
        "if *ensemble != state.ensemble {\n                    return wrong_ensemble(state);\n                }\n            }",
        "if *ensemble != state.ensemble && false {\n                    return wrong_ensemble(state);\n                }\n            }",
        KEEPER_TEST + "replacement_fences_stale_routes_and_resumes_a_split_install", "stale route gained a tombstone",
    ),
    (
        "writes-by-reader", "transport.rs", "_ => self.can_write,", "_ => self.can_write || self.can_read,",
        TLS_TEST, "reader reached a writer verb",
    ),
    (
        "bypass-client-uri", "transport.rs", "|| (!can_read && !can_write)", "|| (!can_read && !can_write && false)",
        TLS_TEST, "accepted unauthorized URI",
    ),
    (
        "bypass-keeper-uri", "transport/mux.rs",
        "Ok(Ok((peer, _))) if peer != keeper =>",
        "Ok(Ok((peer, _))) if peer != keeper && false =>",
        TLS_TEST, "keeper URI does not match route",
    ),
]


def run(control, source, evidence):
    name, relative, old, new, test, assertion = control
    path = source / "src/stream" / relative
    original = path.read_bytes()
    old = old.encode()
    if original.count(old) != 1:
        raise ValueError(f"{path}: expected one mutation site for {name}")
    mutated = original.replace(old, new.encode(), 1)
    if name == "ignore-failed-sync":
        old_return = b"                let _ = pending.done.send(pending.response);\n            }\n        }\n        Ok(())"
        if mutated.count(old_return) != 1:
            raise ValueError(f"{path}: expected one return site for {name}")
        mutated = mutated.replace(
            old_return,
            b"                let _ = pending.done.send(pending.response);\n            }\n        }\n        covering_sync",
            1,
        )
    try:
        path.write_bytes(mutated)
        command = [
            str(GUARD), "logkeeper", "test", "--manifest-path", str(source / "Cargo.toml"),
            "--target-dir", str(source / "target"), "--config", "profile.test.debug=0",
            "--lib", "--all-features", test, "--", "--exact",
        ]
        result = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, check=False)
    finally:
        path.write_bytes(original)
    (evidence / f"{name}.log").write_text(result.stdout)
    if result.returncode == 0 or f"test {test} ... FAILED" not in result.stdout or assertion not in result.stdout:
        raise ValueError(f"{name}: did not fail at the expected check, see {evidence}")
    print(f"{name}: failed at {test}", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("controls", nargs="*")
    args = parser.parse_args()
    selected = set(args.controls) or {control[0] for control in CONTROLS}
    if unknown := selected - {control[0] for control in CONTROLS}:
        parser.error(f"unknown controls: {', '.join(sorted(unknown))}")
    if subprocess.run(["git", "diff", "--quiet", "HEAD", "--", "src/stream"], cwd=ROOT).returncode:
        parser.error("commit the keeper source before running the controls")
    results = ROOT / "verification/verus/.results"
    results.mkdir(exist_ok=True)
    evidence = Path(tempfile.mkdtemp(prefix="keeper-runtime-", dir=results))
    print(f"Evidence: {evidence}", flush=True)
    # A guarded Cargo invocation serializes builds. Keep the mutations outside
    # the production source tree so a normal build can never compile a control.
    with tempfile.TemporaryDirectory(prefix="source-", dir=evidence) as scratch:
        source = Path(scratch)
        for name in ("Cargo.toml", "Cargo.lock"):
            shutil.copyfile(ROOT / name, source / name)
        for name in ("contract", "src"):
            shutil.copytree(ROOT / name, source / name)
        for control in CONTROLS:
            if control[0] in selected:
                run(control, source, evidence)


if __name__ == "__main__":
    main()
