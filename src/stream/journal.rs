//! The journal chain's genesis and roster entries (`writer-driven-endgame.md`,
//! sections 4.1 and 12.2).
//!
//! `logkeeper journal init` asks three keepers in distinct zones for
//! their roster entries. Each answers `Enrollment` with its newest history
//! key, its attestation key and its zone, and signs its admission over that
//! member. The anchor is the journal genesis those three entries form under a
//! fresh `JournalId`; init creates the journal stream on them and writes the
//! anchor. Later keepers join the roster with `journal enroll`.

use std::{collections::BTreeSet, io, time::Duration};

use journal_history::{
    Anchor, Enrolled, JournalChain, JournalId, Member, Roster, Signer, Statement, sign_round,
};

use super::wire::{KeeperId, Refusal, Reply, Request, Transport};
use super::{repair, transport, writer::Writer};

const POSSESSION_DOMAIN: &[u8] = b"logkeeper/possession\0";

fn possession_message(keeper: KeeperId, key: &[u8; 32]) -> Vec<u8> {
    [POSSESSION_DOMAIN, &keeper.0.to_be_bytes(), key].concat()
}

/// Prove possession of this keeper's enrollment key to the journal tool.
pub fn sign_possession(keeper: KeeperId, signer: &Signer) -> [u8; 64] {
    signer.sign(&possession_message(keeper, &signer.public_key()))
}

/// Check possession against the keeper and history key named in enrollment.
pub fn verify_possession(keeper: KeeperId, key: &[u8; 32], signature: &[u8; 64]) -> bool {
    journal_history::verify_signature(key, &possession_message(keeper, key), signature)
}

/// What a keeper signs to show that it holds the history key of the member
/// it enrolls: its admission before the journal's first link.
pub fn admission(member: Member) -> Statement {
    Statement::Admission {
        previous: [0; 32],
        member,
    }
}

/// A keeper's answer to `Enrollment`: `signer` is its newest history key.
pub fn enrollment(
    keeper: KeeperId,
    signer: &Signer,
    attestation: Option<[u8; 32]>,
    zone: &str,
) -> io::Result<Reply> {
    if zone.is_empty() || zone.len() > u8::MAX as usize {
        return Err(invalid("a keeper zone has 1 to 255 bytes"));
    }
    let member = Member {
        keeper,
        key: signer.public_key(),
        attestation,
    };
    let admission = sign_round(signer, keeper, &[admission(member)]).remove(0);
    Ok(Reply::Enrollment {
        enrolled: Enrolled {
            member,
            zone: zone.to_owned(),
        },
        admission,
    })
}

/// The roster entry `keeper` serves, once its admission verifies under the
/// key it names.
pub async fn enrolled(transport: &dyn Transport, keeper: KeeperId) -> io::Result<Enrolled> {
    match transport.call(keeper, Request::Enrollment).await {
        Ok(Reply::Enrollment {
            enrolled,
            admission: share,
        }) => {
            let member = enrolled.member;
            if member.keeper != keeper
                || share.keeper != keeper
                || share.verify(&admission(member), &member.key).is_err()
            {
                return Err(invalid("a keeper's enrollment does not verify"));
            }
            Ok(enrolled)
        }
        Ok(Reply::Refused(refusal)) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("keeper refused its enrollment: {refusal:?}"),
        )),
        Ok(reply) => Err(invalid(&format!("unexpected enrollment reply {reply:?}"))),
        Err(error) => Err(io::Error::other(format!("{error:?}"))),
    }
}

/// A fresh journal identity.
pub fn new_journal_id() -> JournalId {
    loop {
        let id = uuid::Uuid::new_v4().as_u128();
        if id != 0 {
            return JournalId(id);
        }
    }
}

/// Builds the journal `journal` from three keepers in distinct zones: their roster
/// entries form the anchor, and the journal stream is created on all three.
/// Retries each keeper until `deadline` passes, so keepers may still be
/// starting.
pub async fn init(
    transport: &dyn Transport,
    keepers: [KeeperId; 3],
    journal: JournalId,
    deadline: Duration,
) -> io::Result<Anchor> {
    let until = tokio::time::Instant::now() + deadline;
    let mut members = Vec::with_capacity(3);
    for keeper in keepers {
        members.push(retry(until, || enrolled(transport, keeper)).await?);
    }
    let members: [Enrolled; 3] = members.try_into().expect("three members");
    if members
        .iter()
        .map(|e| &e.zone)
        .collect::<BTreeSet<_>>()
        .len()
        != 3
    {
        return Err(invalid("journal init requires three distinct keeper zones"));
    }
    let anchor = Anchor::new(journal, members)
        .map_err(|error| invalid(&format!("the keepers form no anchor: {error}")))?;
    for keeper in keepers {
        retry(until, || create(transport, keeper, &anchor)).await?;
    }
    Ok(anchor)
}

/// Certify one capacity addition against the pinned journal. The staged URL
/// must cover the current roster plus exactly this keeper. An exact retry of a
/// committed enrollment succeeds without writing a second link.
pub async fn enroll_capacity(
    config: &repair::Config,
    keeper: KeeperId,
    expected_zone: &str,
) -> io::Result<()> {
    let entries = transport::journal_url_entries(&config.journal_url)?;
    let ids: BTreeSet<_> = entries.iter().map(|(id, _)| *id).collect();
    let addresses: BTreeSet<_> = entries.iter().map(|(_, address)| address).collect();
    if entries.len() > 9 || addresses.len() != entries.len() || !ids.contains(&keeper) {
        return Err(invalid(
            "capacity enrollment requires a unique staged route per keeper, including the candidate (at most nine)",
        ));
    }
    let (routes, writer, _) = config.open()?;
    transport::discover(&config.journal_url, &config.tls, Duration::from_secs(5)).await?;
    let candidate = enrolled(&*routes, keeper).await?;
    if candidate.zone != expected_zone {
        return Err(invalid(&format!(
            "candidate reported zone {:?}, expected {expected_zone:?}",
            candidate.zone
        )));
    }

    let roster = certified_roster(&writer).await?;
    let mut expected_ids: BTreeSet<_> = roster.iter().map(|entry| entry.member.keeper).collect();
    expected_ids.insert(keeper);
    if ids != expected_ids {
        return Err(invalid(
            "staged routes must name the full certified roster plus the candidate",
        ));
    }
    if let Some(current) = roster.get(keeper) {
        return if current == &candidate {
            Ok(())
        } else {
            Err(invalid(
                "capacity enrollment cannot change an existing keeper's keys or zone",
            ))
        };
    }

    let bootstrap = writer.anchor().roster();
    if !bootstrap.iter().any(|entry| entry.zone == candidate.zone)
        || roster
            .iter()
            .filter(|entry| entry.zone == candidate.zone)
            .count()
            >= 3
    {
        return Err(invalid(
            "capacity enrollment requires a bootstrap zone with fewer than three enrolled keepers",
        ));
    }
    writer
        .enroll(candidate.member, candidate.zone.clone())
        .await
        .map_err(io::Error::other)?;
    let committed = certified_roster(&writer).await?;
    if committed.get(keeper) != Some(&candidate)
        || !roster
            .iter()
            .all(|entry| committed.get(entry.member.keeper) == Some(entry))
        || committed.len() != ids.len()
    {
        return Err(invalid(
            "the certified roster differs from the staged enrollment",
        ));
    }
    Ok(())
}

async fn certified_roster(writer: &Writer) -> io::Result<Roster> {
    let anchor = writer.anchor();
    let (authority, _) = writer
        .verified_authority(anchor.stream())
        .await
        .map_err(io::Error::other)?;
    let mut journal = JournalChain::new(anchor);
    for link in &authority.journal {
        journal.extend(link).map_err(io::Error::other)?;
    }
    Ok(journal.roster_tip().clone())
}

async fn create(transport: &dyn Transport, keeper: KeeperId, anchor: &Anchor) -> io::Result<()> {
    let request = Request::Create {
        genesis: anchor.genesis().clone(),
        roster: Vec::new(),
    };
    match transport.call(keeper, request).await {
        Ok(Reply::Created) => Ok(()),
        Ok(Reply::Refused(Refusal::Unauthorized)) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "a keeper refused the journal genesis: is the caller a writer, and does the keeper hold the key its enrollment named?",
        )),
        Ok(reply) => Err(invalid(&format!("unexpected create reply {reply:?}"))),
        Err(error) => Err(io::Error::other(format!("{error:?}"))),
    }
}

/// Retries `call` until it succeeds, it is refused permanently, or `until`.
async fn retry<T, F, Fut>(until: tokio::time::Instant, mut call: F) -> io::Result<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = io::Result<T>>,
{
    loop {
        match call().await {
            Ok(value) => return Ok(value),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::InvalidData
                ) =>
            {
                return Err(error);
            }
            Err(error) if tokio::time::Instant::now() >= until => return Err(error),
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Bootstrap and enrollment for the authenticated kernel journal.
pub mod kernel {
    use std::{collections::BTreeSet, io, time::Duration};

    use futures::future::try_join_all;
    use journal_history::{
        JournalId, KeeperId, Signer,
        attest::{Anchor, RosterEntry},
        kernel::{Genesis, Member, Params},
    };

    use crate::stream::kwire::{JoinRole, KReply, KRequest, Reply, Request, Transport};

    use super::{invalid, retry, sign_possession, verify_possession};

    #[cfg(feature = "stream")]
    pub use client::ClientTransport;

    #[cfg(feature = "stream")]
    mod client {
        use std::{collections::BTreeMap, io, sync::Arc, time::Duration};

        use futures::future::try_join_all;
        use journal_contract::BoxFuture;
        use journal_history::{KeeperId, kernel::IdentityId};
        use tokio::{net::TcpStream, time::timeout};
        use tokio_rustls::{
            TlsConnector,
            client::TlsStream,
            rustls::{
                self, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
                client::{
                    danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
                    verify_server_cert_signed_by_trust_anchor,
                },
                crypto::{
                    WebPkiSupportedAlgorithms, ring, verify_tls12_signature, verify_tls13_signature,
                },
                pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
                server::ParsedCertificate,
                version::TLS13,
            },
        };

        use crate::stream::{
            kwire::{ALPN, Reply, Request, Transport, TransportError, codec},
            transport::{Credentials, client_identity, identity_id, keeper_id, leaf},
        };

        use super::invalid;

        /// The journal tool's authenticated connections to named kernel keepers.
        pub struct ClientTransport {
            connector: TlsConnector,
            identity: IdentityId,
            routes: BTreeMap<KeeperId, String>,
            deadline: Duration,
        }

        impl ClientTransport {
            pub fn new(
                credentials: &Credentials,
                routes: &[(KeeperId, String)],
                deadline: Duration,
            ) -> io::Result<Self> {
                let mut client = Self::open(credentials, deadline)?;
                client.install_routes(routes)?;
                Ok(client)
            }

            /// Discover and bind unnamed bootstrap routes over TLS. The named
            /// result preserves the caller's slot order in the journal genesis.
            pub async fn discover(
                credentials: &Credentials,
                url: &str,
                deadline: Duration,
            ) -> io::Result<(Self, Vec<(KeeperId, String)>)> {
                let endpoints = url
                    .strip_prefix("logkeeper+tls://")
                    .ok_or_else(|| invalid("invalid journal URL scheme"))?;
                let mut client = Self::open(credentials, deadline)?;
                let dialer = &client;
                let routes = timeout(
                    deadline,
                    try_join_all(endpoints.split(',').map(|endpoint| async move {
                        let (expected, address) = match endpoint.split_once('@') {
                            Some((keeper, address)) => (
                                Some(KeeperId(
                                    uuid::Uuid::parse_str(keeper)
                                        .map_err(|_| invalid("invalid journal URL keeper UUID"))?
                                        .as_u128(),
                                )),
                                address,
                            ),
                            None => (None, endpoint),
                        };
                        if address.is_empty() || address.contains(['/', '?', '#', '@']) {
                            return Err(invalid("invalid journal URL keeper address"));
                        }
                        let (keeper, _) = dialer.connect(address, expected).await?;
                        Ok((keeper, address.to_owned()))
                    })),
                )
                .await??;
                client.install_routes(&routes)?;
                Ok((client, routes))
            }

            fn open(credentials: &Credentials, deadline: Duration) -> io::Result<Self> {
                let chain = CertificateDer::pem_file_iter(&credentials.certificate)
                    .map_err(io::Error::other)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(io::Error::other)?;
                let identity = identity_id(&client_identity(leaf(Some(&chain))?)?);
                let provider = Arc::new(ring::default_provider());
                let verifier = Arc::new(KeeperVerifier {
                    roots: credentials.root_store()?,
                    algorithms: provider.signature_verification_algorithms,
                });
                let mut config = ClientConfig::builder_with_provider(provider)
                    .with_protocol_versions(&[&TLS13])
                    .map_err(io::Error::other)?
                    .dangerous()
                    .with_custom_certificate_verifier(verifier)
                    .with_client_auth_cert(chain, credentials.key()?)
                    .map_err(io::Error::other)?;
                config.alpn_protocols = vec![ALPN.to_vec()];
                config.enable_sni = false;
                config.resumption = rustls::client::Resumption::disabled();
                Ok(Self {
                    connector: TlsConnector::from(Arc::new(config)),
                    identity,
                    routes: BTreeMap::new(),
                    deadline,
                })
            }

            fn install_routes(&mut self, routes: &[(KeeperId, String)]) -> io::Result<()> {
                for (keeper, address) in routes {
                    if keeper.0 == 0 || self.routes.insert(*keeper, address.clone()).is_some() {
                        return Err(invalid("journal routes must name distinct nonzero keepers"));
                    }
                }
                Ok(())
            }

            async fn connect(
                &self,
                address: &str,
                expected: Option<KeeperId>,
            ) -> io::Result<(KeeperId, TlsStream<TcpStream>)> {
                let tcp = TcpStream::connect(address).await?;
                tcp.set_nodelay(true)?;
                // Verification binds the CA and keeper URI. Discovery has no
                // keeper ID until it has authenticated that certificate.
                let name = ServerName::try_from("logkeeper").expect("valid TLS placeholder");
                let channel = self.connector.connect(name, tcp).await?;
                let tls = channel.get_ref().1;
                let keeper = keeper_id(leaf(tls.peer_certificates())?)?;
                if tls.alpn_protocol() != Some(ALPN) || expected.is_some_and(|id| id != keeper) {
                    return Err(invalid(
                        "kernel keeper endpoint identity or protocol mismatch",
                    ));
                }
                Ok((keeper, channel))
            }

            async fn exchange(
                &self,
                keeper: KeeperId,
                request: Request,
            ) -> Result<Reply, TransportError> {
                let address = self
                    .routes
                    .get(&keeper)
                    .ok_or(TransportError::Unreachable)?;
                let (_, mut channel) =
                    self.connect(address, Some(keeper)).await.map_err(|error| {
                        match error.kind() {
                            io::ErrorKind::InvalidData | io::ErrorKind::PermissionDenied => {
                                protocol(error)
                            }
                            _ => TransportError::Unreachable,
                        }
                    })?;
                codec::write_request(&mut channel, &request)
                    .await
                    .map_err(protocol)?;
                codec::read_reply(&mut channel).await.map_err(protocol)
            }
        }

        impl Transport for ClientTransport {
            fn identity_id(&self) -> IdentityId {
                self.identity
            }

            fn call(
                &self,
                keeper: KeeperId,
                request: Request,
            ) -> BoxFuture<'_, Result<Reply, TransportError>> {
                Box::pin(async move {
                    let extra = match &request {
                        Request::Read { wait_ms, .. } => Duration::from_millis(u64::from(*wait_ms)),
                        _ => Duration::ZERO,
                    };
                    timeout(
                        self.deadline.saturating_add(extra),
                        self.exchange(keeper, request),
                    )
                    .await
                    .unwrap_or(Err(TransportError::TimedOut))
                })
            }
        }

        fn protocol(error: io::Error) -> TransportError {
            TransportError::Protocol(error.to_string())
        }

        #[derive(Debug)]
        struct KeeperVerifier {
            roots: RootCertStore,
            algorithms: WebPkiSupportedAlgorithms,
        }

        impl ServerCertVerifier for KeeperVerifier {
            fn verify_server_cert(
                &self,
                end_entity: &CertificateDer<'_>,
                intermediates: &[CertificateDer<'_>],
                _server_name: &ServerName<'_>,
                _ocsp: &[u8],
                now: UnixTime,
            ) -> Result<ServerCertVerified, rustls::Error> {
                let certificate = ParsedCertificate::try_from(end_entity)?;
                verify_server_cert_signed_by_trust_anchor(
                    &certificate,
                    &self.roots,
                    intermediates,
                    now,
                    self.algorithms.all,
                )?;
                keeper_id(end_entity).map_err(|_| rustls::CertificateError::NotValidForName)?;
                Ok(ServerCertVerified::assertion())
            }

            fn verify_tls12_signature(
                &self,
                message: &[u8],
                cert: &CertificateDer<'_>,
                signature: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, rustls::Error> {
                verify_tls12_signature(message, cert, signature, &self.algorithms)
            }

            fn verify_tls13_signature(
                &self,
                message: &[u8],
                cert: &CertificateDer<'_>,
                signature: &DigitallySignedStruct,
            ) -> Result<HandshakeSignatureValid, rustls::Error> {
                verify_tls13_signature(message, cert, signature, &self.algorithms)
            }

            fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
                self.algorithms.supported_schemes()
            }
        }
    }

    /// Enrollment is authenticated by the node transport and binds the history
    /// key named in the response to a proof of possession in its own domain.
    pub fn enrollment(
        keeper: KeeperId,
        signer: &Signer,
        attestation: Option<[u8; 32]>,
        zone: &str,
    ) -> io::Result<Reply> {
        let key = signer.public_key();
        if keeper.0 == 0 || !valid_zone(zone) || attestation == Some(key) {
            return Err(invalid("invalid kernel keeper enrollment"));
        }
        Ok(Reply::Enrollment {
            entry: RosterEntry {
                member: Member { keeper, key },
                zone: zone.to_owned(),
                attestation,
            },
            possession: sign_possession(keeper, signer),
        })
    }

    pub async fn enrolled(transport: &dyn Transport, keeper: KeeperId) -> io::Result<RosterEntry> {
        let reply = transport
            .call(keeper, Request::Enrollment)
            .await
            .map_err(transport_error)?;
        match reply {
            Reply::Enrollment { entry, possession }
                if entry.member.keeper == keeper
                    && keeper.0 != 0
                    && valid_zone(&entry.zone)
                    && entry.attestation != Some(entry.member.key)
                    && verify_possession(keeper, &entry.member.key, &possession) =>
            {
                Ok(entry)
            }
            Reply::Refused(crate::stream::kwire::Refusal::Unauthorized) => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "keeper refused enrollment",
            )),
            Reply::Refused(crate::stream::kwire::Refusal::Busy) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "keeper enrollment is busy",
            )),
            _ => Err(invalid("keeper enrollment does not verify")),
        }
    }

    /// Verify every bootstrap keeper before asking any of them to create the
    /// journal. The same genesis is sent to every member.
    pub async fn init(
        transport: &dyn Transport,
        keepers: &[KeeperId],
        journal: JournalId,
        params: Params,
        deadline: Duration,
    ) -> io::Result<Anchor> {
        if keepers.len() != usize::from(params.n)
            || keepers.contains(&KeeperId(0))
            || keepers.iter().collect::<BTreeSet<_>>().len() != keepers.len()
        {
            return Err(invalid(
                "bootstrap routes must name each keeper exactly once",
            ));
        }
        let until = tokio::time::Instant::now() + deadline;
        tokio::time::timeout_at(until, async {
            let entries = try_join_all(
                keepers
                    .iter()
                    .map(|&keeper| retry(until, move || enrolled(transport, keeper))),
            )
            .await?;
            let anchor = Anchor::new(journal, params, entries).map_err(io::Error::other)?;
            let genesis = anchor.genesis();
            try_join_all(
                keepers
                    .iter()
                    .map(|&keeper| retry(until, move || join(transport, keeper, genesis))),
            )
            .await?;
            Ok(anchor)
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "journal init timed out"))?
    }

    async fn join(
        transport: &dyn Transport,
        keeper: KeeperId,
        genesis: &Genesis,
    ) -> io::Result<()> {
        let stream = genesis.stream_id().map_err(io::Error::other)?;
        let request = Request::kernel(
            stream,
            KRequest::Join {
                genesis: genesis.clone(),
                role: JoinRole::Create,
            },
        );
        match transport
            .call(keeper, request)
            .await
            .map_err(transport_error)?
        {
            Reply::Kernel {
                kernel: KReply::Joined,
                ..
            } => Ok(()),
            Reply::Kernel {
                kernel: KReply::Unauthorized,
                ..
            } => Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "keeper refused journal creation",
            )),
            Reply::Kernel {
                kernel: KReply::Busy,
                ..
            } => Err(io::Error::new(io::ErrorKind::WouldBlock, "keeper is busy")),
            reply => Err(invalid(&format!(
                "unexpected kernel journal Join reply {reply:?}"
            ))),
        }
    }

    fn valid_zone(zone: &str) -> bool {
        !zone.is_empty() && zone.len() <= usize::from(u8::MAX)
    }

    fn transport_error(error: crate::stream::kwire::TransportError) -> io::Error {
        io::Error::other(format!("kernel keeper delivery failed: {error:?}"))
    }
}
