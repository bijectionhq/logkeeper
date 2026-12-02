import Std

/-! Explicit cryptographic premises over domain-tagged encodings. -/

namespace Logkeeper.Attest

/-- Injectivity on the domain of tagged hash inputs used by the verifier. -/
def HInj {Input Digest : Type} (hash : Input → Digest) : Prop :=
  ∀ ⦃a b⦄, hash a = hash b → a = b

/-- Truncation is assumed collision-free only for built geneses. -/
def TruncInj {Genesis Stream : Type} (built : Genesis → Prop) (streamId : Genesis → Stream) :
    Prop :=
  ∀ ⦃a b⦄, built a → built b → streamId a = streamId b → a = b

/-- Keys remain stolen for all purposes, including after leaving an ensemble. -/
def Honest {Key : Type} (stolen : Key → Bool) (key : Key) : Prop :=
  stolen key = false

/-- A valid signature under a never-stolen key was issued for that exact message. -/
def EUF {Key Message Signature : Type} (valid : Key → Message → Signature → Bool)
    (signed : Key → Message → Prop) (stolen : Key → Bool) : Prop :=
  ∀ ⦃key message signature⦄, valid key message signature = true →
    Honest stolen key → signed key message

end Logkeeper.Attest
