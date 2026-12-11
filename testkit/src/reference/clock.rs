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
            let answers = members()
                .iter()
                .map(|m| {
                    let signer = world.signers.get(&m.keeper).ok_or(Refusal::Unreachable)?;
                    // Each keeper's clock (the `set_time` and `skew` test hooks).
                    let now = world.hooks.keeper_micros(m.keeper);
                    SignedWitness::sign(signer, &scope.cell, &m.zone, now, &nonce)
                        .map_err(|_| Refusal::Unreachable)
                })
                .collect::<ReadResult<Vec<_>>>()?;
            Ok(Witnessed::of(answers))
        })
    }
}

impl Clock for MemoryLog {
    fn witness<'a>(
        &'a self,
        scope: &'a Scope,
        nonce: [u8; 32],
    ) -> BoxFuture<'a, ReadResult<Witnessed>> {
        MemoryLog::witness(self, scope, nonce)
    }

    fn bounded_time<'a>(&'a self, scope: &'a Scope) -> BoxFuture<'a, ReadResult<Witnessed>> {
        // The reference answers this operation with a fresh round.
        MemoryLog::witness(self, scope, [0; 32])
    }
}
