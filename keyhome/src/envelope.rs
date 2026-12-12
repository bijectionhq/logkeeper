//! Authenticated wrapping for key envelopes.

use ring::{
    aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey},
    rand::{SecureRandom, SystemRandom},
};

use crate::{Error, Key32, Result};

/// Seals an envelope with AES-256-GCM and a fresh random nonce, which leads the output.
pub fn seal(key: &Key32, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let mut nonce = [0; NONCE_LEN];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Error::Unavailable("no system randomness".into()))?;
    let sealing = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, key.as_bytes())
            .map_err(|_| Error::Invalid("AES key".into()))?,
    );
    let mut out = Vec::with_capacity(NONCE_LEN + plaintext.len() + AES_256_GCM.tag_len());
    out.extend_from_slice(&nonce);
    let mut body = plaintext.to_vec();
    sealing
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut body,
        )
        .map_err(|_| Error::Invalid("the key envelope does not seal".into()))?;
    out.extend_from_slice(&body);
    Ok(out)
}

/// Opens what [`seal`] sealed under the same `key` and `aad`.
pub fn open(key: &Key32, aad: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
    if sealed.len() < NONCE_LEN + AES_256_GCM.tag_len() {
        return Err(Error::Corrupt(
            "a key envelope is shorter than its nonce and tag".into(),
        ));
    }
    let opening = LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, key.as_bytes())
            .map_err(|_| Error::Invalid("AES key".into()))?,
    );
    let nonce = Nonce::try_assume_unique_for_key(&sealed[..NONCE_LEN])
        .map_err(|_| Error::Corrupt("nonce".into()))?;
    let mut body = sealed[NONCE_LEN..].to_vec();
    let plaintext = opening
        .open_in_place(nonce, Aad::from(aad), &mut body)
        .map_err(|_| Error::Corrupt("the key envelope does not authenticate".into()))?;
    Ok(plaintext.to_vec())
}
