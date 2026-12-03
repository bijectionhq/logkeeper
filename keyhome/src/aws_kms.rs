use std::collections::HashMap;

use aws_sdk_kms::{error::{ProvideErrorMetadata, SdkError}, primitives::Blob};
use futures::future::BoxFuture;

use crate::{Error, Key32, Kms, Result};

/// [`Kms`] over one AWS KMS symmetric key: `Encrypt` and `Decrypt`, with an encryption context naming the key home's
/// domain beside the wrapping context, so an IAM policy can scope a role by `kms:EncryptionContext:domain`.
///
/// For a multi-Region key it also holds the replica: it wraps under the primary only, and unwraps with the primary,
/// falling back to the replica with the same ciphertext and context only when the primary is unavailable (unreachable,
/// throttled or failing), never when it refuses (access, key state, ciphertext integrity).
pub struct AwsKms {
    primary: Box<dyn KmsEndpoint>,
    replica: Option<Box<dyn KmsEndpoint>>,
    domain: String,
}

impl AwsKms {
    /// `client` must be configured for the region `key_id` names; `domain` is the domain of the key home it wraps for.
    pub fn new(client: aws_sdk_kms::Client, key_id: impl Into<String>, domain: impl Into<String>) -> Self {
        Self { primary: Box::new(Endpoint { client, key_id: key_id.into() }), replica: None, domain: domain.into() }
    }

    /// A multi-Region key: `key_id` and its replica `replica_key_id`, each with a client for the region its ARN names.
    pub fn with_replica(
        client: aws_sdk_kms::Client,
        key_id: impl Into<String>,
        replica_client: aws_sdk_kms::Client,
        replica_key_id: impl Into<String>,
        domain: impl Into<String>,
    ) -> Self {
        Self {
            primary: Box::new(Endpoint { client, key_id: key_id.into() }),
            replica: Some(Box::new(Endpoint { client: replica_client, key_id: replica_key_id.into() })),
            domain: domain.into(),
        }
    }

    #[cfg(test)]
    fn over(primary: Box<dyn KmsEndpoint>, replica: Option<Box<dyn KmsEndpoint>>, domain: &str) -> Self {
        Self { primary, replica, domain: domain.to_owned() }
    }
}

const DOMAIN: &str = "domain";
const CONTEXT: &str = "keyhome-context";

/// The encryption context of a wrap or unwrap of `context` for `domain`: `{"domain": domain, "keyhome-context": hex}`.
fn encryption_context(domain: &str, context: &[u8]) -> HashMap<String, String> {
    HashMap::from([(DOMAIN.to_owned(), domain.to_owned()), (CONTEXT.to_owned(), hex(context))])
}

fn hex(bytes: &[u8]) -> String { bytes.iter().map(|byte| format!("{byte:02x}")).collect() }

/// Why one KMS endpoint failed a call.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Failure {
    /// Unreachable, throttled or failing: another region's replica may answer.
    Unavailable(String),
    /// Refused: access, key state or ciphertext integrity. Another region would refuse too.
    Refused(String),
}

impl Failure {
    /// Both kinds surface as [`Error::Unavailable`], as before the replica fallback.
    fn into_error(self) -> Error {
        match self {
            Self::Unavailable(message) | Self::Refused(message) => Error::Unavailable(format!("KMS: {message}")),
        }
    }
}

/// Service error codes that say the region, not the request, failed.
const UNAVAILABLE_CODES: &[&str] = &[
    "KMSInternalException",
    "DependencyTimeoutException",
    "KeyUnavailableException",
    "ThrottlingException",
    "ServiceUnavailableException",
    "InternalFailure",
];

fn classify<E, R>(error: SdkError<E, R>) -> Failure
where
    E: ProvideErrorMetadata + std::error::Error + 'static,
    R: std::fmt::Debug,
{
    let message = aws_sdk_kms::error::DisplayErrorContext(&error).to_string();
    match &error {
        SdkError::DispatchFailure(_) | SdkError::TimeoutError(_) | SdkError::ResponseError(_) => {
            Failure::Unavailable(message)
        }
        SdkError::ServiceError(service) => match service.err().code() {
            Some(code) if UNAVAILABLE_CODES.contains(&code) => Failure::Unavailable(message),
            _ => Failure::Refused(message),
        },
        _ => Failure::Refused(message),
    }
}

/// One region's KMS key.
trait KmsEndpoint: Send + Sync {
    fn encrypt<'a>(&'a self, plaintext: &'a [u8], context: HashMap<String, String>) -> BoxFuture<'a, std::result::Result<Vec<u8>, Failure>>;
    fn decrypt<'a>(&'a self, blob: &'a [u8], context: HashMap<String, String>) -> BoxFuture<'a, std::result::Result<Vec<u8>, Failure>>;
}

struct Endpoint {
    client: aws_sdk_kms::Client,
    key_id: String,
}

impl KmsEndpoint for Endpoint {
    fn encrypt<'a>(&'a self, plaintext: &'a [u8], context: HashMap<String, String>) -> BoxFuture<'a, std::result::Result<Vec<u8>, Failure>> {
        Box::pin(async move {
            let output = self.client.encrypt()
                .key_id(&self.key_id)
                .plaintext(Blob::new(plaintext.to_vec()))
                .set_encryption_context(Some(context))
                .send().await.map_err(classify)?;
            output.ciphertext_blob().map(|blob| blob.as_ref().to_vec())
                .ok_or_else(|| Failure::Unavailable("KMS returned no ciphertext".into()))
        })
    }

    fn decrypt<'a>(&'a self, blob: &'a [u8], context: HashMap<String, String>) -> BoxFuture<'a, std::result::Result<Vec<u8>, Failure>> {
        Box::pin(async move {
            let output = self.client.decrypt()
                .key_id(&self.key_id)
                .ciphertext_blob(Blob::new(blob.to_vec()))
                .set_encryption_context(Some(context))
                .send().await.map_err(classify)?;
            output.plaintext().map(|plaintext| plaintext.as_ref().to_vec())
                .ok_or_else(|| Failure::Unavailable("KMS returned no plaintext".into()))
        })
    }
}

impl Kms for AwsKms {
    fn wrap<'a>(&'a self, context: &'a [u8], key: &'a Key32) -> BoxFuture<'a, Result<Vec<u8>>> {
        Box::pin(async move {
            self.primary.encrypt(key.as_bytes(), encryption_context(&self.domain, context)).await.map_err(Failure::into_error)
        })
    }

    fn unwrap<'a>(&'a self, context: &'a [u8], wrapped: &'a [u8]) -> BoxFuture<'a, Result<Key32>> {
        Box::pin(async move {
            let encryption_context = encryption_context(&self.domain, context);
            let plaintext = match (self.primary.decrypt(wrapped, encryption_context.clone()).await, &self.replica) {
                (Ok(plaintext), _) => plaintext,
                (Err(Failure::Unavailable(primary)), Some(replica)) => replica.decrypt(wrapped, encryption_context).await
                    .map_err(|failure| match failure {
                        Failure::Unavailable(message) => Failure::Unavailable(format!("{message}; the primary: {primary}")),
                        refused => refused,
                    })
                    .map_err(Failure::into_error)?,
                (Err(failure), _) => return Err(failure.into_error()),
            };
            let bytes: [u8; 32] = plaintext.as_slice().try_into()
                .map_err(|_| Error::Corrupt("KMS unwrapped a key that is not 32 bytes".into()))?;
            Ok(Key32::new(bytes))
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

    use super::*;

    #[test]
    fn the_encryption_context_names_the_domain_beside_the_wrapping_context() {
        assert_eq!(encryption_context("prod-eu", &[0x0a, 0xff]), HashMap::from([
            ("domain".to_owned(), "prod-eu".to_owned()),
            ("keyhome-context".to_owned(), "0aff".to_owned()),
        ]));
    }

    type Seen = Vec<(Vec<u8>, HashMap<String, String>)>;

    /// One region of a multi-Region key: the same key material in every region, so a blob either region encrypted
    /// decrypts in both, under the same context only.
    #[derive(Default)]
    struct Region {
        fault: parking_lot::Mutex<Option<Failure>>,
        encrypts: AtomicUsize,
        decrypts: AtomicUsize,
        seen: parking_lot::Mutex<Seen>,
    }

    fn sealed(plaintext: &[u8], context: &HashMap<String, String>) -> Vec<u8> {
        let mut pairs: Vec<_> = context.iter().collect();
        pairs.sort();
        [format!("{pairs:?}|").into_bytes(), plaintext.iter().map(|byte| byte ^ 0x5a).collect()].concat()
    }

    impl KmsEndpoint for Arc<Region> {
        fn encrypt<'a>(&'a self, plaintext: &'a [u8], context: HashMap<String, String>) -> BoxFuture<'a, std::result::Result<Vec<u8>, Failure>> {
            self.encrypts.fetch_add(1, Ordering::SeqCst);
            let result = match self.fault.lock().clone() {
                Some(fault) => Err(fault),
                None => Ok(sealed(plaintext, &context)),
            };
            Box::pin(async move { result })
        }

        fn decrypt<'a>(&'a self, blob: &'a [u8], context: HashMap<String, String>) -> BoxFuture<'a, std::result::Result<Vec<u8>, Failure>> {
            self.decrypts.fetch_add(1, Ordering::SeqCst);
            self.seen.lock().push((blob.to_vec(), context.clone()));
            let result = match self.fault.lock().clone() {
                Some(fault) => Err(fault),
                None => match blob.strip_prefix(sealed(&[], &context).as_slice()) {
                    Some(body) => Ok(body.iter().map(|byte| byte ^ 0x5a).collect()),
                    None => Err(Failure::Refused("InvalidCiphertextException".into())),
                },
            };
            Box::pin(async move { result })
        }
    }

    fn pair() -> (Arc<Region>, Arc<Region>, AwsKms) {
        let (primary, replica) = (Arc::new(Region::default()), Arc::new(Region::default()));
        let kms = AwsKms::over(Box::new(primary.clone()), Some(Box::new(replica.clone())), "prod-eu");
        (primary, replica, kms)
    }

    #[tokio::test]
    async fn a_key_wraps_under_the_primary_only_and_unwraps_there() {
        let (primary, replica, kms) = pair();
        let key = Key32::new([7; 32]);
        let blob = kms.wrap(b"ctx", &key).await.unwrap();
        assert_eq!(kms.unwrap(b"ctx", &blob).await.unwrap(), key);
        assert_eq!((primary.encrypts.load(Ordering::SeqCst), primary.decrypts.load(Ordering::SeqCst)), (1, 1));
        assert_eq!((replica.encrypts.load(Ordering::SeqCst), replica.decrypts.load(Ordering::SeqCst)), (0, 0));

        *primary.fault.lock() = Some(Failure::Unavailable("down".into()));
        assert!(matches!(kms.wrap(b"ctx", &key).await, Err(Error::Unavailable(_))), "a wrap never falls back");
        assert_eq!(replica.encrypts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn an_unavailable_primary_unwraps_through_the_replica_with_the_same_blob_and_context() {
        let (primary, replica, kms) = pair();
        let key = Key32::new([9; 32]);
        let blob = kms.wrap(b"ctx", &key).await.unwrap();
        *primary.fault.lock() = Some(Failure::Unavailable("KMSInternalException".into()));
        assert_eq!(kms.unwrap(b"ctx", &blob).await.unwrap(), key);
        assert_eq!(*primary.seen.lock(), *replica.seen.lock(), "one blob, one encryption context");
        assert_eq!(replica.seen.lock()[0].1, encryption_context("prod-eu", b"ctx"));

        *replica.fault.lock() = Some(Failure::Unavailable("down too".into()));
        assert!(matches!(kms.unwrap(b"ctx", &blob).await, Err(Error::Unavailable(_))));
    }

    #[tokio::test]
    async fn a_refusal_by_the_primary_never_reaches_the_replica() {
        let (primary, replica, kms) = pair();
        let blob = kms.wrap(b"ctx", &Key32::new([9; 32])).await.unwrap();

        *primary.fault.lock() = Some(Failure::Refused("AccessDeniedException".into()));
        assert!(matches!(kms.unwrap(b"ctx", &blob).await, Err(Error::Unavailable(_))));
        *primary.fault.lock() = None;
        assert!(kms.unwrap(b"other", &blob).await.is_err(), "another context is an integrity refusal");
        let mut tampered = blob.clone();
        tampered[0] ^= 1;
        assert!(kms.unwrap(b"ctx", &tampered).await.is_err());
        assert_eq!(replica.decrypts.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_single_key_has_no_fallback() {
        let primary = Arc::new(Region::default());
        let kms = AwsKms::over(Box::new(primary.clone()), None, "prod-eu");
        let blob = kms.wrap(b"ctx", &Key32::new([1; 32])).await.unwrap();
        *primary.fault.lock() = Some(Failure::Unavailable("down".into()));
        assert!(matches!(kms.unwrap(b"ctx", &blob).await, Err(Error::Unavailable(_))));
    }
}
