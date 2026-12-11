//! The canonical byte layout every signed or stored contract encoding shares:
//! length-prefixed strings and bytes, members and database addresses, and
//! the [`Cursor`] that reads them back. Crate-private.

use crate::identity::{CellId, DbId, DbRef, DomainId, KeeperId, Member, PoolId, Zone};

pub(crate) fn put_str(out: &mut Vec<u8>, value: &str) {
    let len = u8::try_from(value.len()).unwrap_or(u8::MAX);
    out.push(len);
    out.extend_from_slice(&value.as_bytes()[..usize::from(len)]);
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap_or(u32::MAX).to_be_bytes());
    out.extend_from_slice(bytes);
}

pub(crate) fn put_members(out: &mut Vec<u8>, members: &[Member]) {
    out.push(u8::try_from(members.len()).unwrap_or(u8::MAX));
    for member in members.iter().take(usize::from(u8::MAX)) {
        out.extend_from_slice(&member.keeper.0.to_be_bytes());
        put_str(out, member.zone.as_str());
    }
}

/// Canonical bytes of a database reference: cell, pool (u8 length, UTF-8), db u128.
pub(crate) fn put_db(out: &mut Vec<u8>, db: &DbRef) {
    put_str(out, db.cell.as_str());
    put_str(out, db.pool.as_str());
    out.extend_from_slice(&db.db.0.to_be_bytes());
}

/// Big-endian reader over canonical bytes.
pub(crate) struct Cursor<'a>(pub(crate) &'a [u8]);

impl<'a> Cursor<'a> {
    pub(crate) fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    pub(crate) fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    pub(crate) fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }
    pub(crate) fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes(self.array()?))
    }
    pub(crate) fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.array()?))
    }
    pub(crate) fn u64(&mut self) -> Option<u64> {
        Some(u64::from_be_bytes(self.array()?))
    }
    pub(crate) fn u128(&mut self) -> Option<u128> {
        Some(u128::from_be_bytes(self.array()?))
    }
    pub(crate) fn string(&mut self) -> Option<String> {
        let len = usize::from(self.u8()?);
        String::from_utf8(self.take(len)?.to_vec()).ok()
    }
    pub(crate) fn members(&mut self) -> Option<Vec<Member>> {
        let count = usize::from(self.u8()?);
        (0..count)
            .map(|_| {
                Some(Member {
                    keeper: KeeperId(self.u128()?),
                    zone: Zone::new(self.string()?)?,
                })
            })
            .collect()
    }
    pub(crate) fn domain(&mut self) -> Option<DomainId> {
        DomainId::new(self.string()?)
    }
    pub(crate) fn db(&mut self) -> Option<DbRef> {
        Some(DbRef {
            cell: CellId::new(self.string()?)?,
            pool: PoolId::new(self.string()?)?,
            db: DbId(self.u128()?),
        })
    }
}
