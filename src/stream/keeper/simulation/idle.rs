use std::{
    io,
    pin::pin,
    sync::{Arc, mpsc},
    time::Duration,
};

use bytes::Bytes;
use futures::poll;
use journal_history::{
    Digest, LinkIndex,
    attest::{RosterEntry, stamp::Stamp},
    kernel::{Guard, Tenure},
};
use parking_lot::Mutex;
use tokio::sync::oneshot;

use super::repair::takeover::{QUIET, ballot, genesis};
use crate::stream::{
    keeper::{
        engine::{Caller, HistoryKeys, KernelKeeper, KernelKeeperConfig, Outputs},
        kernel::IdentityClass,
    },
    kwire::{JoinRole, KReply, KRequest, Reply, Request},
};

struct Pause {
    entered: oneshot::Sender<()>,
    resume: mpsc::Receiver<()>,
}

struct KeeperOutputs {
    pause: Mutex<Option<Pause>>,
    sample_idle_once_per_round: bool,
}

impl Outputs for KeeperOutputs {
    fn stamp(&self, _: Digest) -> Option<Stamp> {
        None
    }

    fn enrollment(&self) -> Option<(RosterEntry, [u8; 64])> {
        None
    }

    fn history_keys(&self) -> Option<&HistoryKeys> {
        let pause = self.pause.lock().take();
        if let Some(pause) = pause {
            pause.entered.send(()).expect("simulation awaits the pause");
            pause
                .resume
                .recv_timeout(Duration::from_secs(30))
                .expect("simulation releases the round after queuing both Promises");
        }
        None
    }

    fn sample_idle_once_per_round(&self) -> bool {
        self.sample_idle_once_per_round
    }
}

async fn competing_promises(sample_idle_once_per_round: bool) -> io::Result<KReply<Bytes>> {
    let root = tempfile::tempdir()?;
    let writer = || Caller {
        identity: [7; 32],
        class: IdentityClass::Writer,
    };
    let repairer = Caller {
        identity: [8; 32],
        class: IdentityClass::Repairer,
    };
    let genesis = genesis();
    let member = genesis.members[0].0;
    let stream = genesis.stream_id().unwrap();
    let request = |kernel| Request::kernel(stream, kernel);
    let promise = |b| {
        request(KRequest::Promise {
            b,
            guard: Guard::None,
        })
    };
    let outputs = Arc::new(KeeperOutputs {
        pause: Mutex::new(None),
        sample_idle_once_per_round,
    });
    let (keeper, run) = KernelKeeper::enroll(
        &root.path().join("identity"),
        &root.path().join("data"),
        KernelKeeperConfig {
            keeper: member.keeper,
            key: member.key,
            reserve_bytes: 0,
        },
        outputs.clone(),
    )
    .await?;
    let joined = keeper
        .call(
            writer(),
            request(KRequest::Join {
                genesis,
                role: JoinRole::Create,
            }),
        )
        .await
        .unwrap();
    assert_eq!(joined, Reply::kernel(KReply::Joined));
    let initial = keeper
        .call(writer(), promise(ballot(1, 7, Tenure::Writer)))
        .await
        .unwrap();
    assert!(matches!(
        initial,
        Reply::Kernel {
            kernel: KReply::Promised { .. },
            ..
        }
    ));
    tokio::time::advance(Duration::from_millis(QUIET)).await;

    let (observed, granted, custody) = {
        // Pause the keeper before releasing a read-only round. While it is
        // paused, queue the writer and repairer in order for its next receive.
        let (entered, paused) = oneshot::channel();
        let (release, resume) = mpsc::channel();
        *outputs.pause.lock() = Some(Pause { entered, resume });
        let mut observe = pin!(keeper.call(
            writer(),
            request(KRequest::Observe {
                b: None,
                after_link: LinkIndex(0),
            }),
        ));
        tokio::select! {
            outcome = observe.as_mut() => panic!("Observe escaped the pause: {outcome:?}"),
            entered = paused => entered.expect("keeper paused before releasing Observe"),
        }

        let mut grant = pin!(keeper.call(writer(), promise(ballot(2, 7, Tenure::Writer))));
        let mut custody = pin!(keeper.call(repairer, promise(ballot(3, 8, Tenure::Custody))));
        assert!(poll!(grant.as_mut()).is_pending());
        assert!(poll!(custody.as_mut()).is_pending());
        release
            .send(())
            .expect("keeper resumes to receive both Promises");
        tokio::join!(observe, grant, custody)
    };
    drop(keeper);
    run.await.unwrap()?;

    assert!(matches!(
        observed.unwrap(),
        Reply::Kernel { kernel: KReply::Observed { idle_ms, .. }, .. } if idle_ms >= QUIET
    ));
    assert!(matches!(
        granted.unwrap(),
        Reply::Kernel {
            kernel: KReply::Promised { .. },
            ..
        }
    ));
    let Reply::Kernel { kernel, .. } = custody.unwrap() else {
        panic!("expected a kernel reply to the Custody Promise");
    };
    Ok(kernel)
}

#[tokio::test(start_paused = true)]
async fn control_nd21() -> io::Result<()> {
    let check = |custody| match custody {
        KReply::Active { quiet_ms: QUIET } => Ok(()),
        other => Err(other),
    };
    assert_eq!(check(competing_promises(false).await?), Ok(()));

    let mutated = check(competing_promises(true).await?);
    assert!(
        matches!(mutated, Err(KReply::Promised { .. })),
        "expected the same-round activity check to reject the mutant's grant: {mutated:?}",
    );
    Ok(())
}
