//! The archive file: magic `LKARCHIV`, the cut with its authority, then the
//! leaves `1..=end`, each length-prefixed, and no trailing bytes. Read it in
//! full and verify it against the anchor before using its proofs.

use std::io::{self, Read, Write};

use crate::{Archive, Cut, Leaf, ProofError, encoding::Take, merkle::Tree};

const MAGIC: &[u8; 8] = b"LKARCHIV";
/// Largest encoded cut, authority included.
const MAX_CUT_BYTES: u32 = 256 * 1024 * 1024;
/// Largest encoded leaf, with timing.
const MAX_LEAF_BYTES: u8 = 200;

fn invalid(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}

impl From<ProofError> for io::Error {
    fn from(error: ProofError) -> Self {
        invalid(error)
    }
}

impl Archive {
    /// Writes the archive. Its size is not limited to a wire message.
    pub fn write_to(&self, file: &mut impl Write) -> io::Result<()> {
        if self.tree.size() != self.cut.end.0 {
            return Err(invalid("archive size differs from its cut"));
        }
        let cut = self.cut.bytes();
        file.write_all(MAGIC)?;
        file.write_all(
            &u32::try_from(cut.len())
                .map_err(|_| invalid("archive cut too large"))?
                .to_be_bytes(),
        )?;
        file.write_all(&cut)?;
        for leaf in self.tree.leaves() {
            let leaf = leaf?.bytes();
            file.write_all(&[leaf.len() as u8])?;
            file.write_all(&leaf)?;
        }
        Ok(())
    }

    /// Reads the full archive. Each leaf must extend the tree at its next position.
    pub fn read_from(file: &mut impl Read) -> io::Result<Self> {
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(invalid("not a history archive"));
        }
        let mut len = [0; 4];
        file.read_exact(&mut len)?;
        let len = u32::from_be_bytes(len);
        if len > MAX_CUT_BYTES {
            return Err(invalid("archive cut too large"));
        }
        let mut cut = vec![0; len as usize];
        file.read_exact(&mut cut)?;
        let cut = Cut::decode(&cut)?;
        let mut tree = Tree::default();
        let mut buffer = [0; MAX_LEAF_BYTES as usize];
        for _ in 0..cut.end.0 {
            let mut len = [0];
            file.read_exact(&mut len)?;
            if len[0] > MAX_LEAF_BYTES {
                return Err(invalid("archive leaf too large"));
            }
            let leaf = &mut buffer[..len[0] as usize];
            file.read_exact(leaf)?;
            let mut input = Take::new(leaf);
            let leaf: Leaf = crate::proof::take_leaf(&mut input)?;
            input.finish()?;
            tree.append(leaf)?;
        }
        if file.read(&mut [0])? != 0 {
            return Err(invalid("unexpected bytes after history archive"));
        }
        Ok(Self { cut, tree })
    }
}
