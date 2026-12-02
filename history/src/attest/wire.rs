//! Transport framing for raw proof objects. Decode only checks the format.
//! The verifier authenticates each decoded proof against a local anchor.
use super::framing::{
    ARCHIVE, AUTHORITY, CERTIFICATE, CERTIFIED_LINK, CUT, INCLUSION, finished, strip_tag,
};
use crate::encoding::{Take, put_u8, put_u32, put_u64};
use crate::kernel::Genesis;
use crate::{Digest, Lsn, ProofError, Share};

use super::{
    Archive, Authority, Certificate, CertifiedCut, CertifiedLink, Committed, Cut, Inclusion,
    JournalProof, Leaf, Link, RosterRecord,
};

fn put_count(out: &mut Vec<u8>, count: usize) -> Result<(), ProofError> {
    put_u32(out, count.try_into().map_err(|_| ProofError::Encoding)?);
    Ok(())
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), ProofError> {
    put_count(out, bytes.len())?;
    out.extend_from_slice(bytes);
    Ok(())
}

fn put_path(out: &mut Vec<u8>, path: &[Digest]) -> Result<(), ProofError> {
    if path.len() > crate::encoding::MAX_PATH {
        return Err(ProofError::Encoding);
    }
    crate::encoding::put_path(out, path);
    Ok(())
}

fn put_shares(out: &mut Vec<u8>, shares: &[Share]) -> Result<(), ProofError> {
    put_u8(
        out,
        shares.len().try_into().map_err(|_| ProofError::Encoding)?,
    );
    for share in shares {
        if share.path.len() > crate::encoding::MAX_PATH {
            return Err(ProofError::Encoding);
        }
        share.put(out);
    }
    Ok(())
}

fn take_shares(input: &mut Take<'_>) -> Result<Vec<Share>, ProofError> {
    (0..input.u8()?).map(|_| Share::take(input)).collect()
}

impl Certificate {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = CERTIFICATE.to_vec();
        self.put(&mut out)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, CERTIFICATE).ok_or(ProofError::Encoding)?);
        let certificate = Self::take(&mut input)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(certificate)
    }

    fn put(&self, out: &mut Vec<u8>) -> Result<(), ProofError> {
        put_bytes(out, &self.statement.bytes())?;
        put_shares(out, &self.shares)
    }

    fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            statement: Committed::decode(input.long()?)?,
            shares: take_shares(input)?,
        })
    }
}

impl CertifiedLink {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = CERTIFIED_LINK.to_vec();
        self.put(&mut out)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, CERTIFIED_LINK).ok_or(ProofError::Encoding)?);
        let link = Self::take(&mut input)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(link)
    }

    fn put(&self, out: &mut Vec<u8>) -> Result<(), ProofError> {
        put_bytes(out, &self.link.bytes()?)?;
        out.extend_from_slice(&self.root);
        put_shares(out, &self.shares)
    }

    fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            link: Link::decode(input.long()?)?,
            root: input.array()?,
            shares: take_shares(input)?,
        })
    }
}

impl CertifiedCut {
    fn put(&self, out: &mut Vec<u8>) -> Result<(), ProofError> {
        self.head.put(out)?;
        put_u64(out, self.end.0);
        out.extend_from_slice(&self.root);
        put_path(out, &self.path)
    }

    fn take(input: &mut Take<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            head: Certificate::take(input)?,
            end: Lsn(input.u64()?),
            root: input.array()?,
            path: input.path()?,
        })
    }
}

fn put_links(out: &mut Vec<u8>, links: &[CertifiedLink]) -> Result<(), ProofError> {
    put_count(out, links.len())?;
    for link in links {
        link.put(out)?;
    }
    Ok(())
}

fn take_links(input: &mut Take<'_>) -> Result<Vec<CertifiedLink>, ProofError> {
    (0..input.u32()?)
        .map(|_| CertifiedLink::take(input))
        .collect()
}

impl Authority {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = AUTHORITY.to_vec();
        put_links(&mut out, &self.journal.links)?;
        match &self.journal.cut {
            None => put_u8(&mut out, 0),
            Some(cut) => {
                put_u8(&mut out, 1);
                cut.put(&mut out)?;
            }
        }
        put_count(&mut out, self.journal.roster_records.len())?;
        for record in &self.journal.roster_records {
            put_bytes(&mut out, &record.bytes()?)?;
        }
        put_bytes(&mut out, &self.genesis.bytes()?)?;
        put_links(&mut out, &self.links)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, AUTHORITY).ok_or(ProofError::Encoding)?);
        let journal_links = take_links(&mut input)?;
        let cut = match input.u8()? {
            0 => None,
            1 => Some(CertifiedCut::take(&mut input)?),
            _ => return Err(ProofError::Encoding),
        };
        let roster_records = (0..input.u32()?)
            .map(|_| RosterRecord::decode(input.long()?))
            .collect::<Result<_, ProofError>>()?;
        let genesis = Genesis::decode(input.long()?)?;
        let links = take_links(&mut input)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            journal: JournalProof {
                links: journal_links,
                cut,
                roster_records,
            },
            genesis,
            links,
        })
    }
}

impl Cut {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = CUT.to_vec();
        put_bytes(&mut out, &self.authority.bytes()?)?;
        self.proof.put(&mut out)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, CUT).ok_or(ProofError::Encoding)?);
        let authority = Authority::decode(input.long()?)?;
        let proof = CertifiedCut::take(&mut input)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self { authority, proof })
    }
}

impl Inclusion {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = INCLUSION.to_vec();
        put_bytes(&mut out, &self.cut.bytes()?)?;
        put_u64(&mut out, self.at.0);
        put_bytes(&mut out, &self.leaf.bytes())?;
        put_path(&mut out, &self.path)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, INCLUSION).ok_or(ProofError::Encoding)?);
        let cut = Cut::decode(input.long()?)?;
        let at = Lsn(input.u64()?);
        let leaf = Leaf::decode(input.long()?)?;
        let path = input.path()?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            cut,
            at,
            leaf,
            path,
        })
    }
}

impl Archive {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = ARCHIVE.to_vec();
        put_bytes(&mut out, &self.cut.bytes()?)?;
        put_count(&mut out, self.leaves.len())?;
        for leaf in &self.leaves {
            put_bytes(&mut out, &leaf.bytes())?;
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Take::new(strip_tag(bytes, ARCHIVE).ok_or(ProofError::Encoding)?);
        let cut = Cut::decode(input.long()?)?;
        let leaves = (0..input.u32()?)
            .map(|_| Leaf::decode(input.long()?))
            .collect::<Result<_, ProofError>>()?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self { cut, leaves })
    }
}
