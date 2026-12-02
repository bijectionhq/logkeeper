use crate::production::*;
use vstd::prelude::*;

verus! {

pub(crate) proof fn one_quiet_member_cannot_seal()
    ensures spec_action(3, 2, true, false, 1, None, false, 1, 0) == Action::Unknown
{
}

} // verus!
