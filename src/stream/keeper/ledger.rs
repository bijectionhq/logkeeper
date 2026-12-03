//! The keeper's leaf ledger: the leaves of each segment's committed records,
//! one fixed-size word per leaf, in `DATA/leaves-v7/<segment>.leaf`.
//!
//! It is derived data: a leaf is written only for a committed record, so
//! every keeper holding a record derives the same leaf. A floor may pass a
//! record only after its leaf is durable. `forget_leaves` drops a durable,
//! trimmed and archived prefix and records the forgotten count in the file's
//! header; `forget_segment` removes the file (annex 2 §2.7).

/// A v6 floor may pass only records whose leaves already survive a crash.
pub(super) fn may_discard(through: u64, leaves_durable: u64) -> bool {
    super::plan::leaves_cover(through, leaves_durable)
}
pub(super) use keeper06::{LEAF_WORD, LeafCoverage, LeafFill, Ledger06};

mod keeper06 {
    use std::{
        fs::{File, OpenOptions},
        io::{self, Read, Seek, SeekFrom, Write},
        path::{Path, PathBuf},
    };

    use journal_history::StreamId;

    use crate::stream::keeper::wal_bytes::{checksum, encode_u32};

    fn invalid(message: &'static str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    pub(in crate::stream::keeper) const LEAF_WORD: u64 = 36;
    /// Each ledger starts with the count of forgotten leaves before its
    /// first word (big-endian u64).
    const HEADER: u64 = 8;

    pub(in crate::stream::keeper) struct LeafFill {
        pub stream: StreamId,
        /// Leaves of the segment tree forgotten before the ledger's first word.
        pub forgotten: u64,
        /// The number of leaves the earlier image already retains, counted
        /// from the segment tree's first leaf.
        pub previous: u64,
        pub values: Vec<[u8; 32]>,
    }

    pub(in crate::stream::keeper) struct Ledger06 {
        root: PathBuf,
    }

    pub(in crate::stream::keeper) enum LeafCoverage {
        Complete,
        Missing { through: u64 },
        Damaged,
    }

    impl Ledger06 {
        pub fn open(data: &Path) -> io::Result<Self> {
            let root = data.join("leaves-v7");
            super::super::wal::directories06(&root)?;
            Ok(Self { root })
        }

        fn path(&self, stream: StreamId) -> PathBuf {
            self.root.join(format!("{:032x}.leaf", stream.0))
        }

        fn start(file: &mut File) -> io::Result<u64> {
            let mut header = [0; HEADER as usize];
            file.seek(SeekFrom::Start(0))?;
            file.read_exact(&mut header)?;
            Ok(u64::from_be_bytes(header))
        }

        /// The old published image reads only `previous` words. A suffix from
        /// an abandoned floor change is replaced before publishing a new one.
        pub fn fill(&self, fill: &LeafFill) -> io::Result<u64> {
            if fill.values.is_empty() {
                return Ok(fill.previous);
            }
            let fresh = fill.previous == fill.forgotten;
            let mut file = OpenOptions::new()
                .create(fresh)
                .truncate(false)
                .read(true)
                .write(true)
                .open(self.path(fill.stream))?;
            let start = if file.metadata()?.len() == 0 {
                if !fresh {
                    return Err(invalid("LKKEEP06 leaf ledger has a gap"));
                }
                file.write_all(&fill.forgotten.to_be_bytes())?;
                fill.forgotten
            } else {
                Self::start(&mut file)?
            };
            let words = fill
                .previous
                .checked_sub(start)
                .ok_or_else(|| invalid("LKKEEP06 leaf ledger starts past the image"))?;
            let at = offset(words)?;
            if file.metadata()?.len() < at {
                return Err(invalid("LKKEEP06 leaf ledger has a gap"));
            }
            file.set_len(at)?;
            file.seek(SeekFrom::Start(at))?;
            let mut position = fill.previous;
            for leaf in &fill.values {
                position = position
                    .checked_add(1)
                    .ok_or_else(|| invalid("LKKEEP06 leaf ledger exhausted"))?;
                file.write_all(&encode_leaf_word(fill.stream, position, leaf))?;
            }
            super::super::durability::sync_full(&file)?;
            if fresh {
                super::super::durability::sync_full_directory(&self.root)?;
            }
            Ok(position)
        }

        /// Compare the retained leaves, numbered from `forgotten + 1`, with
        /// the ledger. A ledger that still holds forgotten words (a crash
        /// before `forget`) is read past them.
        pub fn coverage(
            &self,
            stream: StreamId,
            forgotten: u64,
            leaves: impl IntoIterator<Item = [u8; 32]>,
        ) -> io::Result<LeafCoverage> {
            let mut leaves = leaves.into_iter().peekable();
            if leaves.peek().is_none() {
                return Ok(LeafCoverage::Complete);
            }
            let mut file = match File::open(self.path(stream)) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return Ok(LeafCoverage::Missing { through: forgotten });
                }
                Err(error) => return Err(error),
            };
            let start = match Self::start(&mut file) {
                Ok(start) => start,
                Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                    return Ok(LeafCoverage::Damaged);
                }
                Err(error) => return Err(error),
            };
            if start > forgotten {
                return Ok(LeafCoverage::Damaged);
            }
            file.seek(SeekFrom::Start(offset(forgotten - start)?))?;
            for (position, leaf) in (forgotten + 1..).zip(leaves) {
                let mut word = [0; LEAF_WORD as usize];
                match file.read_exact(&mut word) {
                    Ok(()) => (),
                    Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {
                        return Ok(LeafCoverage::Missing {
                            through: position - 1,
                        });
                    }
                    Err(error) => return Err(error),
                }
                if word != encode_leaf_word(stream, position, &leaf) {
                    return Ok(LeafCoverage::Damaged);
                }
            }
            Ok(LeafCoverage::Complete)
        }

        /// `forget_leaves`: rewrite the ledger without its first `records`
        /// leaves. Runs after the WAL entry is durable.
        pub fn forget(&self, stream: StreamId, records: u64) -> io::Result<()> {
            let path = self.path(stream);
            let mut file = match File::open(&path) {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error),
            };
            let start = Self::start(&mut file)?;
            if start >= records {
                return Ok(());
            }
            file.seek(SeekFrom::Start(offset(records - start)?))?;
            let mut rest = Vec::new();
            file.read_to_end(&mut rest)?;
            super::super::wal::atomic_file06(&path, |out| {
                out.write_all(&records.to_be_bytes())?;
                out.write_all(&rest)
            })
        }

        /// `forget_segment`: drop the whole ledger.
        pub fn remove(&self, stream: StreamId) -> io::Result<()> {
            match std::fs::remove_file(self.path(stream)) {
                Ok(()) => super::super::durability::sync_full_directory(&self.root),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(error),
            }
        }
    }

    /// Byte offset of the word `words` after the first stored one.
    fn offset(words: u64) -> io::Result<u64> {
        words
            .checked_mul(LEAF_WORD)
            .and_then(|bytes| bytes.checked_add(HEADER))
            .ok_or_else(|| invalid("LKKEEP06 leaf ledger too large"))
    }

    fn encode_leaf_word(
        stream: StreamId,
        position: u64,
        leaf: &[u8; 32],
    ) -> [u8; LEAF_WORD as usize] {
        let mut word = [0; LEAF_WORD as usize];
        let mut identity = [0; 24];
        identity[..16].copy_from_slice(&stream.0.to_be_bytes());
        identity[16..].copy_from_slice(&position.to_be_bytes());
        word[..32].copy_from_slice(leaf);
        word[32..].copy_from_slice(&encode_u32(checksum(&identity, leaf)));
        word
    }
}
