use logkeeper_contract::Zone;
use logkeeper_contract::{
    BoxFuture, Clock, KeeperId, MAX_WITNESS_STEP, Member, QUORUM, ReadResult, Refusal, Scope,
    SignedWitness, TimeWitness, WITNESS_DRIFT_PPM, Witnessed,
};
use logkeeper_law as law;
use logkeeper_proto::{SegRefusal, SegReply, SegRequest};
use tokio::time::Instant;

use super::{Log, WitnessClock, rank_score};

/// Keepers asked per witness zone at most: the first, and a second if the
/// first's answer fails (S3).
const PER_ZONE: usize = 2;

fn micros(duration: std::time::Duration) -> u64 {
    u64::try_from(duration.as_micros()).unwrap_or(u64::MAX)
}

/// S3: the keepers a witness asks, by rendezvous on `(node, nonce)`: the
/// first `QUORUM + 1` zones by `h(node, nonce, zone)`, and in each its first
/// two keepers by `h(node, nonce, keeper)`, in the order they are asked.
pub(crate) fn witness_picks(members: &[Member], node: u128, nonce: &[u8; 32]) -> Vec<Vec<Member>> {
    let node = node.to_be_bytes();
    let mut zones: Vec<&Zone> = members.iter().map(|m| &m.zone).collect();
    zones.sort_unstable();
    zones.dedup();
    let zone_scores: Vec<u64> = zones
        .iter()
        .map(|zone| rank_score(&[&node, nonce, zone.as_str().as_bytes()]))
        .collect();
    let mut zones_taken = vec![false; zones.len()];
    let mut picks = Vec::with_capacity(QUORUM + 1);
    while picks.len() < QUORUM + 1 {
        let Some(z) = law::rendezvous_best(&zone_scores, &zones_taken) else {
            break;
        };
        zones_taken[z] = true;
        let in_zone: Vec<&Member> = members.iter().filter(|m| &m.zone == zones[z]).collect();
        let scores: Vec<u64> = in_zone
            .iter()
            .map(|m| rank_score(&[&node, nonce, &m.keeper.0.to_be_bytes()]))
            .collect();
        let mut taken = vec![false; in_zone.len()];
        let mut asked = Vec::with_capacity(PER_ZONE);
        while asked.len() < PER_ZONE {
            let Some(k) = law::rendezvous_best(&scores, &taken) else {
                break;
            };
            taken[k] = true;
            asked.push(in_zone[k].clone());
        }
        picks.push(asked);
    }
    picks
}

impl WitnessClock {
    /// Keeper-witnessed wall time for `scope.cell`, with no write and no
    /// segment: one fresh round to `QUORUM + 1` zones of the node's keepers,
    /// one keeper each, and a second keeper in a zone whose first answer
    /// fails, picked by rendezvous on `(node, nonce)` ([`witness_picks`]): at
    /// most `2 × (QUORUM + 1)` requests whatever the size of the cell
    /// (SCALE-v1 S3). An answer counts only if it verifies for
    /// `(scope.cell, nonce)` under the keeper's identity and names the
    /// keeper and zone listed. Answers more than `MAX_WITNESS_STEP` above
    /// their median are dropped ([`Witnessed::inliers`]); the rest must span
    /// [`QUORUM`] distinct zones, else `Unreachable` (or `NotInScope` if a
    /// keeper refused the cell), and `lo`/`hi` are their min/max. Never
    /// reused: every answer is signed over the caller's `nonce`.
    pub async fn witness(&self, scope: &Scope, nonce: [u8; 32]) -> ReadResult<Witnessed> {
        let members = self.io.keepers.lock().members();
        let picks = witness_picks(&members, self.io.port.node().0, &nonce);
        let sent_at = Instant::now();
        let zones = futures::future::join_all(picks.iter().map(|asked| async move {
            let mut refused = false;
            for member in asked {
                let request = SegRequest::Witness {
                    cell: scope.cell.clone(),
                    nonce,
                };
                match self.io.call(member.keeper, request).await {
                    Ok(SegReply::Witnessed(answer))
                        if answer.keeper == member.keeper
                            && answer.zone == member.zone
                            && answer.verifies(&scope.cell, &nonce, self.verifier.as_ref()) =>
                    {
                        return (Some(answer), refused);
                    }
                    Ok(SegReply::Refused(SegRefusal::NotInScope)) => refused = true,
                    _ => {}
                }
            }
            (None, refused)
        }))
        .await;
        let mut answers: Vec<SignedWitness> = Vec::new();
        let mut refused = false;
        for (answer, zone_refused) in zones {
            refused |= zone_refused;
            if let Some(answer) = answer {
                if !answers.iter().any(|a| a.keeper == answer.keeper) {
                    answers.push(answer);
                }
            }
        }
        if Witnessed::zones(&Witnessed::inliers(&answers)) >= QUORUM {
            let witnessed = Witnessed::of(answers);
            if scope.cell == self.cell {
                self.note_time(witnessed.clone(), sent_at);
            }
            Ok(witnessed)
        } else if refused {
            Err(Refusal::NotInScope)
        } else {
            Err(Refusal::Unreachable)
        }
    }

    /// Keeper-witnessed time for `scope.cell` with no caller nonce (S3): the
    /// latest witnessed interval of this node's cell (a witness round's, or
    /// a writer's append acks'), reused while at most
    /// [`LogConfig::witness_reuse`](super::LogConfig::witness_reuse) old and
    /// widened at both ends by the local monotonic time elapsed and its
    /// drift bound ([`law::witness_reuse`]: `lo` down, `hi` up, never wider
    /// than `MAX_WITNESS_STEP`); else a fresh [`Log::witness`] under a random
    /// nonce. At most one round per `witness_reuse` while it is called. The
    /// result carries the anchoring round's answers, if any, and is not
    /// checkable against a caller's nonce.
    pub async fn bounded_time(&self, scope: &Scope) -> ReadResult<Witnessed> {
        if scope.cell == self.cell {
            if let Some(reused) = self.reused_time() {
                return Ok(reused);
            }
        }
        let mut nonce = [0u8; 32];
        nonce[..16].copy_from_slice(&uuid::Uuid::new_v4().into_bytes());
        nonce[16..].copy_from_slice(&uuid::Uuid::new_v4().into_bytes());
        self.witness(scope, nonce).await
    }

    fn reused_time(&self) -> Option<Witnessed> {
        let (at, anchor) = self.time.lock().clone()?;
        let window = law::witness_reuse(
            anchor.time.lo,
            anchor.time.hi,
            micros(Instant::now().saturating_duration_since(at)),
            micros(self.io.config.witness_reuse),
            WITNESS_DRIFT_PPM,
            micros(MAX_WITNESS_STEP),
        )?;
        Some(Witnessed {
            time: TimeWitness {
                lo: window.lo,
                hi: window.hi,
                acks: anchor.time.acks,
            },
            answers: anchor.answers,
        })
    }

    /// Records `witnessed`, read in a round sent at `sent_at`, as the
    /// interval [`Log::bounded_time`] reuses. It is anchored when the round
    /// ended, with `hi` first raised by the round's duration: every reading
    /// was taken between the send and now, so the interval still bounds the
    /// keepers' time from now on.
    pub(crate) fn note_time(&self, mut witnessed: Witnessed, sent_at: Instant) {
        let at = Instant::now();
        let round = i64::try_from(micros(at.saturating_duration_since(sent_at))).unwrap_or(i64::MAX);
        witnessed.time.hi = witnessed.time.hi.saturating_add(round);
        *self.time.lock() = Some((at, witnessed));
    }

    /// Records a writer's append acks (`(keeper, wall µs)` of distinct
    /// members, so distinct zones) as a reusable interval, when at least
    /// [`QUORUM`] of them are inliers by the witness median rule: writers
    /// that already have keeper time from their acks spare the cell a
    /// witness round (S3). Unsigned: [`Log::bounded_time`] only.
    pub(crate) fn note_acks(&self, acks: &[(KeeperId, i64)], sent_at: Instant) {
        let times: Vec<i64> = acks.iter().map(|(_, t)| *t).collect();
        let max_step = i64::try_from(micros(MAX_WITNESS_STEP)).unwrap_or(i64::MAX);
        let Some(inliers) = law::witness_inliers(&times, max_step) else {
            return;
        };
        let kept: Vec<(KeeperId, i64)> = acks
            .iter()
            .zip(inliers.keep)
            .filter(|(_, keep)| *keep)
            .map(|(ack, _)| *ack)
            .collect();
        if kept.len() < QUORUM {
            return;
        }
        self.note_time(
            Witnessed {
                time: TimeWitness::of(kept),
                answers: Vec::new(),
            },
            sent_at,
        );
    }
}

impl Log {
    pub async fn witness(&self, scope: &Scope, nonce: [u8; 32]) -> ReadResult<Witnessed> {
        self.clock.witness(scope, nonce).await
    }

    pub async fn bounded_time(&self, scope: &Scope) -> ReadResult<Witnessed> {
        self.clock.bounded_time(scope).await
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

    fn bounded_time<'a>(&'a self, scope: &'a Scope) -> BoxFuture<'a, ReadResult<Witnessed>> {
        Box::pin(Log::bounded_time(self, scope))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members(n: u128, zones: u128) -> Vec<Member> {
        (1..=n)
            .map(|k| Member {
                keeper: KeeperId(k),
                zone: Zone::new(format!("z{}", k % zones)).unwrap(),
            })
            .collect()
    }

    /// S3: `QUORUM + 1` distinct zones, at most two keepers each, all from
    /// that zone, whatever the size of the cell; a cell of fewer zones is
    /// asked in all of them.
    #[test]
    fn witness_picks_are_bounded_and_zone_distinct() {
        for (n, zones) in [(10u128, 3u128), (1_000, 3), (1_000, 7), (2, 2)] {
            let cell = members(n, zones);
            for seed in 0..20u8 {
                let picks = witness_picks(&cell, 9, &[seed; 32]);
                assert_eq!(picks.len(), (QUORUM + 1).min(usize::try_from(zones).unwrap()));
                let mut seen = std::collections::HashSet::new();
                for asked in &picks {
                    assert!(!asked.is_empty() && asked.len() <= PER_ZONE);
                    assert!(asked.iter().all(|m| m.zone == asked[0].zone));
                    assert!(seen.insert(asked[0].zone.clone()));
                    if asked.len() == 2 {
                        assert_ne!(asked[0].keeper, asked[1].keeper);
                    }
                }
                assert_eq!(picks, witness_picks(&cell, 9, &[seed; 32]), "deterministic");
            }
        }
        // Another nonce or another node spreads the load.
        let cell = members(1_000, 3);
        let firsts: std::collections::HashSet<KeeperId> = (0..20u8)
            .map(|seed| witness_picks(&cell, 9, &[seed; 32])[0][0].keeper)
            .collect();
        assert!(firsts.len() > 10);
    }
}
