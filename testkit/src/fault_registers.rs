use bytes::Bytes;
use logkeeper::{Condition, MemoryRegisters, Objects, RegisterError, Tag};
use logkeeper_contract::BoxFuture;
use parking_lot::Mutex;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegisterFaults {
    /// Refuse this many puts without applying them.
    pub busy: u32,
    /// Apply this many successful puts but answer `Ambiguous`.
    pub ambiguous: u32,
}

/// In-memory registers with test-controlled write outcomes.
#[derive(Default)]
pub struct FaultRegisters {
    inner: MemoryRegisters,
    faults: Mutex<RegisterFaults>,
    writes: tokio::sync::Mutex<()>,
}

impl FaultRegisters {
    pub fn fault(&self, faults: RegisterFaults) {
        *self.faults.lock() = faults;
    }

    pub fn keys(&self) -> Vec<String> {
        self.inner.keys()
    }
}

impl Objects for FaultRegisters {
    fn get<'a>(
        &'a self,
        key: &'a str,
    ) -> BoxFuture<'a, Result<Option<(Bytes, Tag)>, RegisterError>> {
        self.inner.get(key)
    }

    fn put_if<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        condition: Condition,
    ) -> BoxFuture<'a, Result<Tag, RegisterError>> {
        Box::pin(async move {
            let _write = self.writes.lock().await;
            {
                let mut faults = self.faults.lock();
                if faults.busy > 0 {
                    faults.busy -= 1;
                    return Err(RegisterError::Busy);
                }
            }

            let tag = self.inner.put_if(key, bytes, condition).await?;
            let mut faults = self.faults.lock();
            if faults.ambiguous > 0 {
                faults.ambiguous -= 1;
                return Err(RegisterError::Ambiguous);
            }
            Ok(tag)
        })
    }
}
