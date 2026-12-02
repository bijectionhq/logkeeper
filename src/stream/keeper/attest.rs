//! Selects the facts that a keeper can attest from its committed image.

#[cfg(verus_keep_ghost)]
use vstd::prelude::*;

/// A statement names a prefix of the committed cut, with the local root and
/// link digest for its two coordinates. `cut_ok` is the kernel's cut check.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    size <= head && link <= chain_head && cut_ok && stream_matches && root_matches && digest_matches
)))]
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

/// A key can leave the keyring only after every chain has released it and
/// every link it needed to certify has a complete durable certificate.
#[cfg_attr(verus_keep_ghost, verus_spec(out => ensures out == (
    !newest && !tail_references_key && required_links_certified
)))]
pub(super) fn may_destroy_key(
    newest: bool,
    tail_references_key: bool,
    required_links_certified: bool,
) -> bool {
    !newest && !tail_references_key && required_links_certified
}

#[cfg(not(verus_keep_ghost))]
pub(crate) use key_file::{HistoryKeyring, KeyRetirementEvidence};

#[cfg(not(verus_keep_ghost))]
pub(crate) use super::chain::authenticated::Chain;
#[cfg(not(verus_keep_ghost))]
pub(crate) use runtime::{RoundItem, RoundShare, sign_round, statements};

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
        fs::{self, File, OpenOptions},
        io::{self, Read, Write},
        path::{Path, PathBuf},
    };

    use journal_history::Signer;

    use super::super::durability::{sync_full, sync_full_directory};
    use super::may_destroy_key;

    struct Key {
        path: PathBuf,
        signer: Signer,
        public: [u8; 32],
    }

    /// The history keys owned by the keeper. The last configured file is its
    /// enrollment key. Durable retirement applies only to superseded files.
    pub(crate) struct HistoryKeyring {
        held: Vec<Key>,
        destroyed: usize,
    }

    /// Facts from a complete, published keeper image. Missing inventory or
    /// uncertified obligations leave `required_links_certified` false.
    pub(crate) struct KeyRetirementEvidence {
        pub tail_references_key: bool,
        pub required_links_certified: bool,
    }

    impl KeyRetirementEvidence {
        /// A lost copy with unknown obligations contributes `None`. A store
        /// must account for such copies even if it can no longer serve them.
        pub(crate) fn all_streams(streams: impl IntoIterator<Item = Option<Self>>) -> Self {
            let mut evidence = Self {
                tail_references_key: false,
                required_links_certified: true,
            };
            for stream in streams {
                evidence.tail_references_key |=
                    stream.as_ref().is_some_and(|s| s.tail_references_key);
                evidence.required_links_certified &=
                    stream.is_some_and(|s| s.required_links_certified);
            }
            evidence
        }
    }

    impl HistoryKeyring {
        pub(crate) fn open(paths: &[PathBuf], tls_key: &[u8]) -> io::Result<Self> {
            let Some((newest, _)) = paths.split_last() else {
                return Err(invalid("a keeper needs at least one history key"));
            };
            let mut held = Vec::with_capacity(paths.len());
            let mut retired = Vec::new();
            let mut public_keys = BTreeSet::new();
            for (index, path) in paths.iter().enumerate() {
                if paths[..index].contains(path) {
                    return Err(invalid("invalid repeated history key path"));
                }
                let public = if let Some(public) = read_marker(&sibling(path, ".retired"))? {
                    if path == newest {
                        return Err(invalid("a retired key cannot be the newest history key"));
                    }
                    retired.push((path, public));
                    public
                } else {
                    let signer = load_key(path)?;
                    let public = signer.public_key();
                    held.push(Key {
                        path: path.clone(),
                        signer,
                        public,
                    });
                    public
                };
                if public.as_slice() == tls_key || !public_keys.insert(public) {
                    return Err(invalid(
                        "keeper history keys and its TLS key must be distinct",
                    ));
                }
            }
            for (path, public) in &retired {
                finish(path, public)?;
            }
            Ok(Self {
                held,
                destroyed: retired.len(),
            })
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

        pub(crate) fn destroyed(&self) -> usize {
            self.destroyed
        }

        /// Apply retirement after the corresponding image has passed the
        /// publication gate. An I/O error keeps the round from releasing.
        pub(crate) fn retire_unreferenced(
            &mut self,
            mut evidence: impl FnMut(&[u8; 32]) -> KeyRetirementEvidence,
        ) -> io::Result<()> {
            let mut index = 0;
            while index < self.held.len() - 1 {
                let key = &self.held[index];
                let KeyRetirementEvidence {
                    tail_references_key,
                    required_links_certified,
                } = evidence(&key.public);
                if may_destroy_key(false, tail_references_key, required_links_certified) {
                    retire_key_file(&key.path, &key.public)?;
                    self.held.remove(index);
                    self.destroyed += 1;
                } else {
                    index += 1;
                }
            }
            Ok(())
        }
    }

    /// Retire the configured file after the durable stream inventory releases
    /// its key. A restart can finish the same retirement from the public key
    /// marker even when the private file was already partially overwritten.
    fn retire_key_file(path: &Path, key: &[u8; 32]) -> io::Result<()> {
        let marker = sibling(path, ".retired");
        if let Some(marked_key) = read_marker(&marker)? {
            if &marked_key != key {
                return Err(invalid("history key retirement names a different key"));
            }
        } else {
            check_key(path, key)?;
            let pending = sibling(path, ".retirement-pending");
            let mut file = match OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&pending)
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    // This name is reserved for an interrupted marker write.
                    regular_file(&pending)?;
                    OpenOptions::new()
                        .write(true)
                        .truncate(true)
                        .open(&pending)?
                }
                Err(error) => return Err(error),
            };
            file.write_all(key)?;
            sync_full(&file)?;
            fs::rename(&pending, &marker)?;
        }
        finish(path, key)
    }

    fn finish(path: &Path, key: &[u8; 32]) -> io::Result<()> {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty());
        let parent = parent.unwrap_or(Path::new("."));
        let staged = sibling(path, ".retirement-key");
        sync_full_directory(parent)?;
        if metadata(path)?.is_some() {
            if metadata(&staged)?.is_some() {
                return Err(invalid("two files claim the history key being retired"));
            }
            check_key(path, key)?;
            fs::rename(path, &staged)?;
            sync_full_directory(parent)?;
        }
        if metadata(&staged)?.is_some() {
            let len = regular_file(&staged)?.len();
            if len > 256 {
                return Err(invalid("invalid retired history key file length"));
            }
            let mut file = OpenOptions::new().write(true).open(&staged)?;
            file.write_all(&[0; 256][..len as usize])?;
            sync_full(&file)?;
            fs::remove_file(&staged)?;
            sync_full_directory(parent)?;
        }
        Ok(())
    }

    fn check_key(path: &Path, key: &[u8; 32]) -> io::Result<()> {
        if &load_key(path)?.public_key() != key {
            return Err(invalid(
                "history key file does not hold the key being retired",
            ));
        }
        Ok(())
    }

    fn load_key(path: &Path) -> io::Result<Signer> {
        let mut bytes = Vec::new();
        regular_file(path)?;
        File::open(path)?.take(257).read_to_end(&mut bytes)?;
        let signer = if bytes.len() <= 256 {
            Signer::from_pkcs8(&bytes).map_err(|_| invalid("invalid history Ed25519 key"))
        } else {
            Err(invalid("invalid history key file length"))
        };
        bytes.fill(0);
        signer
    }

    fn read_marker(path: &Path) -> io::Result<Option<[u8; 32]>> {
        if metadata(path)?.is_none() {
            return Ok(None);
        }
        if regular_file(path)?.len() != 32 {
            return Err(invalid("invalid history key retirement marker"));
        }
        let mut key = [0; 32];
        File::open(path)?.read_exact(&mut key)?;
        Ok(Some(key))
    }

    fn regular_file(path: &Path) -> io::Result<fs::Metadata> {
        let metadata = fs::symlink_metadata(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1 {
                return Err(invalid("history key retirement requires one file name"));
            }
        }
        if !metadata.is_file() {
            return Err(invalid("history key retirement requires a regular file"));
        }
        Ok(metadata)
    }

    fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
        match fs::symlink_metadata(path) {
            Ok(metadata) => Ok(Some(metadata)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn sibling(path: &Path, suffix: &str) -> PathBuf {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    }

    fn invalid(message: &str) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, message)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn retirement_checks_the_exact_key_before_unlinking() {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("history.pk8");
            let (signer, private) = Signer::generate();
            fs::write(&path, &private).unwrap();
            assert!(retire_key_file(&path, &[0; 32]).is_err());
            assert_eq!(fs::read(&path).unwrap(), private);

            retire_key_file(&path, &signer.public_key()).unwrap();
            assert!(!path.exists());
            assert_eq!(
                fs::read(sibling(&path, ".retired")).unwrap(),
                signer.public_key()
            );
        }

        #[test]
        fn resumes_a_partially_overwritten_key_and_rejects_reuse() {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("history.pk8");
            let staged = sibling(&path, ".retirement-key");
            let marker = sibling(&path, ".retired");
            let (signer, private) = Signer::generate();
            let active = directory.path().join("active.pk8");
            let (_, active_private) = Signer::generate();
            fs::write(&active, active_private).unwrap();
            let paths = [path.clone(), active.clone()];
            fs::write(&marker, signer.public_key()).unwrap();
            fs::write(&staged, [0; 17]).unwrap();
            assert_eq!(HistoryKeyring::open(&paths, &[]).unwrap().destroyed(), 1);
            assert!(!staged.exists());

            let reused = directory.path().join("reused.pk8");
            fs::write(&reused, &private).unwrap();
            assert!(HistoryKeyring::open(&[path.clone(), reused], &[]).is_err());
            assert!(HistoryKeyring::open(&paths, &signer.public_key()).is_err());

            let (_, replacement) = Signer::generate();
            assert_ne!(replacement, private);
            fs::write(&path, &replacement).unwrap();
            assert!(HistoryKeyring::open(&paths, &[]).is_err());
            assert_eq!(fs::read(&path).unwrap(), replacement);
        }

        #[test]
        fn retires_only_a_superseded_key_with_complete_evidence() {
            let directory = tempfile::tempdir().unwrap();
            let older = directory.path().join("history-older.pk8");
            let newest = directory.path().join("history-newest.pk8");
            let (old, old_file) = Signer::generate();
            let (new, new_file) = Signer::generate();
            fs::write(&older, old_file).unwrap();
            fs::write(&newest, new_file).unwrap();
            let paths = [older.clone(), newest.clone()];
            let mut keyring = HistoryKeyring::open(&paths, &[]).unwrap();

            for (tail_references_key, required_links_certified) in
                [(true, true), (true, false), (false, false), (false, true)]
            {
                keyring
                    .retire_unreferenced(|key| {
                        assert_eq!(*key, old.public_key());
                        KeyRetirementEvidence {
                            tail_references_key,
                            required_links_certified,
                        }
                    })
                    .unwrap();
                assert_eq!(
                    older.exists(),
                    tail_references_key || !required_links_certified
                );
                assert!(newest.exists());
            }
            assert!(keyring.signer(&old.public_key()).is_none());
            assert_eq!(keyring.newest().public_key(), new.public_key());
            assert_eq!(keyring.destroyed(), 1);

            let reopened = HistoryKeyring::open(&paths, &[]).unwrap();
            assert!(reopened.signer(&old.public_key()).is_none());
            assert_eq!(reopened.destroyed(), 1);
            assert!(HistoryKeyring::open(&[older], &[]).is_err());
        }
    }
}
