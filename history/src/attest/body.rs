//! Canonical body fields shared by the attestation codecs.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

#[cfg_attr(verus_keep_ghost, verus_spec(
    ensures final(out)@ == old(out)@ + bytes@,
))]
pub(super) fn append(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes);
}

#[cfg_attr(verus_keep_ghost, verus_spec(
    ensures final(out)@ == old(out)@ + seq![value],
))]
pub(super) fn put_u8(out: &mut Vec<u8>, value: u8) {
    out.push(value);
}

pub(super) struct Body<'a>(&'a [u8]);

#[cfg(verus_keep_ghost)]
verus! {
impl View for Body<'_> {
    type V = Seq<u8>;

    closed spec fn view(&self) -> Seq<u8> { self.0@ }
}
}

#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out@ == bytes@))]
pub(super) fn body(bytes: &[u8]) -> Body<'_> {
    Body(bytes)
}

impl<'a> Body<'a> {
    #[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == self@.len()))]
    pub(super) fn remaining(&self) -> usize {
        self.0.len()
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures
            out.is_some() == (len <= old(self)@.len()),
            out matches Some(bytes) ==> bytes@ == old(self)@.take(len as int)
                && final(self)@ == old(self)@.skip(len as int)
                && old(self)@ == bytes@ + final(self)@,
    ))]
    pub(super) fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        #[cfg(verus_keep_ghost)]
        proof! { assert(old(self)@ =~= head@ + self@); }
        Some(head)
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures
            out.is_some() == (N <= old(self)@.len()),
            out matches Some(bytes) ==> bytes@ == old(self)@.take(N as int)
                && final(self)@ == old(self)@.skip(N as int)
                && old(self)@ == bytes@ + final(self)@,
    ))]
    pub(super) fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        let bytes = self.bytes(N)?;
        let mut array = [0; N];
        let mut i = 0;
        #[cfg_attr(verus_keep_ghost, verus_spec(
            invariant bytes@.len() == N, i <= N,
                forall|j: int| 0 <= j < i ==> #[trigger] array@[j] == bytes@[j],
            decreases N - i,
        ))]
        while i < N {
            array[i] = bytes[i];
            i += 1;
        }
        #[cfg(verus_keep_ghost)]
        proof! { assert(array@ =~= bytes@); }
        Some(array)
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures
            out.is_some() == (old(self)@.len() > 0),
            out matches Some(value) ==> old(self)@ == seq![value] + final(self)@,
    ))]
    pub(super) fn u8(&mut self) -> Option<u8> {
        let bytes = self.bytes(1)?;
        let value = bytes[0];
        #[cfg(verus_keep_ghost)]
        proof! { assert(old(self)@ =~= seq![value] + self@); }
        Some(value)
    }
}

// Keep the big-endian shifts in one place for the executable codec and its
// byte model. The inverse proofs use fixed-width bit-vector arithmetic.
macro_rules! number {
    ($ty:ty, $size:literal, $put:ident, $read:ident, $model:ident, $injective:ident;
        $($byte:ident : $index:literal => $shift:literal),+) => {
        #[cfg(verus_keep_ghost)]
        verus! {
            pub(super) open spec fn $model(value: $ty) -> Seq<u8> {
                seq![$((value >> $shift) as u8),+]
            }

            pub(super) proof fn $injective(a: $ty, b: $ty)
                requires $model(a) == $model(b),
                ensures a == b,
            {
                $(assert($model(a)[$index] == $model(b)[$index]);)+
                assert(a == b) by (bit_vector)
                    requires $((a >> $shift) as u8 == (b >> $shift) as u8)&&+;
            }
        }

        #[cfg_attr(verus_keep_ghost, verus_spec(
            ensures final(out)@ == old(out)@ + $model(value),
        ))]
        pub(super) fn $put(out: &mut Vec<u8>, value: $ty) {
            let bytes = [$((value >> $shift) as u8),+];
            #[cfg(verus_keep_ghost)]
            proof! { assert(bytes@ =~= $model(value)); }
            append(out, &bytes);
        }

        impl Body<'_> {
            #[cfg_attr(verus_keep_ghost, verus_spec(out =>
                ensures
                    out.is_some() == (old(self)@.len() >= $size),
                    match out { Some(value) => old(self)@ == $model(value) + final(self)@
                        && final(self)@.len() + $size == old(self)@.len(), None => true },
            ))]
            pub(super) fn $read(&mut self) -> Option<$ty> {
                let bytes = self.array::<$size>()?;
                $(let $byte = bytes[$index];)+
                let value = $((($byte as $ty) << $shift))|+;
                #[cfg(verus_keep_ghost)]
                proof! {
                    let rebuilt = $((($byte as $ty) << $shift))|+;
                    assert($((rebuilt >> $shift) as u8 == $byte)&&+) by (bit_vector)
                        requires rebuilt == ($((($byte as $ty) << $shift))|+);
                    assert(bytes@ =~= $model(value));
                }
                Some(value)
            }
        }
    };
}

number!(u16, 2, put_u16, u16, be_u16_bytes, u16_bytes_injective;
    b0: 0 => 8, b1: 1 => 0);
number!(u32, 4, put_u32, u32, be_u32_bytes, u32_bytes_injective;
    b0: 0 => 24, b1: 1 => 16, b2: 2 => 8, b3: 3 => 0);
number!(u64, 8, put_u64, u64, be_u64_bytes, u64_bytes_injective;
    b0: 0 => 56, b1: 1 => 48, b2: 2 => 40, b3: 3 => 32,
    b4: 4 => 24, b5: 5 => 16, b6: 6 => 8, b7: 7 => 0);
number!(u128, 16, put_u128, u128, be_u128_bytes, u128_bytes_injective;
    b0: 0 => 120, b1: 1 => 112, b2: 2 => 104, b3: 3 => 96,
    b4: 4 => 88, b5: 5 => 80, b6: 6 => 72, b7: 7 => 64,
    b8: 8 => 56, b9: 9 => 48, b10: 10 => 40, b11: 11 => 32,
    b12: 12 => 24, b13: 13 => 16, b14: 14 => 8, b15: 15 => 0);

#[cfg_attr(verus_keep_ghost, verus_spec(result =>
    ensures
        result == (0 < bytes@.len() <= u8::MAX),
        result ==> final(out)@ == old(out)@ + seq![bytes@.len() as u8] + bytes@,
        !result ==> final(out)@ == old(out)@,
))]
pub(super) fn put_nonempty(out: &mut Vec<u8>, bytes: &[u8]) -> bool {
    if bytes.is_empty() || bytes.len() > u8::MAX as usize {
        return false;
    }
    put_u8(out, bytes.len() as u8);
    append(out, bytes);
    true
}

#[cfg_attr(verus_keep_ghost, verus_spec(result =>
    ensures
        result == (bytes@.len() <= u32::MAX),
        result ==> final(out)@ == old(out)@ + be_u32_bytes(bytes@.len() as u32) + bytes@,
        !result ==> final(out)@ == old(out)@,
))]
pub(super) fn put_long(out: &mut Vec<u8>, bytes: &[u8]) -> bool {
    if bytes.len() > u32::MAX as usize {
        return false;
    }
    put_u32(out, bytes.len() as u32);
    append(out, bytes);
    true
}

impl<'a> Body<'a> {
    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures out matches Some(bytes) ==> 0 < bytes@.len() <= u8::MAX
            && old(self)@ == seq![bytes@.len() as u8] + bytes@ + final(self)@,
    ))]
    pub(super) fn nonempty(&mut self) -> Option<&'a [u8]> {
        let len = self.u8()?;
        if len == 0 {
            return None;
        }
        self.bytes(len as usize)
    }

    #[cfg_attr(verus_keep_ghost, verus_spec(out =>
        ensures out matches Some(bytes) ==> bytes@.len() <= u32::MAX
            && old(self)@ == be_u32_bytes(bytes@.len() as u32) + bytes@ + final(self)@,
    ))]
    pub(super) fn long(&mut self) -> Option<&'a [u8]> {
        let len = self.u32()?;
        self.bytes(len as usize)
    }
}
