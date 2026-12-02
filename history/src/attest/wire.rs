//! Transport framing for raw proof objects. Decode only checks the format.
//! The verifier authenticates each decoded proof against a local anchor.
use super::framing::{
    ARCHIVE, AUTHORITY, CERTIFICATE, CERTIFIED_LINK, CUT, INCLUSION, LEAF, finished, strip_tag,
};
use crate::encoding::MAX_PATH;

use super::body::{Body, body};
use super::transport::{
    self, AuthorityFields, CertificateBody, CertifiedLinkBody, CutBody, CutFields, LinkFields,
};
use crate::ProofError;
use crate::kernel::Genesis;

use super::{
    Archive, Authority, Certificate, CertifiedCut, CertifiedLink, Committed, Cut, Inclusion,
    JournalProof, Leaf, Link, RosterRecord,
};

fn encoded(ok: bool) -> Result<(), ProofError> {
    ok.then_some(()).ok_or(ProofError::Encoding)
}

impl Certificate {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = CERTIFICATE.to_vec();
        self.put(&mut out)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = body(strip_tag(bytes, CERTIFICATE).ok_or(ProofError::Encoding)?);
        let certificate = Self::take(&mut input)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(certificate)
    }

    fn put(&self, out: &mut Vec<u8>) -> Result<(), ProofError> {
        encoded(transport::put_certificate(
            out,
            &self.statement.bytes(),
            &self.shares,
            MAX_PATH,
        ))
    }

    fn take(input: &mut Body<'_>) -> Result<Self, ProofError> {
        let body = transport::take_certificate(input, MAX_PATH).ok_or(ProofError::Encoding)?;
        Self::from_body(body)
    }

    fn from_body(body: CertificateBody<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            statement: Committed::decode(body.statement)?,
            shares: body.shares,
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
        let mut input = body(strip_tag(bytes, CERTIFIED_LINK).ok_or(ProofError::Encoding)?);
        let link = Self::take(&mut input)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(link)
    }

    fn put(&self, out: &mut Vec<u8>) -> Result<(), ProofError> {
        encoded(transport::put_certified_link(
            out,
            &self.link.bytes()?,
            &self.root,
            &self.shares,
            MAX_PATH,
        ))
    }

    fn take(input: &mut Body<'_>) -> Result<Self, ProofError> {
        let body = transport::take_certified_link(input, MAX_PATH).ok_or(ProofError::Encoding)?;
        Self::from_body(body)
    }

    fn from_body(body: CertifiedLinkBody<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            link: Link::decode(body.link)?,
            root: body.root,
            shares: body.shares,
        })
    }
}

impl CertifiedCut {
    fn fields(&self) -> CutFields<'_> {
        CutFields {
            statement: self.head.statement.bytes(),
            shares: &self.head.shares,
            end: self.end,
            root: &self.root,
            path: &self.path,
        }
    }

    fn from_body(body: CutBody<'_>) -> Result<Self, ProofError> {
        Ok(Self {
            head: Certificate::from_body(body.head)?,
            end: body.end,
            root: body.root,
            path: body.path,
        })
    }
}

fn link_fields(links: &[CertifiedLink]) -> Result<Vec<LinkFields<'_>>, ProofError> {
    links
        .iter()
        .map(|link| {
            Ok(LinkFields {
                link: link.link.bytes()?,
                root: &link.root,
                shares: &link.shares,
            })
        })
        .collect()
}

impl Authority {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = AUTHORITY.to_vec();
        let roster = self
            .journal
            .roster_records
            .iter()
            .map(RosterRecord::bytes)
            .collect::<Result<Vec<_>, _>>()?;
        let fields = AuthorityFields {
            journal_links: &link_fields(&self.journal.links)?,
            cut: self.journal.cut.as_ref().map(CertifiedCut::fields),
            roster: &roster.iter().map(Vec::as_slice).collect::<Vec<_>>(),
            genesis: &self.genesis.bytes()?,
            stream_links: &link_fields(&self.links)?,
        };
        encoded(transport::put_authority(&mut out, fields, MAX_PATH))?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = body(strip_tag(bytes, AUTHORITY).ok_or(ProofError::Encoding)?);
        let authority =
            transport::take_authority(&mut input, MAX_PATH).ok_or(ProofError::Encoding)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            journal: JournalProof {
                links: authority
                    .journal_links
                    .into_iter()
                    .map(CertifiedLink::from_body)
                    .collect::<Result<_, _>>()?,
                cut: authority.cut.map(CertifiedCut::from_body).transpose()?,
                roster_records: authority
                    .roster
                    .into_iter()
                    .map(RosterRecord::decode)
                    .collect::<Result<_, _>>()?,
            },
            genesis: Genesis::decode(authority.genesis)?,
            links: authority
                .stream_links
                .into_iter()
                .map(CertifiedLink::from_body)
                .collect::<Result<_, _>>()?,
        })
    }
}

impl Cut {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = CUT.to_vec();
        encoded(transport::put_cut(
            &mut out,
            &self.authority.bytes()?,
            self.proof.fields(),
            MAX_PATH,
        ))?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = body(strip_tag(bytes, CUT).ok_or(ProofError::Encoding)?);
        let (authority, proof) =
            transport::take_cut(&mut input, MAX_PATH).ok_or(ProofError::Encoding)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            authority: Authority::decode(authority)?,
            proof: CertifiedCut::from_body(proof)?,
        })
    }
}

impl Inclusion {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = INCLUSION.to_vec();
        encoded(transport::put_inclusion(
            &mut out,
            &self.cut.bytes()?,
            self.at,
            &self.leaf.bytes(),
            &self.path,
            MAX_PATH,
        ))?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = body(strip_tag(bytes, INCLUSION).ok_or(ProofError::Encoding)?);
        let proof = transport::take_inclusion(&mut input, MAX_PATH).ok_or(ProofError::Encoding)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            cut: Cut::decode(proof.cut)?,
            at: proof.at,
            leaf: Leaf::decode(proof.leaf)?,
            path: proof.path,
        })
    }
}

impl Archive {
    pub fn bytes(&self) -> Result<Vec<u8>, ProofError> {
        let mut out = ARCHIVE.to_vec();
        encoded(transport::put_archive(
            &mut out,
            &self.cut.bytes()?,
            &self.leaves,
            LEAF,
        ))?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = body(strip_tag(bytes, ARCHIVE).ok_or(ProofError::Encoding)?);
        let (cut, leaves) =
            transport::take_archive(&mut input, LEAF).ok_or(ProofError::Encoding)?;
        if !finished(input.remaining()) {
            return Err(ProofError::Encoding);
        }
        Ok(Self {
            cut: Cut::decode(cut)?,
            leaves,
        })
    }
}
