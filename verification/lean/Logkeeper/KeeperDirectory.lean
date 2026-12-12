import Std

/-!
W4d-keeper-directory and R128: `src/node.rs` (`HintDiscovery::locate`,
`KeeperDirectory::{new,refresh}`), `src/hints.rs`
(`MemberLookup::{new,keep_hint,learn,cached,hint}`, `node_hints`),
`net/src/transport/discovery.rs` (`StaticDiscovery::locate`),
`proto/src/hint.rs` (`addresses_encodable`),
`proto/src/directory/view_lease.rs` (`LeaseDirectory::endpoints`) and
`server/src/forwarding.rs` (`DirectoryDiscovery::locate`).

* Static discovery returns its configured candidate list, which can include
  host names. Hint discovery tries the live cache, the configured list, and
  then member lookup.
* A hint directory has one zone set (`MemberLookup::new` sorts and dedups the
  configured zones) and a positive per-zone budget (`NonZeroUsize`). Refresh
  and the member fallback read that same zone set and update the same
  `found` cache through `keep_hint`, which keeps the later expiration.
* `cached` and `hint` answer only with a live hint (`expires_at_ms > now`).
* Lease-backed discovery returns the complete endpoint set from the verified,
  unfenced presence of the admitted session.
* A warm refresh walks each hash point from the depth its leaf was last found
  at: one GET per configured hash point and zone.
-/

namespace Logkeeper.KeeperDirectory

/-- A parsed member endpoint. The codec supplies `canonicalText` from the
IPv6 address and port, with no scope ID. Parsing and rendering are premises
of this projection. -/
structure IPv6Endpoint where
  ip : BitVec 128
  port : UInt16
  canonicalText : String
  specified : ip ≠ 0
  unicast : ip.toNat / 2 ^ 120 ≠ 0xff
  unmapped : ip.toNat / 2 ^ 32 ≠ 0xffff
  nonzeroPort : port ≠ 0

/-- The wire order is strictly increasing by canonical endpoint text, which
also excludes duplicates. `MAX_HINT_ADDRESSES` bounds the complete set. -/
structure IPv6EndpointSet where
  endpoints : List IPv6Endpoint
  nonempty : endpoints ≠ []
  bounded : endpoints.length ≤ 16
  ordered : endpoints.Pairwise (fun a b => a.canonicalText < b.canonicalText)

def IPv6EndpointSet.texts (addresses : IPv6EndpointSet) : List String :=
  addresses.endpoints.map IPv6Endpoint.canonicalText

structure Hint where
  keeper : Nat
  zone : Nat
  endpoints : IPv6EndpointSet
  expires : Nat

/-- `KeeperHint::live`. -/
def Hint.live (h : Hint) (now : Nat) : Prop := now < h.expires

instance (h : Hint) (now : Nat) : Decidable (h.live now) :=
  inferInstanceAs (Decidable (now < h.expires))

/-- The `found` map of `MemberLookup`. -/
abbrev Cache := Nat → Option Hint

def update (c : Cache) (k : Nat) (v : Hint) : Cache := fun j => if j = k then some v else c j

theorem update_same (c : Cache) (k : Nat) (v : Hint) : update c k v k = some v := if_pos rfl

theorem update_other {c : Cache} {k j : Nat} (v : Hint) (ne : j ≠ k) : update c k v j = c j := if_neg ne

/-- `keep_hint`'s choice: the known hint survives only if it expires later. -/
def keep (known : Option Hint) (h : Hint) : Hint :=
  match known with
  | some old => if h.expires < old.expires then old else h
  | none => h

/-- `keep_hint`: store and return the chosen hint. Storing the known hint
again leaves the map as it was. -/
def remember (c : Cache) (h : Hint) : Cache := update c h.keeper (keep (c h.keeper) h)

theorem keep_ge_new (known : Option Hint) (h : Hint) : h.expires ≤ (keep known h).expires := by
  cases known with
  | none => exact Nat.le_refl _
  | some old =>
    show h.expires ≤ (if h.expires < old.expires then old else h).expires
    split
    · omega
    · exact Nat.le_refl _

theorem keep_ge_old (old h : Hint) : old.expires ≤ (keep (some old) h).expires := by
  show old.expires ≤ (if h.expires < old.expires then old else h).expires
  split
  · exact Nat.le_refl _
  · omega

theorem keep_is_input (known : Option Hint) (h : Hint) : keep known h = h ∨ known = some (keep known h) := by
  cases known with
  | none => exact Or.inl rfl
  | some old =>
    show (if h.expires < old.expires then old else h) = h ∨
      some old = some (if h.expires < old.expires then old else h)
    split
    · exact Or.inr rfl
    · exact Or.inl rfl

/-- Every cached hint is stored under its own keeper. -/
def CacheInv (c : Cache) : Prop := ∀ j s, c j = some s → s.keeper = j

theorem keep_keeper {c : Cache} (inv : CacheInv c) (h : Hint) : (keep (c h.keeper) h).keeper = h.keeper := by
  rcases keep_is_input (c h.keeper) h with same | stored
  · rw [same]
  · exact inv h.keeper _ stored

theorem remember_inv {c : Cache} (inv : CacheInv c) (h : Hint) : CacheInv (remember c h) := by
  intro j s stored
  unfold remember at stored
  by_cases e : j = h.keeper
  · subst e
    rw [update_same] at stored
    cases stored
    exact keep_keeper inv h
  · rw [update_other _ e] at stored
    exact inv j s stored

/-! ## Expiration is monotone in the shared cache -/

def expiryAt (c : Cache) (k : Nat) : Nat := ((c k).map Hint.expires).getD 0

/-- `keep_hint` never shortens a keeper's cached expiration. -/
theorem remember_monotone (c : Cache) (h : Hint) (j : Nat) : expiryAt c j ≤ expiryAt (remember c h) j := by
  unfold remember
  by_cases e : j = h.keeper
  · subst e
    unfold expiryAt
    rw [update_same]
    cases known : c h.keeper with
    | none => exact Nat.zero_le _
    | some old => exact keep_ge_old old h
  · unfold expiryAt
    simp only [update_other _ e]
    exact Nat.le_refl _

/-- ... and the remembered keeper's expiration is at least the new hint's. -/
theorem remember_reaches_new (c : Cache) (h : Hint) : h.expires ≤ expiryAt (remember c h) h.keeper := by
  unfold remember expiryAt
  rw [update_same]
  exact keep_ge_new (c h.keeper) h

/-- `learn`: the live hints a refresh read, through `keep_hint`. -/
def learn (c : Cache) (hints : List Hint) : Cache := hints.foldl remember c

theorem learn_monotone (hints : List Hint) : ∀ (c : Cache) (j : Nat), expiryAt c j ≤ expiryAt (learn c hints) j := by
  induction hints with
  | nil => intro c j; exact Nat.le_refl _
  | cons h rest ih =>
    intro c j
    exact Nat.le_trans (remember_monotone c h j) (ih (remember c h) j)

theorem learn_inv (hints : List Hint) : ∀ (c : Cache), CacheInv c → CacheInv (learn c hints) := by
  induction hints with
  | nil => intro c inv; exact inv
  | cons h rest ih => intro c inv; exact ih (remember c h) (remember_inv inv h)

/-! ## Answers are live -/

/-- `MemberLookup::cached`. -/
def cached (c : Cache) (k now : Nat) : Option Hint :=
  match c k with
  | some h => if h.live now then some h else none
  | none => none

theorem cached_is_live {c : Cache} (inv : CacheInv c) {k now : Nat} {h : Hint}
    (answer : cached c k now = some h) : h.live now ∧ h.keeper = k := by
  unfold cached at answer
  cases stored : c k with
  | none => rw [stored] at answer; cases answer
  | some s =>
    rw [stored] at answer
    simp only at answer
    split at answer
    next live =>
      cases answer
      exact ⟨live, inv k _ stored⟩
    next => cases answer

/-- `resolve_member` in one zone, filtered by `usable`; then `keep_hint`. -/
def searchZones (c : Cache) (k now : Nat) (resolve : Nat → Option Hint) : List Nat → Cache × Option Hint
  | [] => (c, none)
  | z :: zs =>
    match resolve z with
    | some h =>
      if h.keeper = k ∧ h.zone = z ∧ h.live now then (remember c h, some (keep (c h.keeper) h))
      else searchZones c k now resolve zs
    | none => searchZones c k now resolve zs

/-- `MemberLookup::hint`: a live cached hint answers; an expired one puts its
zone first among the configured zones. -/
def lookupHint (c : Cache) (zones : List Nat) (k now : Nat) (resolve : Nat → Option Hint) :
    Cache × Option Hint :=
  match c k with
  | some h =>
    if h.live now then (c, some h)
    else searchZones c k now resolve (h.zone :: zones.filter (· ≠ h.zone))
  | none => searchZones c k now resolve zones

theorem search_is_live {c : Cache} (inv : CacheInv c) {k now : Nat} {resolve : Nat → Option Hint} :
    ∀ (zones : List Nat) {c' : Cache} {r : Hint}, searchZones c k now resolve zones = (c', some r) →
      r.live now ∧ r.keeper = k ∧ CacheInv c' := by
  intro zones
  induction zones with
  | nil => intro c' r found; simp [searchZones] at found
  | cons z zs ih =>
    intro c' r found
    simp only [searchZones] at found
    cases hz : resolve z with
    | none =>
      rw [hz] at found
      exact ih found
    | some h =>
      rw [hz] at found
      simp only at found
      by_cases u : h.keeper = k ∧ h.zone = z ∧ h.live now
      · rw [if_pos u] at found
        simp only [Prod.mk.injEq, Option.some.injEq] at found
        obtain ⟨rfl, rfl⟩ := found
        refine ⟨Nat.lt_of_lt_of_le u.2.2 (keep_ge_new _ h), ?_, remember_inv inv h⟩
        rw [keep_keeper inv h]
        exact u.1
      · rw [if_neg u] at found
        exact ih found

/-- An expired observation never answers a lookup. -/
theorem lookup_is_live {c : Cache} (inv : CacheInv c) {zones : List Nat} {k now : Nat}
    {resolve : Nat → Option Hint} {c' : Cache} {r : Hint}
    (found : lookupHint c zones k now resolve = (c', some r)) :
    r.live now ∧ r.keeper = k ∧ CacheInv c' := by
  unfold lookupHint at found
  cases stored : c k with
  | none =>
    rw [stored] at found
    exact search_is_live inv zones found
  | some s =>
    rw [stored] at found
    simp only at found
    split at found
    next live =>
      simp only [Prod.mk.injEq, Option.some.injEq] at found
      obtain ⟨rfl, rfl⟩ := found
      exact ⟨live, inv k s stored, inv⟩
    next => exact search_is_live inv _ found

/-! ## Discovery sources -/

/-- A configured map from keeper to its ordered dial candidates. -/
abbrev ConfiguredEndpoints := List (Nat × List String)

/-- `StaticDiscovery::locate`: the configured map, no hint read. -/
def staticLocate (seed : ConfiguredEndpoints) (k : Nat) : Option (List String) := seed.lookup k

theorem static_asks_only_configured :
    ∀ {seed : ConfiguredEndpoints} {k : Nat} {xs : List String},
      staticLocate seed k = some xs → (k, xs) ∈ seed
  | [], _, _, found => by simp [staticLocate, List.lookup] at found
  | (key, value) :: rest, k, xs, found => by
    by_cases same : k = key
    · have hit : (k == key) = true := by simp [same]
      simp only [staticLocate, List.lookup, hit] at found
      cases found
      simp [same]
    · have miss : (k == key) = false := by simp [same]
      simp only [staticLocate, List.lookup, miss] at found
      exact List.mem_cons_of_mem _ (static_asks_only_configured found)

/-- The state a hint directory shares between refresh and the fallback. -/
structure Directory where
  zones : List Nat
  buckets : Nat
  seed : ConfiguredEndpoints
  found : Cache

/-- `KeeperDirectory::new`: at least one zone; `MemberLookup::new` dedups them. -/
def Directory.new (zones : List Nat) (buckets : Nat) (seed : ConfiguredEndpoints) : Option Directory :=
  if zones = [] then none else some ⟨zones.eraseDups, buckets, seed, fun _ => none⟩

theorem directory_budget_is_configured {zones : List Nat} {buckets : Nat} (positive : 0 < buckets)
    {seed : ConfiguredEndpoints} {d : Directory} (built : Directory.new zones buckets seed = some d) :
    d.buckets = buckets ∧ 0 < d.buckets ∧ zones ≠ [] := by
  simp only [Directory.new] at built
  split at built
  next => cases built
  next nonempty =>
    cases built
    exact ⟨rfl, positive, nonempty⟩

/-- `HintDiscovery::learn` after a refresh: the live hints read. -/
def Directory.learn (d : Directory) (now : Nat) (read : List Hint) : Directory :=
  { d with found := Logkeeper.KeeperDirectory.learn d.found (read.filter fun h => h.live now) }

/-- `HintDiscovery::locate`: live cached endpoints, configured candidates,
then member lookup over the same zones and cache. -/
def Directory.locate (d : Directory) (k now : Nat) (resolve : Nat → Option Hint) :
    Directory × Option (List String) :=
  match cached d.found k now with
  | some h => (d, some h.endpoints.texts)
  | none =>
    match staticLocate d.seed k with
    | some xs => (d, some xs)
    | none =>
      let (found, answer) := lookupHint d.found d.zones k now resolve
      ({ d with found := found }, answer.map fun h => h.endpoints.texts)

theorem locate_cached_endpoints {d : Directory} {k now : Nat} {resolve : Nat → Option Hint}
    {h : Hint} (live : cached d.found k now = some h) :
    d.locate k now resolve = (d, some h.endpoints.texts) := by
  simp [Directory.locate, live]

theorem locate_configured_endpoints {d : Directory} {k now : Nat} {resolve : Nat → Option Hint}
    {xs : List String} (uncached : cached d.found k now = none)
    (configured : staticLocate d.seed k = some xs) :
    d.locate k now resolve = (d, some xs) := by
  simp [Directory.locate, uncached, configured]

/-- `LeaseDirectory::endpoints` as used by `DirectoryDiscovery::locate`.
`verifiedSession` projects verification of the signed lease and presence
for the selected member, including the session and store generation checks.
The lease and the presence each have their own fence. -/
def authenticatedEndpoints (verifiedSession leaseUnfenced presenceUnfenced : Bool)
    (signed : IPv6EndpointSet) : Option (List String) :=
  if verifiedSession && leaseUnfenced && presenceUnfenced then some signed.texts else none

theorem authenticated_endpoints_exact {verifiedSession leaseUnfenced presenceUnfenced : Bool}
    {signed : IPv6EndpointSet} {xs : List String} :
    authenticatedEndpoints verifiedSession leaseUnfenced presenceUnfenced signed = some xs ↔
      verifiedSession = true ∧ leaseUnfenced = true ∧ presenceUnfenced = true ∧ signed.texts = xs := by
  cases verifiedSession <;> cases leaseUnfenced <;> cases presenceUnfenced <;>
    simp [authenticatedEndpoints]

theorem refresh_keeps_later_expiry (d : Directory) (now : Nat) (read : List Hint) (k : Nat) :
    expiryAt d.found k ≤ expiryAt (d.learn now read).found k :=
  learn_monotone _ d.found k

/-! ## Warm refresh reads -/

/-- GETs for the first `n` hash points of one zone, `cost i` for point `i`. -/
def pointReads (cost : Nat → Nat) : Nat → Nat
  | 0 => 0
  | n + 1 => pointReads cost n + cost n

/-- `node_hints`: every configured zone, `buckets` hash points each. -/
def refreshReads (cost : Nat → Nat → Nat) (buckets : Nat) : List Nat → Nat
  | [] => 0
  | z :: zs => pointReads (cost z) buckets + refreshReads cost buckets zs

theorem warm_points (cost : Nat → Nat) (warm : ∀ i, cost i = 1) : ∀ n, pointReads cost n = n := by
  intro n
  induction n with
  | zero => rfl
  | succ n ih => simp only [pointReads, ih, warm]

/-- A warm refresh (each walk starts at its leaf: one GET) reads one leaf per
configured hash point and zone. -/
theorem warm_refresh_reads (cost : Nat → Nat → Nat) (warm : ∀ z i, cost z i = 1) (buckets : Nat) :
    ∀ zones : List Nat, refreshReads cost buckets zones = zones.length * buckets := by
  intro zones
  induction zones with
  | nil => simp [refreshReads]
  | cons z zs ih =>
    simp only [refreshReads, ih, warm_points (cost z) (warm z), List.length_cons]
    rw [Nat.add_mul, Nat.one_mul, Nat.add_comm]

/-! ## Controls -/

/-- Mutation: let any later observation replace the cached one. -/
def overwrite (c : Cache) (h : Hint) : Cache := update c h.keeper h

def endpoint7 : IPv6Endpoint :=
  ⟨0xfd000000000000000000000000000007, 5448, "[fd00::7]:5448",
    by decide, by decide, by decide, by decide⟩

def endpoint8 : IPv6Endpoint :=
  ⟨0xfd000000000000000000000000000008, 5448, "[fd00::8]:5448",
    by decide, by decide, by decide, by decide⟩

def late : Hint :=
  ⟨1, 0, ⟨[endpoint7, endpoint8], by simp, by decide, by decide⟩, 100⟩

def early : Hint :=
  ⟨1, 0, ⟨[endpoint8], by simp, by decide, by simp⟩, 50⟩

theorem keeper_directory_controls :
    expiryAt (remember (remember (fun _ => none) late) early) 1 = 100 ∧
    expiryAt (overwrite (overwrite (fun _ => none) late) early) 1 = 50 ∧
    refreshReads (fun _ _ => 1) 1 [0] = 1 ∧ refreshReads (fun _ _ => 1) 3 [0] = 3 := by
  refine ⟨rfl, rfl, rfl, rfl⟩

theorem authenticated_endpoint_controls :
    authenticatedEndpoints true true true late.endpoints = some ["[fd00::7]:5448", "[fd00::8]:5448"] ∧
    authenticatedEndpoints false true true late.endpoints = none ∧
    authenticatedEndpoints true false true late.endpoints = none ∧
    authenticatedEndpoints true true false late.endpoints = none := by
  exact ⟨rfl, rfl, rfl, rfl⟩

end Logkeeper.KeeperDirectory
