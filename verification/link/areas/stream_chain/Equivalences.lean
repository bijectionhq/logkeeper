import Logkeeper.Generated.Verus
import Logkeeper.Generated.Areas.stream_chain.Reference

set_option warningAsError true
set_option autoImplicit false

namespace Logkeeper.Generated.stream_chain

open Logkeeper.Attest Logkeeper.Kernel

variable {Payload Digest : Type}

private theorem statement_eq {left right : Committed Digest}
    (stream : left.stream = right.stream) (size : left.size = right.size)
    (root : left.root = right.root) (link : left.link = right.link)
    (digest : left.digest = right.digest) : left = right := by
  cases left
  cases right
  simp_all

theorem link_true_of [DecidableEq Digest] (hash : Hashing Digest) (history : History Payload Digest)
    (view : List (Entry Payload)) (positioned : Positioned view) (stmt : Committed Digest) :
    true_of stmt.size stmt.link (records view).length (links view).length
      (decide (CutOK ((links view).map Link.at) stmt.size stmt.link))
      (decide (stmt.stream = history.stream.id))
      (decide (stmt.root = rootAt hash history view stmt.size))
      (decide (stmt.digest = chainDigest hash history.stream ((links view).take stmt.link))) ↔
    TrueOf hash history view stmt := by
  simp only [true_of, decide_eq_true_eq, and_assoc]
  constructor
  · rintro ⟨headBound, linkBound, hcut, hstream, hroot, hdigest⟩
    let front := view.take (stmt.size + stmt.link)
    obtain ⟨hs, hl⟩ := (kernel_cut_iff positioned headBound linkBound).mp hcut
    change (records front).length = stmt.size at hs
    change (links front).length = stmt.link at hl
    have isFront : front <+: view := List.take_prefix ..
    have recs : records front = (records view).take stmt.size := by
      simpa only [hs] using List.prefix_iff_eq_take.mp (records_prefix isFront)
    have chain : links front = (links view).take stmt.link := by
      simpa only [hl] using List.prefix_iff_eq_take.mp (links_prefix isFront)
    refine ⟨front, isFront, statement_eq hstream hs.symm ?_ hl.symm ?_⟩
    · simpa only [statementAt, recs, rootAt] using hroot
    · simpa only [statementAt, chain] using hdigest
  · rintro ⟨front, isFront, rfl⟩
    have recs := List.prefix_iff_eq_take.mp (records_prefix isFront)
    have chain := List.prefix_iff_eq_take.mp (links_prefix isFront)
    have take_eq : view.take ((records front).length + (links front).length) = front := by
      rw [count_entries]
      exact (List.prefix_iff_eq_take.mp isFront).symm
    have headBound := (records_prefix isFront).length_le
    have linkBound := (links_prefix isFront).length_le
    refine ⟨headBound, linkBound, (kernel_cut_iff positioned headBound linkBound).mpr ?_, rfl, ?_, ?_⟩
    · simp [cutWitness, take_eq]
    · simpa only [statementAt, rootAt] using
        congrArg (fun entries => Merkle.mth hash.records (entries.map history.leaf)) recs
    · simp only [statementAt, ← chain]

theorem link_may_destroy_key (newest referenced certified : Bool) :
    may_destroy_key newest referenced certified ↔
      mayDestroyKey newest referenced (publishedCertificateEvidence certified) = true := by
  cases newest <;> cases referenced <;> cases certified <;>
    simp [may_destroy_key, mayDestroyKey, publishedCertificateEvidence]

end Logkeeper.Generated.stream_chain
