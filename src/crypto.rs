use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use anyhow::{Context, Result, bail};
use rand::{RngCore, rngs::OsRng};

pub const KEY_LEN: usize = 32;
pub const NONCE_PREFIX_LEN: usize = 4;
pub const NONCE_LEN: usize = 12;

#[derive(Clone)]
pub struct TransferKey(pub [u8; KEY_LEN]);

pub fn generate_transfer_material() -> Result<(TransferKey, [u8; NONCE_PREFIX_LEN])> {
    let mut key = [0_u8; KEY_LEN];
    let mut prefix = [0_u8; NONCE_PREFIX_LEN];
    OsRng
        .try_fill_bytes(&mut key)
        .context("secure random source failed while creating transfer key")?;
    OsRng
        .try_fill_bytes(&mut prefix)
        .context("secure random source failed while creating nonce prefix")?;
    Ok((TransferKey(key), prefix))
}

pub fn nonce_for(prefix: [u8; NONCE_PREFIX_LEN], index: u64) -> [u8; NONCE_LEN] {
    let mut nonce = [0_u8; NONCE_LEN];
    nonce[..NONCE_PREFIX_LEN].copy_from_slice(&prefix);
    nonce[NONCE_PREFIX_LEN..].copy_from_slice(&index.to_be_bytes());
    nonce
}

pub fn encrypt_chunk(
    key: &TransferKey,
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(&key.0).context("invalid AES-256 key")?;
    cipher
        .encrypt(Nonce::from_slice(nonce), Payload { msg: plaintext, aad })
        .map_err(|_| anyhow::anyhow!("AES-256-GCM encryption failed"))
}

pub fn decrypt_chunk(
    key: &TransferKey,
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(&key.0).context("invalid AES-256 key")?;
    cipher
        .decrypt(Nonce::from_slice(nonce), Payload { msg: ciphertext, aad })
        .map_err(|_| anyhow::anyhow!("AES-256-GCM authentication failed"))
}

pub fn decode_key(encoded: &str) -> Result<TransferKey> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let bytes = STANDARD.decode(encoded).context("invalid transfer-key encoding")?;
    let key: [u8; KEY_LEN] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("transfer key must contain exactly 32 bytes"))?;
    Ok(TransferKey(key))
}

pub fn aad_for(transfer_id: &str, index: u64, chunks: u32) -> Vec<u8> {
    format!("thematrix:file:v1:{transfer_id}:{index}:{chunks}").into_bytes()
}

pub fn validate_size(size: usize, max_size: usize) -> Result<()> {
    if size > max_size {
        bail!("file is {size} bytes; configured maximum is {max_size} bytes");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authenticated_chunk_round_trip() {
        let (key, prefix) = generate_transfer_material().expect("random key");
        let nonce = nonce_for(prefix, 7);
        let aad = aad_for("test-transfer", 7, 9);
        let ciphertext = encrypt_chunk(&key, &nonce, &aad, b"matrix packet")
            .expect("encrypt chunk");
        let plaintext = decrypt_chunk(&key, &nonce, &aad, &ciphertext)
            .expect("decrypt chunk");
        assert_eq!(plaintext, b"matrix packet");
    }

    #[test]
    fn authentication_rejects_modified_associated_data() {
        let (key, prefix) = generate_transfer_material().expect("random key");
        let nonce = nonce_for(prefix, 0);
        let ciphertext = encrypt_chunk(&key, &nonce, b"correct-context", b"secret")
            .expect("encrypt chunk");
        assert!(decrypt_chunk(&key, &nonce, b"wrong-context", &ciphertext).is_err());
    }
}
