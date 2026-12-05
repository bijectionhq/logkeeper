use logkeeper_contract::{BATCH_SEAL_BYTES, BatchSeal, FenceCertificate, Lsn, Record, SegmentGenesis};

use super::{Anchor, InclusionProof, MAX_PROOF_ITEMS, PROOF_TAG, ProofError, Step};

impl InclusionProof {
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = PROOF_TAG.to_vec();
        out.extend_from_slice(&self.position.0.to_be_bytes());
        out.extend_from_slice(&self.record.plain_commit);
        put_bytes(&mut out, &self.record.bytes);
        put_bytes(&mut out, &self.segment.bytes());
        out.extend_from_slice(&self.before);
        self.seal.put(&mut out);
        put_len(&mut out, self.steps.len());
        for step in &self.steps {
            match step {
                Step::Leaf(leaf) => {
                    out.push(0);
                    out.extend_from_slice(leaf);
                }
                Step::Genesis(genesis) => {
                    out.push(1);
                    put_bytes(&mut out, &genesis.bytes());
                }
            }
        }
        put_len(&mut out, self.walk.len());
        for genesis in &self.walk {
            put_bytes(&mut out, &genesis.bytes());
        }
        out.push(match self.anchor {
            Anchor::Segment => 0,
            Anchor::Root => 1,
        });
        match &self.fence {
            None => out.push(0),
            Some(fence) => {
                out.push(1);
                fence.put(&mut out);
            }
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProofError> {
        let mut input = Input(bytes.strip_prefix(PROOF_TAG).ok_or(ProofError::Encoding)?);
        let proof = Self::read(&mut input).ok_or(ProofError::Encoding)?;
        if input.0.is_empty() {
            Ok(proof)
        } else {
            Err(ProofError::Encoding)
        }
    }

    fn read(input: &mut Input<'_>) -> Option<Self> {
        let position = Lsn(u64::from_be_bytes(input.array()?));
        let commit = input.array()?;
        let record = Record::sealed(bytes::Bytes::copy_from_slice(input.sized()?), commit)?;
        let segment = SegmentGenesis::decode(input.sized()?)?;
        let before = input.array()?;
        let seal = BatchSeal::decode(input.take(BATCH_SEAL_BYTES)?)?;
        let steps = (0..input.count()?)
            .map(|_| match input.u8()? {
                0 => Some(Step::Leaf(input.array()?)),
                1 => Some(Step::Genesis(Box::new(SegmentGenesis::decode(
                    input.sized()?,
                )?))),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        let walk = (0..input.count()?)
            .map(|_| SegmentGenesis::decode(input.sized()?))
            .collect::<Option<Vec<_>>>()?;
        let anchor = match input.u8()? {
            0 => Anchor::Segment,
            1 => Anchor::Root,
            _ => return None,
        };
        let fence = match input.u8()? {
            0 => None,
            1 => {
                let (fence, rest) = FenceCertificate::decode_prefix(input.0)?;
                input.0 = rest;
                Some(fence)
            }
            _ => return None,
        };
        Some(Self {
            position,
            record,
            segment,
            before,
            steps,
            seal,
            walk,
            anchor,
            fence,
        })
    }
}

fn put_len(out: &mut Vec<u8>, len: usize) {
    out.extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes());
}

fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    put_len(out, bytes.len());
    out.extend_from_slice(bytes);
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }
    fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.array::<1>()?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_be_bytes(self.array()?))
    }
    fn count(&mut self) -> Option<usize> {
        let n = self.u32()? as usize;
        (n <= MAX_PROOF_ITEMS).then_some(n)
    }
    fn sized(&mut self) -> Option<&'a [u8]> {
        let len = self.u32()? as usize;
        self.take(len)
    }
}
