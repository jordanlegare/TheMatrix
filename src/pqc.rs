use std::{collections::HashSet, path::Path};

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hkdf::Hkdf;
use ml_kem::{
    DecapsulationKey768, EncapsulationKey768, MlKem768, Seed,
    kem::{Decapsulate, Encapsulate, KeyExport, Kem},
};
use rand::{RngCore, rngs::OsRng};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use x25519_dalek::{EphemeralSecret, PublicKey as X25519PublicKey, StaticSecret};
use zeroize::{Zeroize, Zeroizing};

use crate::{crypto::TransferKey, transfer::FileOffer};

pub const PQC_KEY_CAPABILITY_PREFIX: &str = "pqc-hybrid-x25519-mlkem768-v1:";
pub const MAX_RECIPIENT_ENVELOPES: usize = 256;
/// Bound the base64-encoded JSON envelope list before decoding or parsing it.
pub const MAX_ENCODED_RECIPIENT_ENVELOPES_LEN: usize = 768 * 1024;
const MAX_PQC_ANNOUNCEMENT_CAPABILITY_LEN: usize = 4_096;
pub(crate) const IDENTITY_FILE: &str = "pqc-hybrid-identity-v1.key";
pub(crate) const IDENTITY_FILE_LEN: usize = 96;
const ML_KEM_768_PUBLIC_KEY_LEN: usize = 1_184;
const ML_KEM_768_CIPHERTEXT_LEN: usize = 1_088;
const X25519_KEY_LEN: usize = 32;
const WRAP_NONCE_LEN: usize = 12;
const WRAPPED_SECRETS_LEN: usize = 80;
const KEY_ENVELOPE_KDF_INFO: &[u8] =
    b"TheMatrix file-key envelope v1 | X25519 + ML-KEM-768 | HKDF-SHA-256 | AES-256-GCM";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipientKeyEnvelope {
    pub recipient_peer_id: String,
    pub ephemeral_x25519_public_b64: String,
    pub ml_kem_ciphertext_b64: String,
    pub wrap_nonce_b64: String,
    pub wrapped_secrets_b64: String,
    pub capability_commitment_b64: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PqcPublicBundle {
    pub x25519_public: [u8; X25519_KEY_LEN],
    pub ml_kem_public: Vec<u8>,
}

impl PqcPublicBundle {
    pub fn announcement_capability(&self) -> String {
        format!(
            "{PQC_KEY_CAPABILITY_PREFIX}{}.{}",
            STANDARD.encode(self.x25519_public),
            STANDARD.encode(&self.ml_kem_public),
        )
    }

    pub fn from_announcement_capabilities(capabilities: &[String]) -> Option<Self> {
        let mut matching = capabilities.iter()
            .filter(|value| value.starts_with(PQC_KEY_CAPABILITY_PREFIX));
        let capability = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        Self::from_announcement_capability(capability).ok()
    }

    pub fn from_announcement_capability(value: &str) -> Result<Self> {
        if value.len() > MAX_PQC_ANNOUNCEMENT_CAPABILITY_LEN {
            bail!("hybrid PQC peer capability exceeds its size limit");
        }
        let encoded = value.strip_prefix(PQC_KEY_CAPABILITY_PREFIX)
            .context("peer announcement does not contain a supported PQC capability")?;
        let (x25519_b64, ml_kem_b64) = encoded.split_once('.')
            .context("malformed hybrid PQC public-key capability")?;
        let x25519 = STANDARD.decode(x25519_b64)
            .context("invalid X25519 public-key encoding in peer announcement")?;
        let x25519_public: [u8; X25519_KEY_LEN] = x25519.try_into()
            .map_err(|_| anyhow::anyhow!("X25519 public key must be exactly 32 bytes"))?;
        let ml_kem_public = STANDARD.decode(ml_kem_b64)
            .context("invalid ML-KEM-768 public-key encoding in peer announcement")?;
        if ml_kem_public.len() != ML_KEM_768_PUBLIC_KEY_LEN {
            bail!("ML-KEM-768 public key must be exactly {ML_KEM_768_PUBLIC_KEY_LEN} bytes");
        }
        // Parse and validate the public key before persisting it as an authorized
        // room peer capability. This also rejects malformed encodings early.
        let encoded_key: ml_kem::kem::Key<EncapsulationKey768> =
            ml_kem::kem::Key::<EncapsulationKey768>::try_from(ml_kem_public.as_slice())
                .context("invalid ML-KEM-768 public-key length")?;
        let _ = EncapsulationKey768::new(&encoded_key)
            .map_err(|_| anyhow::anyhow!("invalid ML-KEM-768 public key"))?;
        Ok(Self { x25519_public, ml_kem_public })
    }
}

pub struct PqcIdentity {
    ml_kem: DecapsulationKey768,
    x25519: StaticSecret,
}

impl PqcIdentity {
    pub fn generate() -> Result<Self> {
        let (ml_kem, _) = MlKem768::generate_keypair();
        let x25519 = StaticSecret::random_from_rng(OsRng);
        Ok(Self { ml_kem, x25519 })
    }

    /// Load a stable per-device hybrid identity, creating it on first use.
    /// The private file contains the 64-byte ML-KEM seed and 32-byte X25519
    /// secret and is restricted to the current user on Unix platforms.
    pub async fn load_or_create(data_dir: &Path) -> Result<Self> {
        tokio::fs::create_dir_all(data_dir).await
            .context("could not create the application data directory for PQC identity")?;
        crate::mobile_identity::require_unprotected(data_dir)?;
        let path = data_dir.join(IDENTITY_FILE);
        match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let bytes = Zeroizing::new(bytes);
                Self::from_persisted_bytes(&bytes)
                    .context("saved hybrid PQC identity is invalid; preserve this key to retain access to existing file envelopes")
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let identity = Self::generate()?;
                let bytes = identity.persisted_bytes()?;
                let temporary = path.with_extension(format!("key.{}.tmp", uuid::Uuid::new_v4()));
                let mut options = tokio::fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                options.mode(0o600);
                let mut file = options.open(&temporary).await
                    .context("could not securely create the new hybrid PQC identity file")?;
                if let Err(error) = file.write_all(bytes.as_slice()).await {
                    drop(file);
                    let _ = tokio::fs::remove_file(&temporary).await;
                    return Err(error).context("could not write the new hybrid PQC identity");
                }
                if let Err(error) = file.sync_all().await {
                    drop(file);
                    let _ = tokio::fs::remove_file(&temporary).await;
                    return Err(error).context("could not sync the new hybrid PQC identity");
                }
                drop(file);
                if let Err(error) = restrict_private_file_permissions(&temporary) {
                    let _ = tokio::fs::remove_file(&temporary).await;
                    return Err(error).context("could not restrict hybrid PQC identity permissions");
                }
                if let Err(error) = tokio::fs::rename(&temporary, &path).await {
                    let _ = tokio::fs::remove_file(&temporary).await;
                    return Err(error).context("could not atomically install the hybrid PQC identity");
                }
                Ok(identity)
            }
            Err(error) => Err(error).context("could not read the hybrid PQC identity"),
        }
    }

    pub(crate) fn persisted_bytes(&self) -> Result<Zeroizing<Vec<u8>>> {
        let mut seed = self.ml_kem.to_seed()
            .context("ML-KEM identity could not export its seed for persistent storage")?;
        let mut x25519_secret = self.x25519.to_bytes();
        let mut bytes = Zeroizing::new(Vec::with_capacity(IDENTITY_FILE_LEN));
        bytes.extend_from_slice(seed.as_slice());
        bytes.extend_from_slice(x25519_secret.as_slice());
        seed.zeroize();
        x25519_secret.zeroize();
        if bytes.len() != IDENTITY_FILE_LEN {
            bail!("internal hybrid PQC identity encoding has an unexpected length");
        }

        Ok(bytes)
    }

    pub(crate) fn from_persisted_bytes(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != IDENTITY_FILE_LEN {
            bail!("hybrid PQC identity file must be exactly {IDENTITY_FILE_LEN} bytes");
        }
        let seed = Seed::try_from(&bytes[..64])
            .context("saved ML-KEM-768 seed has an invalid length")?;
        let x25519_bytes: [u8; X25519_KEY_LEN] = bytes[64..]
            .try_into()
            .map_err(|_| anyhow::anyhow!("saved X25519 private key has an invalid length"))?;
        Ok(Self {
            ml_kem: DecapsulationKey768::from_seed(seed),
            x25519: StaticSecret::from(x25519_bytes),
        })
    }

    pub fn public_bundle(&self) -> PqcPublicBundle {
        let x25519_public = X25519PublicKey::from(&self.x25519).to_bytes();
        let ml_kem_public = self.ml_kem.encapsulation_key().to_bytes();
        PqcPublicBundle {
            x25519_public,
            ml_kem_public: ml_kem_public.as_slice().to_vec(),
        }
    }

    pub fn announcement_capability(&self) -> String {
        self.public_bundle().announcement_capability()
    }

    pub fn unlock_offer(&self, offer: &FileOffer, local_peer_id: &str) -> Result<(TransferKey, [u8; 32])> {
        if offer.protocol_version != 4 {
            bail!("hybrid PQC envelope unwrapping is only valid for P2P protocol v4");
        }
        let envelopes = decode_recipient_envelopes(&offer.key_b64)?;
        let mut matching = envelopes.iter()
            .filter(|envelope| envelope.recipient_peer_id == local_peer_id);
        let envelope = matching.next()
            .context("this device has no recipient-specific key envelope in the file offer")?;
        if matching.next().is_some() {
            bail!("file offer contains duplicate key envelopes for this device");
        }
        let context = FileEnvelopeContext::from_offer(offer, local_peer_id)?;
        let (key, capability) = self.open_envelope(&context, envelope)?;
        Ok((TransferKey(key), capability))
    }

    fn open_envelope(
        &self,
        context: &FileEnvelopeContext<'_>,
        envelope: &RecipientKeyEnvelope,
    ) -> Result<([u8; 32], [u8; 32])> {
        let ephemeral_bytes = STANDARD.decode(&envelope.ephemeral_x25519_public_b64)
            .context("invalid ephemeral X25519 public-key encoding")?;
        let ephemeral_bytes: [u8; X25519_KEY_LEN] = ephemeral_bytes.try_into()
            .map_err(|_| anyhow::anyhow!("ephemeral X25519 public key must be exactly 32 bytes"))?;
        let ephemeral_public = X25519PublicKey::from(ephemeral_bytes);
        let dh = self.x25519.diffie_hellman(&ephemeral_public);
        if !dh.was_contributory() {
            bail!("recipient envelope contains a non-contributory X25519 public key");
        }

        let kem_ciphertext_bytes = STANDARD.decode(&envelope.ml_kem_ciphertext_b64)
            .context("invalid ML-KEM-768 ciphertext encoding")?;
        let kem_ciphertext: ml_kem::Ciphertext<MlKem768> =
            ml_kem::Ciphertext::<MlKem768>::try_from(kem_ciphertext_bytes.as_slice())
                .context("ML-KEM-768 ciphertext has an invalid length")?;
        let mut kem_shared = self.ml_kem.decapsulate(&kem_ciphertext);

        let context_bytes = context.encode();
        let mut ikm = [0_u8; 64];
        ikm[..32].copy_from_slice(dh.as_bytes());
        ikm[32..].copy_from_slice(kem_shared.as_slice());
        kem_shared.as_mut_slice().zeroize();
        let mut wrap_key = derive_wrap_key(&context_bytes, &ikm)?;
        ikm.zeroize();

        let nonce_bytes = STANDARD.decode(&envelope.wrap_nonce_b64)
            .context("invalid recipient-envelope AES-GCM nonce encoding")?;
        let nonce: [u8; WRAP_NONCE_LEN] = nonce_bytes.try_into()
            .map_err(|_| anyhow::anyhow!("recipient-envelope AES-GCM nonce must be exactly 12 bytes"))?;
        let wrapped = STANDARD.decode(&envelope.wrapped_secrets_b64)
            .context("invalid wrapped file-secret encoding")?;
        let aad = envelope_aad(&context_bytes, &ephemeral_bytes, &kem_ciphertext_bytes);
        let cipher_result = Aes256Gcm::new_from_slice(&wrap_key);
        wrap_key.zeroize();
        let cipher = cipher_result
            .map_err(|_| anyhow::anyhow!("invalid derived AES-256-GCM wrapping key"))?;
        let mut plaintext = cipher.decrypt(
            Nonce::from_slice(&nonce),
            Payload { msg: &wrapped, aad: &aad },
        ).map_err(|_| anyhow::anyhow!("recipient-specific PQC file-key envelope authentication failed"))?;
        if plaintext.len() != 64 {
            plaintext.zeroize();
            bail!("recipient-specific PQC envelope did not contain exactly 64 secret bytes");
        }
        let mut file_key = [0_u8; 32];
        let mut capability = [0_u8; 32];
        file_key.copy_from_slice(&plaintext[..32]);
        capability.copy_from_slice(&plaintext[32..]);
        plaintext.zeroize();
        if envelope.capability_commitment_b64
            != capability_commitment(&context_bytes, &capability)
        {
            file_key.zeroize();
            capability.zeroize();
            bail!("recipient-specific PQC envelope capability commitment is invalid");
        }
        Ok((file_key, capability))
    }
}

#[derive(Debug, Clone)]
pub struct FileEnvelopeContext<'a> {
    pub transfer_id: &'a str,
    pub total_bytes: u64,
    pub encrypted_bytes: u64,
    pub total_chunks: u32,
    pub sha256: &'a str,
    pub nonce_prefix: [u8; 4],
    pub recipient_peer_id: &'a str,
}

impl<'a> FileEnvelopeContext<'a> {
    pub fn from_offer(offer: &'a FileOffer, recipient_peer_id: &'a str) -> Result<Self> {
        let nonce_bytes = STANDARD.decode(&offer.nonce_b64)
            .context("invalid P2P v4 nonce prefix in the file offer")?;
        let nonce_prefix: [u8; 4] = nonce_bytes.try_into()
            .map_err(|_| anyhow::anyhow!("P2P v4 nonce prefix must contain exactly four bytes"))?;
        Ok(Self {
            transfer_id: &offer.transfer_id,
            total_bytes: offer.total_bytes,
            encrypted_bytes: offer.encrypted_bytes,
            total_chunks: offer.total_chunks,
            sha256: &offer.sha256,
            nonce_prefix,
            recipient_peer_id,
        })
    }

    fn encode(&self) -> Vec<u8> {
        let mut output = b"TheMatrix/PQC-file-key-envelope/v1\\0".to_vec();
        push_length_prefixed(&mut output, self.transfer_id.as_bytes());
        output.extend_from_slice(&self.total_bytes.to_be_bytes());
        output.extend_from_slice(&self.encrypted_bytes.to_be_bytes());
        output.extend_from_slice(&self.total_chunks.to_be_bytes());
        push_length_prefixed(&mut output, self.sha256.as_bytes());
        output.extend_from_slice(&self.nonce_prefix);
        push_length_prefixed(&mut output, self.recipient_peer_id.as_bytes());
        output
    }
}

fn push_length_prefixed(output: &mut Vec<u8>, value: &[u8]) {
    output.extend_from_slice(&(value.len() as u32).to_be_bytes());
    output.extend_from_slice(value);
}

fn derive_wrap_key(context: &[u8], ikm: &[u8; 64]) -> Result<[u8; 32]> {
    let salt = Sha256::digest(context);
    let hkdf = Hkdf::<Sha256>::new(Some(&salt), ikm);
    let mut key = [0_u8; 32];
    hkdf.expand(KEY_ENVELOPE_KDF_INFO, &mut key)
        .map_err(|_| anyhow::anyhow!("HKDF could not derive the AES-256-GCM envelope key"))?;
    Ok(key)
}

fn envelope_aad(context: &[u8], ephemeral_x25519: &[u8], ml_kem_ciphertext: &[u8]) -> Vec<u8> {
    let mut aad = context.to_vec();
    push_length_prefixed(&mut aad, ephemeral_x25519);
    push_length_prefixed(&mut aad, ml_kem_ciphertext);
    aad
}

fn capability_commitment(context: &[u8], capability: &[u8; 32]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"TheMatrix/PQC-file-capability-commitment/v1\0");
    hasher.update(context);
    hasher.update(capability);
    STANDARD.encode(hasher.finalize())
}

pub fn create_recipient_envelope(
    context: &FileEnvelopeContext<'_>,
    recipient: &PqcPublicBundle,
    file_key: &[u8; 32],
    capability: &[u8; 32],
) -> Result<RecipientKeyEnvelope> {
    if context.recipient_peer_id.parse::<libp2p::PeerId>().is_err() {
        bail!("recipient key envelope requires a valid libp2p Peer ID");
    }
    if recipient.ml_kem_public.len() != ML_KEM_768_PUBLIC_KEY_LEN {
        bail!("recipient ML-KEM-768 public key has an invalid length");
    }
    let encoded_key: ml_kem::kem::Key<EncapsulationKey768> =
        ml_kem::kem::Key::<EncapsulationKey768>::try_from(recipient.ml_kem_public.as_slice())
            .context("recipient ML-KEM-768 public key has an invalid encoding")?;
    let kem_public = EncapsulationKey768::new(&encoded_key)
        .map_err(|_| anyhow::anyhow!("recipient ML-KEM-768 public key failed validation"))?;

    let ephemeral = EphemeralSecret::random_from_rng(OsRng);
    let ephemeral_public = X25519PublicKey::from(&ephemeral);
    let recipient_x25519 = X25519PublicKey::from(recipient.x25519_public);
    let dh = ephemeral.diffie_hellman(&recipient_x25519);
    if !dh.was_contributory() {
        bail!("recipient X25519 public key is non-contributory");
    }

    let (kem_ciphertext, mut kem_shared) = kem_public.encapsulate();
    let kem_ciphertext_bytes = kem_ciphertext.as_slice();
    let context_bytes = context.encode();
    let mut ikm = [0_u8; 64];
    ikm[..32].copy_from_slice(dh.as_bytes());
    ikm[32..].copy_from_slice(kem_shared.as_slice());
    kem_shared.as_mut_slice().zeroize();
    let mut wrap_key = derive_wrap_key(&context_bytes, &ikm)?;
    ikm.zeroize();

    let mut nonce = [0_u8; WRAP_NONCE_LEN];
    OsRng.try_fill_bytes(&mut nonce)
        .context("secure random source failed while creating a PQC envelope nonce")?;
    let mut plaintext = [0_u8; 64];
    plaintext[..32].copy_from_slice(file_key);
    plaintext[32..].copy_from_slice(capability);
    let aad = envelope_aad(
        &context_bytes,
        ephemeral_public.as_bytes(),
        kem_ciphertext_bytes,
    );
    let cipher_result = Aes256Gcm::new_from_slice(&wrap_key);
    wrap_key.zeroize();
    let cipher = cipher_result
        .map_err(|_| anyhow::anyhow!("invalid derived AES-256-GCM wrapping key"))?;
    let wrapped_result = cipher.encrypt(
        Nonce::from_slice(&nonce),
        Payload { msg: &plaintext, aad: &aad },
    );
    plaintext.zeroize();
    let wrapped = wrapped_result
        .map_err(|_| anyhow::anyhow!("could not encrypt recipient-specific file-key envelope"))?;

    Ok(RecipientKeyEnvelope {
        recipient_peer_id: context.recipient_peer_id.to_owned(),
        ephemeral_x25519_public_b64: STANDARD.encode(ephemeral_public.as_bytes()),
        ml_kem_ciphertext_b64: STANDARD.encode(kem_ciphertext_bytes),
        wrap_nonce_b64: STANDARD.encode(nonce),
        wrapped_secrets_b64: STANDARD.encode(wrapped),
        capability_commitment_b64: capability_commitment(&context_bytes, capability),
    })
}

pub fn encode_recipient_envelopes(envelopes: &[RecipientKeyEnvelope]) -> Result<String> {
    validate_recipient_envelopes(envelopes)?;
    let bytes = serde_json::to_vec(envelopes)
        .context("could not serialize recipient-specific PQC key envelopes")?;
    Ok(STANDARD.encode(bytes))
}

pub fn decode_recipient_envelopes(encoded: &str) -> Result<Vec<RecipientKeyEnvelope>> {
    if encoded.len() > MAX_ENCODED_RECIPIENT_ENVELOPES_LEN {
        bail!("P2P v4 recipient envelope list exceeds its encoded size limit");
    }
    let bytes = STANDARD.decode(encoded)
        .context("invalid recipient-specific PQC envelope-list encoding")?;
    let envelopes: Vec<RecipientKeyEnvelope> = serde_json::from_slice(&bytes)
        .context("invalid recipient-specific PQC envelope-list JSON")?;
    validate_recipient_envelopes(&envelopes)?;
    Ok(envelopes)
}

pub fn validate_recipient_envelopes(envelopes: &[RecipientKeyEnvelope]) -> Result<()> {
    if envelopes.is_empty() || envelopes.len() > MAX_RECIPIENT_ENVELOPES {
        bail!("P2P v4 offer must contain between 1 and {MAX_RECIPIENT_ENVELOPES} recipient key envelopes");
    }
    let mut recipients = HashSet::with_capacity(envelopes.len());
    for envelope in envelopes {
        if envelope.recipient_peer_id.parse::<libp2p::PeerId>().is_err()
            || !recipients.insert(envelope.recipient_peer_id.as_str())
        {
            bail!("P2P v4 offer contains an invalid or duplicate recipient Peer ID");
        }
        let x25519 = STANDARD.decode(&envelope.ephemeral_x25519_public_b64)
            .context("invalid ephemeral X25519 public key in recipient envelope")?;
        let kem_ciphertext = STANDARD.decode(&envelope.ml_kem_ciphertext_b64)
            .context("invalid ML-KEM-768 ciphertext in recipient envelope")?;
        let nonce = STANDARD.decode(&envelope.wrap_nonce_b64)
            .context("invalid AES-GCM nonce in recipient envelope")?;
        let wrapped = STANDARD.decode(&envelope.wrapped_secrets_b64)
            .context("invalid wrapped secrets in recipient envelope")?;
        let commitment = STANDARD.decode(&envelope.capability_commitment_b64)
            .context("invalid capability commitment in recipient envelope")?;
        if x25519.len() != X25519_KEY_LEN
            || kem_ciphertext.len() != ML_KEM_768_CIPHERTEXT_LEN
            || nonce.len() != WRAP_NONCE_LEN
            || wrapped.len() != WRAPPED_SECRETS_LEN
            || commitment.len() != 32
        {
            bail!("P2P v4 recipient envelope contains a field with an invalid cryptographic length");
        }
    }
    Ok(())
}

/// Unwrap this device's v4 envelope and attach only the local secret copy to
/// the in-memory offer state. Callers must not persist or publish that mutated
/// offer; provider catalogues and room inventories retain only public envelopes.
pub fn unwrap_offer_for_device(
    offer: &mut FileOffer,
    identity: &PqcIdentity,
    local_peer_id: &str,
) -> Result<()> {
    if offer.protocol_version != 4 {
        return Ok(());
    }
    let (file_key, mut capability) = identity.unlock_offer(offer, local_peer_id)?;
    offer.capability_b64 = encode_local_secrets(&file_key, &capability);
    capability.zeroize();
    Ok(())
}

pub fn encode_local_secrets(file_key: &TransferKey, capability: &[u8; 32]) -> String {
    let mut bytes = [0_u8; 64];
    bytes[..32].copy_from_slice(&file_key.0);
    bytes[32..].copy_from_slice(capability);
    let encoded = STANDARD.encode(bytes);
    bytes.zeroize();
    encoded
}

fn decode_local_secrets(encoded: &str) -> Result<([u8; 32], [u8; 32])> {
    let mut bytes = STANDARD.decode(encoded)
        .context("invalid locally unwrapped PQC file-secret encoding")?;
    if bytes.len() != 64 {
        bytes.zeroize();
        bail!("locally unwrapped PQC secrets must contain exactly 64 bytes");
    }
    let mut file_key = [0_u8; 32];
    let mut capability = [0_u8; 32];
    file_key.copy_from_slice(&bytes[..32]);
    capability.copy_from_slice(&bytes[32..]);
    bytes.zeroize();
    Ok((file_key, capability))
}

pub fn file_key_from_offer(offer: &FileOffer) -> Result<TransferKey> {
    if offer.protocol_version == 4 {
        let (key, _) = decode_local_secrets(&offer.capability_b64)?;
        Ok(TransferKey(key))
    } else {
        crate::crypto::decode_key(&offer.key_b64)
    }
}

/// Return whether a public v4 manifest contains exactly one envelope for
/// this device. This is used to avoid listing stale room seeds that the local
/// device could never decrypt; full envelope authentication still occurs on
/// download before any data request is sent.
pub fn offer_has_recipient(offer: &FileOffer, recipient_peer_id: &str) -> Result<bool> {
    if offer.protocol_version != 4 {
        return Ok(true);
    }
    let envelopes = decode_recipient_envelopes(&offer.key_b64)?;
    Ok(envelopes.iter().any(|envelope| envelope.recipient_peer_id == recipient_peer_id))
}

/// Return a public offer containing only the envelope addressed to one device.
/// This keeps live seed-inventory replies small even when the original room
/// manifest contains hundreds of recipient envelopes.
pub fn filter_offer_for_recipient(offer: &FileOffer, recipient_peer_id: &str) -> Result<Option<FileOffer>> {
    if offer.protocol_version != 4 {
        return Ok(Some(offer.clone()));
    }
    let envelopes = decode_recipient_envelopes(&offer.key_b64)?;
    let mut matching = envelopes.into_iter().filter(|item| item.recipient_peer_id == recipient_peer_id);
    let Some(envelope) = matching.next() else { return Ok(None); };
    if matching.next().is_some() {
        bail!("P2P v4 offer contains duplicate recipient envelopes for this device");
    }
    let mut filtered = offer.clone();
    filtered.key_b64 = encode_recipient_envelopes(&[envelope])?;
    Ok(Some(filtered))
}

pub fn capability_for_file_request(offer: &FileOffer) -> Result<String> {
    if offer.protocol_version == 4 {
        let (mut file_key, mut capability) = decode_local_secrets(&offer.capability_b64)?;
        let encoded = STANDARD.encode(capability);
        file_key.zeroize();
        capability.zeroize();
        Ok(encoded)
    } else {
        Ok(offer.capability_b64.clone())
    }
}

pub fn verify_file_request_capability(
    offer: &FileOffer,
    recipient_peer_id: &str,
    capability_b64: &str,
) -> Result<bool> {
    if offer.protocol_version != 4 {
        return Ok(capability_b64 == offer.capability_b64);
    }
    let envelopes = decode_recipient_envelopes(&offer.key_b64)?;
    let mut matching = envelopes.iter()
        .filter(|envelope| envelope.recipient_peer_id == recipient_peer_id);
    let Some(envelope) = matching.next() else {
        return Ok(false);
    };
    if matching.next().is_some() {
        return Ok(false);
    }
    let capability_bytes = Zeroizing::new(
        STANDARD.decode(capability_b64)
            .context("invalid recipient P2P capability encoding")?,
    );
    if capability_bytes.len() != 32 {
        return Ok(false);
    }
    let mut capability = [0_u8; 32];
    capability.copy_from_slice(&capability_bytes);
    let context = FileEnvelopeContext::from_offer(offer, recipient_peer_id)?;
    let valid = envelope.capability_commitment_b64
        == capability_commitment(&context.encode(), &capability);
    capability.zeroize();
    Ok(valid)
}

fn restrict_private_file_permissions(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("could not restrict permissions on {}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_SHA256: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn context<'a>(transfer_id: &'a str, recipient_peer_id: &'a str) -> FileEnvelopeContext<'a> {
        FileEnvelopeContext {
            transfer_id,
            total_bytes: 73_921,
            encrypted_bytes: 73_985,
            total_chunks: 4,
            sha256: TEST_SHA256,
            nonce_prefix: [9_u8; 4],
            recipient_peer_id,
        }
    }

    #[test]
    fn hybrid_envelope_round_trips_file_key_and_recipient_capability() {
        let sender = PqcIdentity::generate().expect("generate sender identity");
        let recipient = PqcIdentity::generate().expect("generate recipient identity");
        let peer_id = libp2p::PeerId::random().to_string();
        let ctx = context("pqc-envelope-round-trip", &peer_id);
        let file_key = [0x31_u8; 32];
        let capability = [0x92_u8; 32];
        let envelope = create_recipient_envelope(
            &ctx, &recipient.public_bundle(), &file_key, &capability,
        ).expect("create hybrid envelope");
        let (received_key, received_capability) = recipient
            .open_envelope(&ctx, &envelope)
            .expect("open hybrid envelope");
        assert_eq!(received_key, file_key);
        assert_eq!(received_capability, capability);
        assert_ne!(sender.public_bundle(), recipient.public_bundle());
    }

    #[test]
    fn envelope_is_bound_to_recipient_and_transfer_context() {
        let recipient = PqcIdentity::generate().expect("generate recipient identity");
        let peer_id = libp2p::PeerId::random().to_string();
        let ctx = context("pqc-context-bound", &peer_id);
        let envelope = create_recipient_envelope(
            &ctx, &recipient.public_bundle(), &[3_u8; 32], &[4_u8; 32],
        ).expect("create envelope");
        let wrong_peer_id = libp2p::PeerId::random().to_string();
        let wrong_peer = context("pqc-context-bound", &wrong_peer_id);
        assert!(recipient.open_envelope(&wrong_peer, &envelope).is_err());
        let wrong_file = context("different-transfer", &peer_id);
        assert!(recipient.open_envelope(&wrong_file, &envelope).is_err());
    }

    #[test]
    fn envelope_list_rejects_duplicates_and_oversized_lists() {
        let recipient = PqcIdentity::generate().expect("generate recipient identity");
        let peer_id = libp2p::PeerId::random().to_string();
        let ctx = context("pqc-envelope-list", &peer_id);
        let envelope = create_recipient_envelope(
            &ctx, &recipient.public_bundle(), &[5_u8; 32], &[6_u8; 32],
        ).expect("create envelope");
        assert!(validate_recipient_envelopes(&[envelope.clone(), envelope]).is_err());
        let excessive = (0..=MAX_RECIPIENT_ENVELOPES)
            .map(|i| {
                let mut value = RecipientKeyEnvelope {
                    recipient_peer_id: libp2p::PeerId::random().to_string(),
                    ephemeral_x25519_public_b64: STANDARD.encode([1_u8; 32]),
                    ml_kem_ciphertext_b64: STANDARD.encode(vec![2_u8; ML_KEM_768_CIPHERTEXT_LEN]),
                    wrap_nonce_b64: STANDARD.encode([3_u8; 12]),
                    wrapped_secrets_b64: STANDARD.encode([4_u8; WRAPPED_SECRETS_LEN]),
                    capability_commitment_b64: STANDARD.encode([5_u8; 32]),
                };
                if i == 0 {
                    value.recipient_peer_id = peer_id.clone();
                }
                value
            }).collect::<Vec<_>>();
        assert_eq!(excessive.len(), MAX_RECIPIENT_ENVELOPES + 1);
        validate_recipient_envelopes(&excessive[..MAX_RECIPIENT_ENVELOPES])
            .expect("the full supported 256-device envelope capacity must validate");
        let encoded = encode_recipient_envelopes(&excessive[..MAX_RECIPIENT_ENVELOPES])
            .expect("the full supported recipient set must fit the encoded envelope bound");
        let decoded = decode_recipient_envelopes(&encoded)
            .expect("the full supported recipient set must round-trip");
        assert_eq!(decoded.len(), MAX_RECIPIENT_ENVELOPES);
        assert!(validate_recipient_envelopes(&excessive).is_err());
    }

    #[test]
    fn public_capability_round_trips_and_rejects_tampering() {
        let identity = PqcIdentity::generate().expect("generate identity");
        let capability = identity.announcement_capability();
        let parsed = PqcPublicBundle::from_announcement_capability(&capability)
            .expect("parse signed public capability");
        assert_eq!(parsed, identity.public_bundle());
        let malformed = format!("{PQC_KEY_CAPABILITY_PREFIX}{}.{}", STANDARD.encode([0_u8; 32]), STANDARD.encode([0_u8; 9]));
        assert!(PqcPublicBundle::from_announcement_capability(&malformed).is_err());
    }

    #[test]
    fn v4_inventory_recipient_filter_hides_offers_for_other_devices() {
        let recipient = PqcIdentity::generate().expect("generate recipient");
        let recipient_peer = libp2p::PeerId::random().to_string();
        let other_peer = libp2p::PeerId::random().to_string();
        let ctx = context("pqc-inventory-recipient-filter", &recipient_peer);
        let envelope = create_recipient_envelope(
            &ctx, &recipient.public_bundle(), &[8_u8; 32], &[9_u8; 32],
        ).expect("create recipient envelope");
        let offer = FileOffer {
            protocol_version: 4,
            transfer_id: ctx.transfer_id.to_owned(),
            origin_room_id: None,
            filename: "visible-to-one-device.bin".to_owned(),
            total_bytes: ctx.total_bytes,
            encrypted_bytes: ctx.encrypted_bytes,
            total_chunks: ctx.total_chunks,
            sha256: ctx.sha256.to_owned(),
            key_b64: encode_recipient_envelopes(&[envelope]).expect("encode envelope"),
            nonce_b64: STANDARD.encode(ctx.nonce_prefix),
            capability_b64: String::new(),
        };
        assert!(offer_has_recipient(&offer, &recipient_peer).expect("check intended recipient"));
        assert!(!offer_has_recipient(&offer, &other_peer).expect("check unrelated device"));
        let filtered = filter_offer_for_recipient(&offer, &recipient_peer)
            .expect("filter device inventory offer")
            .expect("intended recipient receives one envelope");
        let filtered_envelopes = decode_recipient_envelopes(&filtered.key_b64)
            .expect("decode filtered inventory envelope");
        assert_eq!(filtered_envelopes.len(), 1);
        assert_eq!(filtered_envelopes[0].recipient_peer_id, recipient_peer);
        assert!(filter_offer_for_recipient(&offer, &other_peer)
            .expect("filter unrelated device inventory")
            .is_none());
    }

    #[test]
    fn recipient_capability_is_bound_to_device_manifest_and_envelope() {
        let recipient = PqcIdentity::generate().expect("generate recipient identity");
        let recipient_peer_id = libp2p::PeerId::random().to_string();
        let context = context("pqc-provider-authorization", &recipient_peer_id);
        let file_key = [0x27_u8; 32];
        let capability = [0x84_u8; 32];
        let envelope = create_recipient_envelope(
            &context,
            &recipient.public_bundle(),
            &file_key,
            &capability,
        ).expect("create recipient envelope");
        let offer = FileOffer {
            protocol_version: 4,
            transfer_id: context.transfer_id.to_owned(),
            origin_room_id: None,
            filename: "pqc.bin".to_owned(),
            total_bytes: context.total_bytes,
            encrypted_bytes: context.encrypted_bytes,
            total_chunks: context.total_chunks,
            sha256: context.sha256.to_owned(),
            key_b64: encode_recipient_envelopes(std::slice::from_ref(&envelope))
                .expect("encode public envelope"),
            nonce_b64: STANDARD.encode(context.nonce_prefix),
            capability_b64: String::new(),
        };
        crate::transfer::validate_file_offer(&offer).expect("validate public v4 offer");

        let (unwrapped_key, unwrapped_capability) = recipient
            .unlock_offer(&offer, &recipient_peer_id)
            .expect("recipient unwraps only its own envelope");
        assert_eq!(unwrapped_key.0, file_key);
        assert_eq!(unwrapped_capability, capability);

        let mut local_offer = offer.clone();
        local_offer.capability_b64 = encode_local_secrets(&unwrapped_key, &unwrapped_capability);
        let request_capability = capability_for_file_request(&local_offer)
            .expect("derive requester capability");
        assert!(verify_file_request_capability(
            &offer,
            &recipient_peer_id,
            &request_capability,
        ).expect("verify recipient capability"));
        assert!(!verify_file_request_capability(
            &offer,
            &libp2p::PeerId::random().to_string(),
            &request_capability,
        ).expect("reject a different device"));
        assert!(!verify_file_request_capability(
            &offer,
            &recipient_peer_id,
            &STANDARD.encode([0x55_u8; 32]),
        ).expect("reject an unrelated token"));

        let altered_manifest = FileOffer {
            sha256: "b".repeat(64),
            ..offer.clone()
        };
        assert!(recipient.unlock_offer(&altered_manifest, &recipient_peer_id).is_err());

        let mut altered_envelope = envelope;
        altered_envelope.capability_commitment_b64 = STANDARD.encode([0_u8; 32]);
        let altered_envelope_offer = FileOffer {
            key_b64: encode_recipient_envelopes(&[altered_envelope])
                .expect("encode altered envelope"),
            ..offer
        };
        assert!(recipient.unlock_offer(&altered_envelope_offer, &recipient_peer_id).is_err());
    }

    #[tokio::test]
    async fn hybrid_identity_survives_restart() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-pqc-identity-{}", uuid::Uuid::new_v4()));
        let first = PqcIdentity::load_or_create(&directory).await.expect("create identity");
        let public = first.public_bundle();
        let second = PqcIdentity::load_or_create(&directory).await.expect("reload identity");
        assert_eq!(public, second.public_bundle());
        let metadata = tokio::fs::metadata(directory.join(IDENTITY_FILE)).await
            .expect("inspect identity file");
        assert_eq!(metadata.len(), IDENTITY_FILE_LEN as u64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                metadata.permissions().mode() & 0o777,
                0o600,
                "PQC device identity must be owner-only from file creation",
            );
        }
        tokio::fs::remove_dir_all(directory).await.expect("remove test directory");
    }
}
