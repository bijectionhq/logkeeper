# Mechanical correspondence between Verus and Lean

From the Logkeeper checkout root, run both verifiers.

```sh
python3 verification/verus/run.py --verus "$LK_TOOLS/verus"
python3 verification/link/run.py
```

The Verus runner checks the shipped functions and their production mutation
controls. The link runner checks the reference side of that evidence. It uses
the Lean package's pinned toolchain via `~/.elan/bin/lake`. Pass `--lake PATH`
to select another Lake executable or `--emit` to inspect the generated Lean
definitions.

## Vendor the runner

Pin `run.py`, `translate.py`, `mappings.py`, `Bridge.lean`, and `selftest.py`
at the same Logkeeper commit. Place the runner below `verification/` in
the consuming checkout and put its per-area registries beside it. Registry
source paths are relative to the checkout root.

```sh
python3 verification/rtdb/link/run.py \
  --package verification/rtdb \
  --namespace RTDB.Link \
  --root-import Std \
  --generators none
```

`--package` selects the Lake package. The runner builds a disposable sibling
copy so paths to relative Lake dependencies resolve as they do in the
original package. `--namespace` names the generated Lean module prefix. For
example, `RTDB.Link` generates `RTDB.Link.Verus` and expects the area theorems
under `RTDB.Link.<area>`. `--root-import` adds an import to the generated
bridge. Use direct model imports in the area proofs to isolate mutations.

`--generators PATH` optionally loads a trusted local Python adapter. Its
`generate(read)` function can return Lean definitions inside the selected
namespace and uses the supplied `read` function for checkout-relative input
files. An adapter may also export `IMPORTS` and `LINKS`. Each `LINKS` entry gives
a theorem and generated definition relative to `--namespace`, followed by the
fully qualified Lean reference. `AUXILIARY_CHECKS` uses the same format for
supporting theorems audited alongside the equivalences. `CONTROLS` can add
mutation entries by area. Without `--generators` (or with
`--generators none`) the registry holds translated specs only; the
Logkeeper adapter for the rev-3 WAL and Append projections was deleted with
that code in phase 2.

For host-specific representations, the adapter may provide `SHAPES` and
`ENUMS` using the stock mapping format. `AREA_SHAPES` and `AREA_ENUMS` map an
area name to overrides for that area. This lets a host keep its mappings with
its model and pin the shared engine byte for byte.

Run `python3 verification/link/run.py --selftest` to check the vendorable
toolchain in a standalone fixture. It uses a different module namespace,
custom bridge and generator imports, a relative Lake dependency, paired
mutations for both links, and a negative registry audit.
`--lake` also applies to the self-test.

## Coverage and maintenance

The runner discovers link registries under [areas](areas). An area owns its
manifest, proofs, mutations, and new inventory rows. The
[legacy inventory](inventory.md) records the existing harness coverage.

1. In `areas/<area>/specs.json`, map each repository-relative Rust path to
   the declarations to translate. Each function name maps to a fully qualified
   Lean reference or to `null` for a translation helper. The optional
   `types` object maps Rust paths to lists of source structs, enums, and type
   aliases required by those functions.
2. In `areas/<area>/Equivalences.lean`, import `Logkeeper.Generated.Verus` and
   prove `Logkeeper.Generated.<area>.link_<rust name>`. A manifest entry may
   use `{"reference": "…", "theorem": "link_…"}` when D.4 specifies a
   different theorem name. Additional Lean source files beside the proof are
   imported as `Logkeeper.Generated.Areas.<area>.<file stem>`.
   Import the reference modules used by the proofs directly so the Lean
   controls can rebuild those prerequisites in isolation.
3. Add a Rust-side and a Lean-side mutation per D.4 link to the area's
   `controls.json`. Add new declarations and their coverage to the area's
   `inventory.md` using the same four-column table as the legacy inventory.

Each linked spec requires an equivalence theorem whose statement mentions
the actual generated definition and the named reference definition. The
Lean kernel checks the theorem and the runner audits its transitive axioms
against `propext`, `Classical.choice`, and `Quot.sound`. It builds the
generated definitions and proofs in a temporary copy of the Lean package.
Unsupported syntax in a selected spec fails generation with its source
location. Record remaining projection gaps in the inventory.

## Representations

- Mathematical `int` and `nat` map to `Int` and `Nat`. An unsigned value
  carried as `Nat` comes from the interval `[0, 2^bits)`, including `u128`.
  The `usize` width for this harness is 64 bits. Finite unsigned casts retain
  truncation.
  [Verus cast semantics](https://verus-lang.github.io/verus/guide/reference-as.html)
- Signed `i64` values use `Int` and range from `-2^63` through `2^63 - 1`.
  The representation supports signed comparisons and promotion to
  mathematical `int`.
- Natural division by a positive literal uses Lean's natural division.
- Bytes use `UInt8`. A Rust array `[T; N]` is a Lean `Vector T N`. Its
  shallow `@` view takes the list of elements. Both `Seq<T>` and the shallow
  `Vec<T>` view use `List T`, including sequences of products from Rust
  tuples. `Map` is an option-valued function and `Set` and `ISet` are
  predicates. Indexing outside its specified domain has an opaque value.
- Structs emit as Lean structures and enum variants as inductive constructors.
  Match arms may destructure fields or tuple payloads. Translate each selected
  Rust spec in its area and prove any projection to the model's types in that
  area's equivalence. Predicates use `Prop` and stored flags use `Bool`.
- Select a bodyless `uninterp spec fn` as a helper to emit a Lean section
  variable. Each generated definition that uses it takes the operation as an
  explicit argument, including uses through translated helpers. This lets a
  link quantify over all leaf and parent operations.
- Additional representations and operations are defined in
  [mappings.py](mappings.py) and [Bridge.lean](Bridge.lean). Match guards and
  custom view implementations require explicit translation support.

The translator and its representation mappings are part of the trusted
bridge. The Lean audit covers the emitted definitions and the stated
equivalences.

## Mutation controls

Each area records mutations in `controls.json`. A control names its source
`file`, unique replacement text in `find` and `replace`, and the target
`theorem`. Use `edits` for multiple replacements in one file. The runner
builds the mutated definitions and prerequisites, then requires all Lean
proof errors to occur inside the designated equivalence. The mutations run
in the temporary package or in memory.

Every registered equivalence, including a generator-adapter link, requires
a failing mutation on the Verus or generator input and another on the Lean
reference. The D.4 floor in `required.json` is checked by area and theorem
name. During the cutover, the default invocation reports missing names in
`pending` and enforces the `required` set and all registered links. Move
pending names to `required` when their area manifests land. Run
`python3 verification/link/run.py --check-coverage` to require the entire
floor as well.

The legacy adapter supplies additional controls in `legacy_controls.json`.
Where an existing Lean law relies on a legacy definition, the runner
elaborates a changed copy of that definition in its original scope. It
rechecks the named equivalence with both an unchanged and a changed copy.
Only the latter must fail. The original law and other equivalences remain
in the temporary package.

## W8.0 whole-step spike

The Verus-checked `step` takes a two-variant `Request`. Its `Keep` arm
carries a `Batch` with a `Vec<[u8; 32]>` and a `u128` epoch floor. The
Verus postcondition gives the entire returned sequence, which is retained
when the epoch meets the floor and empty on reset or below the floor.
`link_step` proves equality to an independently defined Lean transition.
A second link checks `Seq<(u128, Digest)>` and `Map<u128, u128>` with a
marking operation passed through a helper as a Lean section variable.
The fixture has two controls per link. See the [spike area](areas/spike).

```sh
"$LK_TOOLS/verus" --no-external-by-default verification/link/areas/spike/step.rs
python3 verification/link/run.py
```

The Phase 0 Verus run reported 2 verified checks and 0 errors. The split
registry passed 46 equivalences and rejected all 53 mutations, including
the fixture's 2 equivalences and 4 mutations.

The spike succeeded, so the D.4 area owners will attempt the whole-function
stretch links. The D.4 Gate column defines the required acceptance links.
Section D.4 of the rev-3 kernel design (`verification/kernel`, deleted on 2026-12-04; see the git history) defined that column.

## Rev-3 journal correspondence

The stream journal links were retired with the rev-3 code on 2026-12-04.
Their scope and premises are in the [pre-cutover link guide](https://github.com/bijectionhq/logkeeper/blob/d2a04b274b53a0eda5890597c9f2364bb955283e/verification/link/README.md#stream-journal).
