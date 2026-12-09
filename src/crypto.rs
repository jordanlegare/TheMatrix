use aes_gcm::{
    Aes256Gcm, Nonce, Tag,
    aead::{Aead, AeadInPlace, KeyInit, Payload},
};
use anyhow::{Context, Result, bail};
use rand::{RngCore, rngs::OsRng};
use zeroize::Zeroize;

pub const KEY_LEN: usize = 32;
pub const NONCE_PREFIX_LEN: usize = 4;
pub const NONCE_LEN: usize = 12;
pub const GCM_TAG_LEN: usize = 16;

#[derive(Clone)]
pub struct TransferKey(pub [u8; KEY_LEN]);

impl Drop for TransferKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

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

pub fn generate_file_nonce() -> Result<[u8; NONCE_LEN]> {
    let mut nonce = [0_u8; NONCE_LEN];
    OsRng
        .try_fill_bytes(&mut nonce)
        .context("secure random source failed while creating file nonce")?;
    Ok(nonce)
}

pub fn nonce_for(prefix: [u8; NONCE_PREFIX_LEN], index: u64) -> [u8; NONCE_LEN] {
    let mut nonce = [0_u8; NONCE_LEN];
    nonce[..NONCE_PREFIX_LEN].copy_from_slice(&prefix);
    nonce[NONCE_PREFIX_LEN..].copy_from_slice(&index.to_be_bytes());
    nonce
}

// Legacy per-packet AEAD helpers remain available for receiving protocol v1
// transfers. New transfers use one AEAD operation over the complete file.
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

/// Encrypt a complete file buffer in place and append its single GCM tag.
/// The resulting buffer is the ciphertext stream that transport layers split
/// into packets. There is one key/nonce/tag per file, not one per packet.
pub fn encrypt_file_in_place(
    key: &TransferKey,
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    plaintext: &mut Vec<u8>,
) -> Result<()> {
    let cipher = Aes256Gcm::new_from_slice(&key.0).context("invalid AES-256 key")?;
    let tag = cipher
        .encrypt_in_place_detached(Nonce::from_slice(nonce), aad, plaintext.as_mut_slice())
        .map_err(|_| anyhow::anyhow!("AES-256-GCM file encryption failed"))?;
    plaintext.extend_from_slice(&tag);
    Ok(())
}

/// Authenticate and decrypt the fully reassembled ciphertext buffer in place.
/// The trailing 16-byte GCM tag is removed only after authentication succeeds.
pub fn decrypt_file_in_place(
    key: &TransferKey,
    nonce: &[u8; NONCE_LEN],
    aad: &[u8],
    ciphertext: &mut Vec<u8>,
) -> Result<()> {
    if ciphertext.len() < GCM_TAG_LEN {
        bail!("encrypted file is shorter than its AES-256-GCM authentication tag");
    }

    let cipher = Aes256Gcm::new_from_slice(&key.0).context("invalid AES-256 key")?;
    let tag_offset = ciphertext.len() - GCM_TAG_LEN;
    let (encrypted_payload, tag_bytes) = ciphertext.split_at_mut(tag_offset);
    let tag = Tag::from_slice(tag_bytes);
    cipher
        .decrypt_in_place_detached(
            Nonce::from_slice(nonce),
            aad,
            encrypted_payload,
            tag,
        )
        .map_err(|_| anyhow::anyhow!("AES-256-GCM file authentication failed"))?;
    ciphertext.truncate(tag_offset);
    Ok(())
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

pub fn aad_for_file(
    transfer_id: &str,
    total_bytes: u64,
    encrypted_bytes: u64,
    chunks: u32,
    sha256: &str,
) -> Vec<u8> {
    format!(
        "thematrix:file:v2:{transfer_id}:{total_bytes}:{encrypted_bytes}:{chunks}:{sha256}"
    )
    .into_bytes()
}

pub fn aad_for_stream_chunk(
    transfer_id: &str,
    total_bytes: u64,
    total_chunks: u32,
    sha256: &str,
    index: u32,
    plaintext_len: usize,
) -> Vec<u8> {
    format!(
        "thematrix:file:v3:{transfer_id}:{total_bytes}:{total_chunks}:{sha256}:{index}:{plaintext_len}"
    )
    .into_bytes()
}

pub fn validate_size(size: usize, max_size: usize) -> Result<()> {
    if size > max_size {
        bail!("file is {size} bytes; configured maximum is {max_size} bytes");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sha2::Digest;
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

    #[test]
    fn whole_file_round_trip_appends_and_removes_one_tag() {
        let (key, _) = generate_transfer_material().expect("random key");
        let nonce = generate_file_nonce().expect("random nonce");
        let original = (0..(48 * 1024 + 19)).map(|n| (n % 251) as u8).collect::<Vec<_>>();
        let digest = hex::encode(sha2::Sha256::digest(&original));
        let encrypted_len = original.len() + GCM_TAG_LEN;
        let aad = aad_for_file(
            "whole-file-transfer",
            original.len() as u64,
            encrypted_len as u64,
            3,
            &digest,
        );
        let mut encrypted = original.clone();
        encrypt_file_in_place(&key, &nonce, &aad, &mut encrypted).expect("encrypt file");
        assert_eq!(encrypted.len(), encrypted_len);
        decrypt_file_in_place(&key, &nonce, &aad, &mut encrypted).expect("decrypt file");
        assert_eq!(encrypted, original);
    }

    #[test]
    fn whole_file_round_trip_supports_empty_files() {
        let (key, _) = generate_transfer_material().expect("random key");
        let nonce = generate_file_nonce().expect("random nonce");
        let digest = hex::encode(sha2::Sha256::digest([]));
        let aad = aad_for_file("empty-file", 0, GCM_TAG_LEN as u64, 1, &digest);
        let mut encrypted = Vec::new();
        encrypt_file_in_place(&key, &nonce, &aad, &mut encrypted).expect("encrypt empty file");
        assert_eq!(encrypted.len(), GCM_TAG_LEN);
        decrypt_file_in_place(&key, &nonce, &aad, &mut encrypted).expect("decrypt empty file");
        assert!(encrypted.is_empty());
    }

    #[test]
    fn whole_file_authentication_rejects_tampering() {
        let (key, _) = generate_transfer_material().expect("random key");
        let nonce = generate_file_nonce().expect("random nonce");
        let plaintext = b"authenticate the complete file once";
        let digest = hex::encode(sha2::Sha256::digest(plaintext));
        let aad = aad_for_file("tamper-test", plaintext.len() as u64, (plaintext.len() + GCM_TAG_LEN) as u64, 1, &digest);
        let mut encrypted = plaintext.to_vec();
        encrypt_file_in_place(&key, &nonce, &aad, &mut encrypted).expect("encrypt file");
        encrypted[0] ^= 0x80;
        assert!(decrypt_file_in_place(&key, &nonce, &aad, &mut encrypted).is_err());
    }
}
