import Std

namespace Logkeeper.Plain

/-- `next_power_of_two(size) / 2` for `size > 1`: the greatest power of two
strictly below the number of leaves. -/
def split (size : Nat) : Nat := 2 ^ (size - 1).log2

theorem split_bounds {size : Nat} (large : 1 < size) : 0 < split size ∧ split size < size := by
  have nonzero : size - 1 ≠ 0 := by omega
  have lower := Nat.log2_self_le nonzero
  exact ⟨Nat.pow_pos_iff.mpr (Or.inl (by decide)), by unfold split; omega⟩

theorem split_is_largest_power {size exponent : Nat} (large : 1 < size) (fits : 2^exponent < size) :
    2^exponent ≤ split size := by
  have nonzero : size - 1 ≠ 0 := by omega
  have power : 2^exponent ≤ size - 1 := by omega
  have exponentLe := (Nat.le_log2 nonzero).mpr power
  exact Nat.pow_le_pow_right (by decide) exponentLe

inductive HashInput (C D : Type) where
  | empty
  | leaf (position : Nat) (commitment : C)
  | node (left right : D)

/-- The symbolic SHA-256 input tags `plain-empty`, `plain-leaf` and
`plain-node` denote disjoint byte encodings. Leaves include the absolute LSN. -/
def merkle (hash : HashInput C D → D) (leaves : List D) : D :=
  match leaves with
  | [] => hash .empty
  | [leaf] => leaf
  | a :: b :: rest =>
    let list := a :: b :: rest
    let cut := split list.length
    hash (.node (merkle hash (list.take cut)) (merkle hash (list.drop cut)))
termination_by leaves.length
decreasing_by
  all_goals simp_wf
  · have bounds := split_bounds (size := (a :: b :: rest).length) (by simp)
    simpa only [List.length_take, Nat.min_eq_left (Nat.le_of_lt bounds.2)] using bounds.2
  · have bounds := split_bounds (size := (a :: b :: rest).length) (by simp)
    simp only [List.length_drop]
    omega

structure Input (M C : Type) where
  message : M
  commitment : C

structure Stored (B C : Type) where
  position : Nat
  bytes : B
  commitment : C

def encrypt (seal : Nat → M → B) : Nat → List (Input M C) → List (Stored B C)
  | _, [] => []
  | pos, input :: rest => ⟨pos, seal pos input.message, input.commitment⟩ :: encrypt seal (pos + 1) rest

def atPositions : Nat → List C → List (Nat × C)
  | _, [] => []
  | pos, c :: rest => (pos, c) :: atPositions (pos + 1) rest

theorem encrypted_commitments_match_input (seal : Nat → M → B) (pos : Nat) (records : List (Input M C)) :
    (encrypt seal pos records).map (fun record => (record.position, record.commitment)) =
      atPositions pos (records.map Input.commitment) := by
  induction records generalizing pos with
  | nil => rfl
  | cons input rest ih => simp [encrypt, atPositions, ih]

structure BatchEnd (D : Type) where
  last : Nat
  previousLast : Nat
  previous : D
  chain : D
  plainRoot : D

def BatchEnd.holds (endAt : BatchEnd D) (pos : Nat) : Prop := endAt.previousLast < pos ∧ pos ≤ endAt.last

def batchEnd (hash : HashInput C D → D) (step : D → B → D) (pos : Nat) (previous : D)
    (stored : List (Stored B C)) : BatchEnd D :=
  ⟨pos + stored.length - 1, pos - 1, previous,
    stored.foldl (fun digest record => step digest record.bytes) previous,
    merkle hash (stored.map (fun record => hash (.leaf record.position record.commitment)))⟩

theorem honest_append_signs_ordered_commitments (hash : HashInput C D → D) (step : D → B → D)
    (seal : Nat → M → B) (pos : Nat) (previous : D) (records : List (Input M C)) :
    let stored := encrypt seal pos records
    let batch := batchEnd hash step pos previous stored
    batch.previousLast = pos - 1 ∧ batch.last = pos + records.length - 1 ∧
    batch.previous = previous ∧
    batch.chain = stored.foldl (fun digest record => step digest record.bytes) previous ∧
    batch.plainRoot = merkle hash ((atPositions pos (records.map Input.commitment)).map
      (fun entry => hash (.leaf entry.1 entry.2))) := by
  have order := encrypted_commitments_match_input seal pos records
  have sameLength := congrArg List.length order
  have length : (encrypt seal pos records).length = records.length := by
    simp only [List.length_map] at sameLength
    have positionsLength (i : Nat) (cs : List C) : (atPositions i cs).length = cs.length := by
      induction cs generalizing i <;> simp [atPositions, *]
    simpa only [positionsLength, List.length_map] using sameLength
  have hashes := congrArg (List.map (fun entry : Nat × C => hash (.leaf entry.1 entry.2))) order
  simp only [List.map_map, Function.comp_apply] at hashes
  exact ⟨rfl, congrArg (fun n => pos + n - 1) length, rfl, rfl, congrArg (merkle hash) hashes⟩

def batchContext : String := "logkeeper/batch/v3".push (Char.ofNat 0)

def BatchEnd.signedToken (endAt : BatchEnd D) (key : W) (segment commit : Nat) :
    W × String × Nat × BatchEnd D × Nat := (key, batchContext, segment, endAt, commit)

/-- Beacon chooses the stored end, and only synthesizes an empty end when
the writer has no stored batch. Re-signing changes the commit field. -/
def beaconEnd (hash : HashInput C D → D) (last : Nat) (chain : D) (saved : Option (BatchEnd D)) : BatchEnd D :=
  saved.getD ⟨last, last, chain, chain, hash .empty⟩

theorem beacon_retains_signed_end (hash : HashInput C D → D) (last : Nat) (chain : D)
    (saved : BatchEnd D) (key : W) (segment commit : Nat) :
    (beaconEnd hash last chain (some saved)).signedToken key segment commit =
      (key, batchContext, segment, saved, commit) := rfl

theorem empty_beacon_has_empty_root_and_no_lsn (hash : HashInput C D → D) (last : Nat) (chain : D) :
    (beaconEnd hash last chain none).plainRoot = hash .empty ∧
      ∀ pos, ¬ (beaconEnd hash last chain none).holds pos := by
  exact ⟨rfl, fun _ h => (Nat.not_lt_of_ge h.2) h.1⟩

theorem empty_root_on_nonempty_batch_control (hash : HashInput C D → D)
    (collisionFree : ∀ a b, hash a = hash b → a = b) (pos : Nat) (commitment : C) :
    merkle hash [hash (.leaf pos commitment)] ≠ hash .empty := by
  intro wrong
  have conflict : HashInput.leaf pos commitment = HashInput.empty :=
    collisionFree _ _ (by simpa only [merkle] using wrong)
  cases conflict

theorem replacing_beacon_root_control (hash : HashInput C D → D) (last : Nat) (chain : D)
    (saved : BatchEnd D) (nonempty : saved.plainRoot ≠ hash .empty) :
    (beaconEnd hash last chain (some saved)).plainRoot ≠ hash .empty := nonempty

end Logkeeper.Plain
