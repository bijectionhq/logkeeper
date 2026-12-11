use std::fmt;
use std::sync::Arc;

use logkeeper_contract::{
    CellId, IdentitySignature, IdentitySigner, IdentityVerifier, KeeperId, SignKind, Zone,
};

/// The immutable identity and trust roots of one keeper.
#[derive(Clone)]
pub struct KeeperIdentity {
    keeper: KeeperId,
    zone: Zone,
    cell: Option<CellId>,
    trust: Trust,
}

#[derive(Clone)]
enum Trust {
    Unsigned,
    Signed {
        signer: Arc<dyn IdentitySigner>,
        verifier: Arc<dyn IdentityVerifier>,
    },
}

impl KeeperIdentity {
    /// An embedded keeper without signing or predecessor-verification keys.
    pub fn unsigned(keeper: KeeperId, zone: Zone, cell: Option<CellId>) -> Self {
        Self {
            keeper,
            zone,
            cell,
            trust: Trust::Unsigned,
        }
    }

    /// The signer supplies the keeper ID. The cell scopes witness and feed reads.
    pub fn signed(
        zone: Zone,
        cell: Option<CellId>,
        signer: Arc<dyn IdentitySigner>,
        verifier: Arc<dyn IdentityVerifier>,
    ) -> Self {
        Self {
            keeper: KeeperId(signer.node().0),
            zone,
            cell,
            trust: Trust::Signed { signer, verifier },
        }
    }

    pub(crate) fn keeper(&self) -> KeeperId {
        self.keeper
    }

    pub(crate) fn zone(&self) -> &Zone {
        &self.zone
    }

    pub(crate) fn cell(&self) -> Option<&CellId> {
        self.cell.as_ref()
    }

    pub(crate) fn signer(&self) -> Option<&dyn IdentitySigner> {
        match &self.trust {
            Trust::Unsigned => None,
            Trust::Signed { signer, .. } => Some(signer.as_ref()),
        }
    }

    pub(crate) fn verifier(&self) -> &dyn IdentityVerifier {
        match &self.trust {
            Trust::Unsigned => &NoIdentities,
            Trust::Signed { verifier, .. } => verifier.as_ref(),
        }
    }
}

impl fmt::Debug for KeeperIdentity {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KeeperIdentity")
            .field("keeper", &self.keeper)
            .field("zone", &self.zone)
            .field("cell", &self.cell)
            .field("signed", &self.signer().is_some())
            .finish()
    }
}

struct NoIdentities;

impl IdentityVerifier for NoIdentities {
    fn verify_node(
        &self,
        _: logkeeper_contract::NodeId,
        _: &CellId,
        _: &logkeeper_contract::PoolId,
        _: u64,
        _: logkeeper_contract::SignKind,
        _: &[u8],
        _: &logkeeper_contract::IdentitySignature,
    ) -> bool {
        false
    }

    fn verify_identity(
        &self,
        _: KeeperId,
        _: u64,
        _: SignKind,
        _: &[u8],
        _: &IdentitySignature,
    ) -> bool {
        false
    }
}
