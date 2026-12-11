//! Local fence for assigning new source positions after a directory renewal.

use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use logkeeper_contract::{Digest32, KeeperId, Scope, SourceIncarnation, root_digest};
use logkeeper_proto::KeeperLease;
use parking_lot::Mutex;

use super::durability::sync_directory;
use super::format::{Frame, corrupt, ensure_dir, frame, publish, read_frame, required_frame};

const MAGIC: &[u8; 8] = &super::format::store_magic(b"LKSLEAS");

pub(super) struct SourceLeases {
    dir: PathBuf,
    keeper: KeeperId,
    generation: u128,
    scopes: Mutex<HashMap<Scope, Arc<Mutex<LeaseSlot>>>>,
}

#[derive(Default)]
struct LeaseSlot {
    loaded: bool,
    state: Option<Numbering>,
}

struct Numbering {
    source: SourceIncarnation,
    permission: Permission,
}

enum Permission {
    Recovered,
    Observed,
    Active(Installed),
    Revoked,
    Failed,
}

struct Installed {
    lease: KeeperLease,
    ends: Instant,
    expired: bool,
}

impl SourceLeases {
    pub(super) fn initialize(store: &Path) -> io::Result<()> {
        ensure_dir(&store.join("advance-lease"))
    }

    pub(super) fn open(store: &Path, keeper: KeeperId, generation: u128) -> io::Result<Self> {
        let dir = store.join("advance-lease");
        if !dir.is_dir() {
            return Err(corrupt("missing source lease directory"));
        }
        sync_directory(&dir)?;
        Ok(Self {
            dir,
            keeper,
            generation,
            scopes: Mutex::default(),
        })
    }

    pub(super) fn recorded(&self, scope: &Scope) -> io::Result<Option<SourceIncarnation>> {
        let slot = self.slot(scope);
        let mut slot = slot.lock();
        Ok(self
            .load(&mut slot, scope)?
            .as_ref()
            .map(|state| state.source))
    }

    pub(super) fn observe(&self, scope: &Scope, source: SourceIncarnation) {
        let slot = self.slot(scope);
        let mut slot = slot.lock();
        if let Some(state) = &mut slot.state
            && state.source == source
            && matches!(state.permission, Permission::Recovered)
        {
            state.permission = Permission::Observed;
        }
    }

    pub(super) fn install(&self, scope: Scope, lease: KeeperLease, now_us: i64) -> io::Result<()> {
        if lease.member.incarnation == 0 {
            return Err(io::Error::other(crate::store::advance_error::AdvanceStoreError::Invalid(
                "source incarnation must be nonzero",
            )));
        }
        let now_ms = to_ms(now_us);
        if now_ms < lease.renewed_ms || !lease.assigns_at(now_ms) {
            return Err(expired());
        }
        let Some(ends) = Instant::now().checked_add(Duration::from_millis(
            lease
                .deadline_ms()
                .saturating_sub(lease.drift_ms)
                .saturating_sub(now_ms),
        )) else {
            return Err(expired());
        };
        let state = self.slot(&scope);
        let mut state = state.lock();
        let slot = self.load(&mut state, &scope)?;
        let source = lease.member;
        if let Some(prior) = slot {
            if prior.source.incarnation > source.incarnation {
                return Err(expired());
            }
            if prior.source == source {
                match &prior.permission {
                    Permission::Recovered | Permission::Revoked => return Err(expired()),
                    Permission::Active(active) => {
                        // Reinstalling the same renewal after wall clock
                        // rollback must preserve its monotonic deadline.
                        if active.lease == lease {
                            return Ok(());
                        }
                        if active.lease.renewed_ms >= lease.renewed_ms {
                            return Err(expired());
                        }
                    }
                    Permission::Observed => {}
                    Permission::Failed => unreachable!("failed lease publication"),
                }
            }
        }
        if slot.as_ref().is_none_or(|prior| prior.source != source)
            && let Err(error) = self.persist(&scope, source)
        {
            *slot = Some(Numbering {
                source,
                permission: Permission::Failed,
            });
            return Err(error);
        }
        *slot = Some(Numbering {
            source,
            permission: Permission::Active(Installed {
                lease,
                ends,
                expired: false,
            }),
        });
        Ok(())
    }

    pub(super) fn revoke(&self, scope: &Scope, source: SourceIncarnation) {
        let slot = self.slot(scope);
        let mut slot = slot.lock();
        if let Some(state) = &mut slot.state
            && state.source == source
            && !matches!(state.permission, Permission::Failed)
        {
            state.permission = Permission::Revoked;
        }
    }

    pub(super) fn current(&self, scope: &Scope, now_us: i64) -> io::Result<SourceIncarnation> {
        let slot = self.slot(scope);
        let mut slot = slot.lock();
        let Some(Numbering {
            permission: Permission::Active(installed),
            ..
        }) = &mut slot.state
        else {
            return Err(expired());
        };
        installed.expired |=
            Instant::now() >= installed.ends || !installed.lease.assigns_at(to_ms(now_us));
        if installed.expired {
            return Err(expired());
        }
        Ok(installed.lease.member)
    }

    pub(super) fn check(
        &self,
        scope: &Scope,
        source: SourceIncarnation,
        now_us: i64,
    ) -> io::Result<()> {
        if self.current(scope, now_us)? == source {
            Ok(())
        } else {
            Err(expired())
        }
    }

    fn slot(&self, scope: &Scope) -> Arc<Mutex<LeaseSlot>> {
        self.scopes.lock().entry(scope.clone()).or_default().clone()
    }

    fn load<'a>(
        &self,
        slot: &'a mut LeaseSlot,
        scope: &Scope,
    ) -> io::Result<&'a mut Option<Numbering>> {
        if !slot.loaded {
            slot.state = self.read(scope)?;
            slot.loaded = true;
        }
        if slot
            .state
            .as_ref()
            .is_some_and(|state| matches!(state.permission, Permission::Failed))
        {
            return Err(io::Error::other(
                "source lease publication failed, reopen keeper",
            ));
        }
        Ok(&mut slot.state)
    }

    fn read(&self, scope: &Scope) -> io::Result<Option<Numbering>> {
        let (binding, name) = lease_key(scope);
        let mut file = match File::open(self.dir.join(name)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut tag = [0; 8];
        if file.read_exact(&mut tag).is_err() || tag != *MAGIC {
            return Err(corrupt("unsupported source lease format"));
        }
        let bytes = required_frame(&mut file)?;
        let binding_width = binding.len();
        let Some((found, words)) = bytes.split_at_checked(binding_width) else {
            return Err(corrupt("missing source lease scope"));
        };
        let (words, tail) = words.as_chunks::<16>();
        let [keeper, generation, incarnation] = <[[u8; 16]; 3]>::try_from(words)
            .map_err(|_| corrupt("invalid source lease identity"))?
            .map(u128::from_be_bytes);
        if found != binding.as_slice()
            || !tail.is_empty()
            || keeper != self.keeper.0
            || generation != self.generation
            || incarnation == 0
            || !matches!(read_frame(&mut file)?, Frame::Eof)
        {
            return Err(corrupt("invalid source lease scope or store generation"));
        }
        let source = SourceIncarnation {
            keeper: self.keeper,
            incarnation,
        };
        Ok(Some(Numbering {
            source,
            permission: Permission::Recovered,
        }))
    }

    fn persist(&self, scope: &Scope, source: SourceIncarnation) -> io::Result<()> {
        let (binding, name) = lease_key(scope);
        let mut bytes = binding.to_vec();
        bytes.extend_from_slice(&source.keeper.0.to_be_bytes());
        bytes.extend_from_slice(&self.generation.to_be_bytes());
        bytes.extend_from_slice(&source.incarnation.to_be_bytes());
        publish(&self.dir, &name, |file| {
            file.write_all(MAGIC)?;
            frame(file, &bytes)
        })
    }
}

fn lease_key(scope: &Scope) -> (Digest32, String) {
    let mut bytes = b"logkeeper/source-lease/v1\0".to_vec();
    bytes.extend_from_slice(scope.cell.as_str().as_bytes());
    bytes.push(0);
    bytes.extend_from_slice(scope.pool.as_str().as_bytes());
    let digest = root_digest(&bytes);
    let name = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    (digest, name)
}

fn to_ms(at_us: i64) -> u64 {
    u64::try_from(at_us / 1_000).unwrap_or_default()
}

fn expired() -> io::Error {
    io::Error::other(crate::store::advance_error::AdvanceStoreError::Busy(
        "source incarnation has no current numbering lease",
    ))
}
