//! Selects the facts that a keeper can attest from its committed image.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

/// A statement names a prefix of the committed cut, with the local root and
/// link digest for its two coordinates. `cut_ok` is the kernel's cut check.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    size <= head && link <= chain_head && cut_ok && stream_matches && root_matches && digest_matches
)))]
#[allow(clippy::too_many_arguments)] // each argument is a distinct fact of the rule
pub(super) fn true_of(
    size: u64,
    link: u64,
    head: u64,
    chain_head: u64,
    cut_ok: bool,
    stream_matches: bool,
    root_matches: bool,
    digest_matches: bool,
) -> bool {
    size <= head && link <= chain_head && cut_ok && stream_matches && root_matches && digest_matches
}

/// The link candidates in a round are the newly committed canonical cuts.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    signed < index && index <= chain_head && size == at
)))]
pub(super) fn canonical_link_cut(
    signed: u64,
    index: u64,
    chain_head: u64,
    size: u64,
    at: u64,
) -> bool {
    signed < index && index <= chain_head && size == at
}

#[cfg(not(verus_keep_ghost))]
pub(crate) use key_file::HistoryKeyring;

#[cfg(not(verus_keep_ghost))]
pub(crate) use super::chain::authenticated::Chain;
#[cfg(not(verus_keep_ghost))]
pub(crate) use runtime::{RoundShare, sign_round, statements};

#[cfg(not(verus_keep_ghost))]
mod runtime {
    use std::{
        collections::{BTreeMap, HashMap},
        io,
    };

    use journal_history::{
        Digest, KeeperId, LinkIndex, Lsn,
        attest::{self, Certificate, Committed},
    };

    use super::{Chain, HistoryKeyring, canonical_link_cut, true_of};

    pub(crate) struct RoundItem {
        statement: Committed,
        key: Digest,
        governs: LinkIndex,
    }

    pub(crate) struct RoundShare {
        pub certificate: Certificate,
        /// A head uses the named ensemble. A link cut uses its predecessor.
        pub governs: LinkIndex,
    }

    impl RoundShare {
        /// Find the output for one held Observe, including an earlier cut
        /// observed before another operation advanced the same WAL round.
        pub(crate) fn head_for(&self, chain: &Chain) -> Option<&Certificate> {
            let statement = &self.certificate.statement;
            (self.governs == statement.link && chain.is_head(statement))
                .then_some(&self.certificate)
        }
    }

    /// Select only statements supported by the committed view and the durable
    /// leaf prefix. An Observe can ask for the current head even if it did not
    /// move; the other candidates are committed links after `last_signed`.
    pub(crate) fn statements(
        chain: &Chain,
        keeper: KeeperId,
        keys: &HistoryKeyring,
        last_signed: LinkIndex,
        want_head: bool,
        mut root_at: impl FnMut(Lsn) -> io::Result<Option<Digest>>,
    ) -> io::Result<Vec<RoundItem>> {
        let mut items = Vec::new();
        let mut add = |size: Lsn, link, governs| -> io::Result<()> {
            let Some(key) = chain.key(keeper, governs) else {
                return Ok(());
            };
            if keys.signer(&key).is_none() {
                return Ok(());
            }
            let Some(root) = root_at(size)? else {
                return Ok(());
            };
            let Some(digest) = chain.digest(link) else {
                return Ok(());
            };
            let statement = Committed {
                stream: chain.stream,
                size: size.0,
                root,
                link,
                digest,
            };
            if matches_view(chain, &statement, Some(root)) {
                items.push(RoundItem {
                    statement,
                    key,
                    governs,
                });
            }
            Ok(())
        };
        if want_head {
            add(chain.head, chain.committed_link, chain.committed_link)?;
        }
        for before in last_signed.0..chain.committed_link.0 {
            let index = LinkIndex(before + 1);
            let link = chain.link(index).expect("committed link is held");
            let size = link.entry.at;
            if canonical_link_cut(
                last_signed.0,
                index.0,
                chain.committed_link.0,
                size.0,
                link.entry.at.0,
            ) {
                add(size, index, LinkIndex(before))?;
            }
        }
        Ok(items)
    }

    fn matches_view(chain: &Chain, stmt: &Committed, root: Option<Digest>) -> bool {
        true_of(
            stmt.size,
            stmt.link.0,
            chain.head.0,
            chain.committed_link.0,
            chain.cut_ok(Lsn(stmt.size), stmt.link),
            stmt.stream == chain.stream,
            root == Some(stmt.root),
            chain.digest(stmt.link) == Some(stmt.digest),
        )
    }

    /// One signature per history key across the keeper round. Identical
    /// statements under the same key share one Merkle leaf. During rotation,
    /// the two roles can require signatures under different keys.
    ///
    /// The engine calls this after its final sync and fills the held replies.
    /// Only the durability gate can release those replies.
    pub(crate) fn sign_round(
        keeper: KeeperId,
        keys: &HistoryKeyring,
        items: &[RoundItem],
    ) -> Vec<RoundShare> {
        let mut by_key: BTreeMap<Digest, Vec<&RoundItem>> = BTreeMap::new();
        for item in items {
            by_key.entry(item.key).or_default().push(item);
        }
        let mut signed = Vec::with_capacity(items.len());
        for (key, batch) in by_key {
            let signer = keys.signer(&key).expect("statements use a held key");
            let mut statements = Vec::new();
            let mut indexes = HashMap::new();
            for item in &batch {
                indexes.entry(item.statement).or_insert_with(|| {
                    let index = statements.len();
                    statements.push(item.statement);
                    index
                });
            }
            let shares = attest::sign_round(signer, keeper, &statements);
            signed.extend(batch.into_iter().map(|item| RoundShare {
                certificate: Certificate {
                    statement: item.statement,
                    shares: vec![shares[indexes[&item.statement]].clone()],
                },
                governs: item.governs,
            }));
        }
        signed
    }
}

#[cfg(not(verus_keep_ghost))]
mod key_file {
    use std::{
        collections::BTreeSet,
        fs::{self, File},
        io::{self, Read},
        path::{Path, PathBuf},
    };

    use journal_history::Signer;

    struct Key {
        signer: Signer,
        public: [u8; 32],
    }

    /// The history keys owned by the keeper. The last configured file is its
    /// enrollment key; earlier ones still sign for segments that name them.
    pub(crate) struct HistoryKeyring {
        held: Vec<Key>,
    }

    impl HistoryKeyring {
        pub(crate) fn open(paths: &[PathBuf], tls_key: &[u8]) -> io::Result<Self> {
            if paths.is_empty() {
                return Err(invalid("a keeper needs at least one history key"));
            }
            let mut held = Vec::with_capacity(paths.len());
            let mut public_keys = BTreeSet::new();
            for (index, path) in paths.iter().enumerate() {
                if paths[..index].contains(path) {
                    return Err(invalid("invalid repeated history key path"));
                }
                let signer = load_key(path)?;
                let public = signer.public_key();
                if public.as_slice() == tls_key || !public_keys.insert(public) {
                    return Err(invalid(
                        "keeper history keys and its TLS key must be distinct",
                    ));
                }
                held.push(Key { signer, public });
            }
            Ok(Self { held })
        }

        pub(crate) fn newest(&self) -> &Signer {
            &self.held.last().expect("the newest key is held").signer
        }

        pub(crate) fn signer(&self, public: &[u8; 32]) -> Option<&Signer> {
            self.held
                .iter()
                .find(|key| &key.public == public)
                .map(|key| &key.signer)
        }
    }

    fn load_key(path: &Path) -> io::Result<Signer> {
        let mut bytes = Vec::new();
        if !fs::symlink_metadata(path)?.is_file() {
            return Err(invalid("a history key must be a regular file"));
        }
        File::open(path)?.take(257).read_to_end(&mut bytes)?;
        let signer = if bytes.len() <= 256 {
            Signer::from_pkcs8(&bytes).map_err(|_| invalid("invalid history Ed25519 key"))
        } else {
            Err(invalid("invalid history key file length"))
        };
        bytes.fill(0);
        signer
    }

    fn invalid(message: &str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn refuses_repeated_and_tls_keys() {
            let directory = tempfile::tempdir().unwrap();
            let older = directory.path().join("history-older.pk8");
            let newest = directory.path().join("history-newest.pk8");
            let (old, old_file) = Signer::generate();
            let (new, new_file) = Signer::generate();
            fs::write(&older, &old_file).unwrap();
            fs::write(&newest, new_file).unwrap();
            let keyring = HistoryKeyring::open(&[older.clone(), newest.clone()], &[]).unwrap();
            assert_eq!(keyring.newest().public_key(), new.public_key());
            assert!(keyring.signer(&old.public_key()).is_some());
            assert!(HistoryKeyring::open(&[older.clone(), older.clone()], &[]).is_err());
            assert!(HistoryKeyring::open(std::slice::from_ref(&older), &old.public_key()).is_err());
            let copy = directory.path().join("copy.pk8");
            fs::write(&copy, old_file).unwrap();
            assert!(HistoryKeyring::open(&[older, copy], &[]).is_err());
            assert!(HistoryKeyring::open(&[], &[]).is_err());
        }
    }
}
