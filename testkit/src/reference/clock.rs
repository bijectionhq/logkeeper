use logkeeper_contract::{BoxFuture, Clock, ReadResult, Refusal, Scope, SignedWitness, Witnessed};

use super::{MemoryLog, members};

impl MemoryLog {
    fn witness<'a>(
        &'a self,
        scope: &'a Scope,
        nonce: [u8; 32],
    ) -> BoxFuture<'a, ReadResult<Witnessed>> {
        Box::pin(async move {
            if scope.cell != self.cell {
                return Err(Refusal::NotInScope);
            }
            let world = self.lock();
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX));
            let answers = members()
                .iter()
                .map(|m| {
                    let signer = world.signers.get(&m.keeper).ok_or(Refusal::Unreachable)?;
                    SignedWitness::sign(signer, &scope.cell, &m.zone, now, &nonce)
                        .map_err(|_| Refusal::Unreachable)
                })
                .collect::<ReadResult<Vec<_>>>()?;
            Ok(Witnessed::of(answers))
        })
    }
}

impl Clock for MemoryLog {
    fn witness<'a>(&'a self, scope: &'a Scope, nonce: [u8; 32]) -> BoxFuture<'a, ReadResult<Witnessed>> {
        MemoryLog::witness(self, scope, nonce)
    }
}
