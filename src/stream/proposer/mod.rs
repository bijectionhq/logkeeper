//! Proposer machines over the kernel wire: one segment's seal, holder and
//! observation, composed into a virtual log by `chain`.

pub(crate) mod access;
pub(crate) mod chain;
pub(crate) mod create;
pub(crate) mod driver;
pub(crate) mod holder;
pub(crate) mod observe;
pub(crate) mod outcome;
pub(crate) mod read;
pub(crate) mod seal;
mod ticket;
pub(crate) mod watch;

/// The kernel driver keeps refusals as votes until the operation can classify
/// the whole round. Transport `Busy` has no definite contract outcome.
fn kernel_service_refusal(
    refusal: super::kwire::Refusal,
) -> Option<super::keeper::kernel::KReply<bytes::Bytes>> {
    use super::{keeper::kernel::KReply, kwire::Refusal};

    match refusal {
        Refusal::Unauthorized => Some(KReply::Unauthorized),
        Refusal::NotFound => Some(KReply::Gone),
        _ => None,
    }
}
