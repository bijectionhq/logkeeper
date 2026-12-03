//! The fork cap (CONTRACT §3, `ForkBasis::cap`): part of the log id,
//! checked for shape only, carried unchanged by every `Extend` and reported
//! by `View::fork`.

use journal_contract::{
    Epoch, ForkBasis, Journal, Lsn, Placement, Reader, StreamId,
    next::{Genesis as Root, Mode},
};

use super::{Cluster, claim, first_segment};
use crate::stream::Body;

fn forked(cluster: &Cluster, nonce: u128, cap: Option<i64>) -> Root {
    let root = cluster.root(nonce);
    let mut spec = root.spec().clone();
    spec.fork = Some(ForkBasis {
        parent: StreamId(0x5eed),
        at: Lsn(1),
        image: [0x1a; 32],
        cap,
    });
    Root::new(root.journal(), spec)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_capped_fork_basis_is_carried_by_extend_and_reported() {
    let cluster = Cluster::start().await;
    let (writer, _) = cluster.session(61);
    // Keepers check only the shape: a negative cap is admitted.
    let cap = Some(-1_234_567);
    let root = forked(&cluster, 61, cap);
    let basis = root.spec().fork;
    let log = Journal::create(&writer, root.clone()).await.unwrap();
    assert_eq!(log, root.stream_id());
    assert_ne!(log, forked(&cluster, 61, None).stream_id());
    assert_eq!(first_segment(&cluster, log).await.fork, basis);

    assert_eq!(claim(&writer, log, 1).await, Ok(Lsn(0)));
    assert_eq!(
        Journal::append(&writer, log, Epoch(1), Lsn(1), vec![Body::plain(&b"a"[..])]).await,
        Ok(Lsn(1))
    );
    let placement = Placement {
        journal: cluster.journal,
        writer_scope: cluster.scope.clone(),
        reader_scope: cluster.scope.clone(),
    };
    assert_eq!(
        Journal::extend(&writer, log, Epoch(1), placement).await,
        Ok(Lsn(1))
    );
    let (reader, _) = cluster.session(62);
    for mode in [Mode::Linearizable, Mode::Acknowledged] {
        let view = Reader::head(&reader, log, mode).await.unwrap();
        assert_eq!(view.fork, basis);
        assert_eq!(view.fork.unwrap().cap, cap);
    }
    // The uncapped basis is another log.
    let uncapped = forked(&cluster, 61, None);
    let other = Journal::create(&writer, uncapped.clone()).await.unwrap();
    assert_ne!(other, log);
    let view = Reader::head(&reader, other, Mode::Acknowledged).await.unwrap();
    assert_eq!(view.fork.unwrap().cap, None);
}
