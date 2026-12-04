use logkeeper_contract::{BoxFuture, Clock, QUORUM, ReadResult, Refusal, Scope, SignedWitness, Witnessed};
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};

use super::Log;

impl Log {
    /// Keeper-witnessed wall time for `scope.cell`, with no write and no
    /// segment: one round to every keeper the directory lists. An answer
    /// counts only if it verifies for `(scope.cell, nonce)` under the
    /// keeper's identity and names the keeper and zone listed. Answers more
    /// than `MAX_WITNESS_STEP` above their median are dropped
    /// ([`Witnessed::inliers`]); the rest must span [`QUORUM`] distinct
    /// zones, and `lo`/`hi` are their min/max.
    pub async fn witness(&self, scope: &Scope, nonce: [u8; 32]) -> ReadResult<Witnessed> {
        let members = self.inner.keepers.lock().members.clone();
        let replies = futures::future::join_all(members.iter().map(|member| async move {
            let request = SegRequest::Witness {
                cell: scope.cell.clone(),
                nonce,
            };
            (member, self.call(member.keeper, request).await)
        }))
        .await;
        let mut answers: Vec<SignedWitness> = Vec::new();
        let mut refused = false;
        for (member, reply) in replies {
            match reply {
                Ok(SegReply::Witnessed(answer))
                    if answer.keeper == member.keeper
                        && answer.zone == member.zone
                        && !answers.iter().any(|a| a.keeper == answer.keeper)
                        && answer.verifies(&scope.cell, &nonce, self.verifier()) =>
                {
                    answers.push(answer);
                }
                Ok(SegReply::Refused(SegRefusal::NotInScope)) => refused = true,
                _ => {}
            }
        }
        if Witnessed::zones(&Witnessed::inliers(&answers)) >= QUORUM {
            Ok(Witnessed::of(answers))
        } else if refused {
            Err(Refusal::NotInScope)
        } else {
            Err(Refusal::Unreachable)
        }
    }
}

impl Clock for Log {
    fn witness<'a>(
        &'a self,
        scope: &'a Scope,
        nonce: [u8; 32],
    ) -> BoxFuture<'a, ReadResult<Witnessed>> {
        Box::pin(Log::witness(self, scope, nonce))
    }
}
