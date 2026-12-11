//! Each data pool's storage domain as an owner keeper knows it (R88), kept
//! durably in one file, `advance-owner/pool-domains`.
//!
//! A pool's domain binding is create-only: it comes from the pool certificate
//! and RTDB's create-only `PoolDomain`, so it never changes. An owner learns
//! it only from CA-attested sources (an own-pool caller's certificate, an
//! applied forwarded genesis) and writes it durably before any cross-pool
//! read is admitted on its basis. A reopened owner restores every binding
//! before it serves, so `NotInScope` to another pool stays a final refusal,
//! never an artifact of a restart.
//!
//! Two different observations for one pool mean corruption: the pool is
//! recorded `Conflicting`, durably, and never read across pools again. A file
//! that names one pool twice with different values restores as `Conflicting`
//! (fail closed); a file that does not decode refuses the store's open.
//!
//! The file is rewritten whole through `format::publish` (temp file, sync,
//! rename, directory sync), so a crash leaves the previous complete file or
//! the new one, never a torn one. A store without the file knows no binding.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use logkeeper_contract::{CellId, DomainId, PoolId, Scope};

use crate::store::format::{corrupt, frame, publish, required_frame, store_magic};

const MAGIC: &[u8; 8] = &store_magic(b"LKPDOM:");
const NAME: &str = "pool-domains";
const BOUND: u8 = 0;
const CONFLICTING: u8 = 1;

/// What an owner knows of a data pool's storage domain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PoolDomain {
    Bound(DomainId),
    Conflicting,
}

/// The owner's durable pool → domain bindings.
pub(super) struct PoolDomains {
    dir: PathBuf,
    known: HashMap<Scope, PoolDomain>,
}

impl PoolDomains {
    /// Restore the bindings stored under `dir` (none if the file is absent).
    pub(super) fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join(NAME);
        let known = match File::open(&path) {
            Ok(mut file) => {
                let mut magic = [0; 8];
                file.read_exact(&mut magic)
                    .map_err(|_| corrupt("pool-domains header is incomplete"))?;
                if &magic != MAGIC {
                    return Err(corrupt("pool-domains has an unknown version"));
                }
                let body = required_frame(&mut file)?;
                let mut rest = [0; 1];
                if file.read(&mut rest)? != 0 {
                    return Err(corrupt("pool-domains has trailing bytes"));
                }
                decode(&body)?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => HashMap::new(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            dir: dir.to_path_buf(),
            known,
        })
    }

    pub(super) fn get(&self, scope: &Scope) -> Option<&PoolDomain> {
        self.known.get(scope)
    }

    /// Record that the data pool `scope` belongs to `domain`. A new binding,
    /// or a conflict, is durable before this returns `Ok`; on an error the
    /// binding is not learned (memory follows the disk), so a cross-pool read
    /// stays refused until a later observation records it.
    pub(super) fn learn(&mut self, scope: &Scope, domain: &DomainId) -> io::Result<()> {
        if scope.pool.is_reserved() {
            return Ok(());
        }
        let next = match self.known.get(scope) {
            None => PoolDomain::Bound(domain.clone()),
            Some(PoolDomain::Bound(known)) if known == domain => return Ok(()),
            Some(PoolDomain::Conflicting) => return Ok(()),
            Some(PoolDomain::Bound(_)) => PoolDomain::Conflicting,
        };
        let mut known = self.known.clone();
        known.insert(scope.clone(), next);
        let body = encode(&known);
        publish(&self.dir, NAME, |file| {
            file.write_all(MAGIC)?;
            frame(file, &body)
        })?;
        self.known = known;
        Ok(())
    }
}

fn put(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u32).to_be_bytes());
    out.extend_from_slice(text.as_bytes());
}

fn encode(known: &HashMap<Scope, PoolDomain>) -> Vec<u8> {
    let mut entries: Vec<_> = known.iter().collect();
    entries.sort_by(|left, right| left.0.cmp(right.0));
    let mut out = Vec::new();
    out.extend_from_slice(&(entries.len() as u32).to_be_bytes());
    for (scope, domain) in entries {
        put(&mut out, scope.cell.as_str());
        put(&mut out, scope.pool.as_str());
        match domain {
            PoolDomain::Bound(domain) => {
                out.push(BOUND);
                put(&mut out, domain.as_str());
            }
            PoolDomain::Conflicting => out.push(CONFLICTING),
        }
    }
    out
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn bytes(&mut self, len: usize) -> io::Result<&[u8]> {
        if self.0.len() < len {
            return Err(corrupt("pool-domains entry is truncated"));
        }
        let (head, tail) = self.0.split_at(len);
        self.0 = tail;
        Ok(head)
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.bytes(4)?.try_into().expect("fixed width")))
    }

    fn text(&mut self) -> io::Result<String> {
        let len = self.u32()? as usize;
        String::from_utf8(self.bytes(len)?.to_vec())
            .map_err(|_| corrupt("pool-domains name is not UTF-8"))
    }
}

fn decode(body: &[u8]) -> io::Result<HashMap<Scope, PoolDomain>> {
    let mut input = Reader(body);
    let count = input.u32()?;
    let mut known = HashMap::new();
    for _ in 0..count {
        let cell = CellId::new(input.text()?).ok_or_else(|| corrupt("pool-domains cell is invalid"))?;
        let pool = PoolId::new(input.text()?).ok_or_else(|| corrupt("pool-domains pool is invalid"))?;
        if pool.is_reserved() {
            return Err(corrupt("pool-domains binds a reserved pool"));
        }
        let value = match input.bytes(1)?[0] {
            BOUND => PoolDomain::Bound(
                DomainId::new(input.text()?).ok_or_else(|| corrupt("pool-domains domain is invalid"))?,
            ),
            CONFLICTING => PoolDomain::Conflicting,
            _ => return Err(corrupt("pool-domains entry has an unknown kind")),
        };
        let scope = Scope { cell, pool };
        // Stored records that disagree: refuse the pool across pools.
        match known.get(&scope) {
            Some(existing) if *existing != value => {
                known.insert(scope, PoolDomain::Conflicting);
            }
            Some(_) => {}
            None => {
                known.insert(scope, value);
            }
        }
    }
    if !input.0.is_empty() {
        return Err(corrupt("pool-domains has trailing entry bytes"));
    }
    Ok(known)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(pool: &str) -> Scope {
        Scope {
            cell: CellId::new("cell").unwrap(),
            pool: PoolId::new(pool).unwrap(),
        }
    }

    fn domain(name: &str) -> DomainId {
        DomainId::new(name).unwrap()
    }

    #[test]
    fn bindings_and_conflicts_survive_a_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let mut domains = PoolDomains::open(dir.path()).unwrap();
        assert_eq!(domains.get(&scope("p1")), None);
        domains.learn(&scope("p1"), &domain("d")).unwrap();
        domains.learn(&scope("p2"), &domain("d")).unwrap();
        domains.learn(&scope("p2"), &domain("e")).unwrap();
        // A reserved pool is never bound.
        domains.learn(&scope(PoolId::KEEPERS), &domain("d")).unwrap();
        drop(domains);

        let mut domains = PoolDomains::open(dir.path()).unwrap();
        assert_eq!(domains.get(&scope("p1")), Some(&PoolDomain::Bound(domain("d"))));
        assert_eq!(domains.get(&scope("p2")), Some(&PoolDomain::Conflicting));
        assert_eq!(domains.get(&scope(PoolId::KEEPERS)), None);
        // A conflict is final, and a binding is create-only.
        domains.learn(&scope("p2"), &domain("d")).unwrap();
        assert_eq!(domains.get(&scope("p2")), Some(&PoolDomain::Conflicting));
        domains.learn(&scope("p1"), &domain("d")).unwrap();
        assert_eq!(domains.get(&scope("p1")), Some(&PoolDomain::Bound(domain("d"))));
    }

    #[test]
    fn disagreeing_records_restore_as_conflicting_and_garbage_refuses() {
        let dir = tempfile::tempdir().unwrap();
        let mut body = Vec::new();
        body.extend_from_slice(&2u32.to_be_bytes());
        for name in ["d", "e"] {
            put(&mut body, "cell");
            put(&mut body, "p1");
            body.push(BOUND);
            put(&mut body, name);
        }
        publish(dir.path(), NAME, |file| {
            file.write_all(MAGIC)?;
            frame(file, &body)
        })
        .unwrap();
        let domains = PoolDomains::open(dir.path()).unwrap();
        assert_eq!(domains.get(&scope("p1")), Some(&PoolDomain::Conflicting));

        std::fs::write(dir.path().join(NAME), b"not a binding file").unwrap();
        assert!(PoolDomains::open(dir.path()).is_err());
    }
}
