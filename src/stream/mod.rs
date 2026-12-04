//! Logkeeper: database logs of segments under a head register (SPEC r4,
//! Logkeeper (`IDEAL.md` §0). Contract: `logkeeper_contract::next::log`
//! (`docs/endgame/CONTRACT.md`).

pub mod durability;
pub mod log;
#[cfg(feature = "stream")]
pub mod metrics;
#[cfg(feature = "stream")]
pub mod transport;

/// The keeper wire moved to `logkeeper-proto` (frames, codec: `logkeeper_proto::kwire`)
/// and `logkeeper-net` (`Transport`, frame I/O). This path is kept only for
/// what RTDB names, until wave 5 (`docs/CRATE-GRAPH.md` §10.9).
pub mod kwire {
    pub use logkeeper_net::Transport;
}
