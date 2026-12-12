//! One authenticated, immutable identity pair per protected SDK profile.
//! Called on a blocking thread while the engine holds both storage leases.
use crate::{atomic_file, crypto, pqc::{self, PqcIdentity}};
use anyhow::{Result, bail, ensure};
use libp2p::identity::Keypair;
use std::{fs, io::{ErrorKind, Read}, path::Path, sync::Arc};
use zeroize::Zeroizing;

pub(crate) const PEER_FILE: &str = "libp2p-identity.key";
const SEALED: &str = "mobile-identity-v1.bin";
const DOMAIN: &[u8] = b"TheMatrix/mobile-identity/v1";
const MARKER: &[u8] = b"Protected by TheMatrix mobile identity v1\n";
const LIMIT: usize = 4096;

pub(crate) type Identities = (Keypair, Arc<PqcIdentity>);

pub struct IdentityKey(crypto::TransferKey);

fn read(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    ensure!(meta.is_file() && meta.len() <= LIMIT as u64, "invalid identity file");
    let mut bytes = Zeroizing::new(Vec::with_capacity(LIMIT + 1));
    fs::File::open(path)?.take((LIMIT + 1) as u64).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= LIMIT, "oversized identity file");
    Ok(Some(bytes))
}

pub(crate) fn require_unprotected(root: &Path) -> Result<()> {
    match fs::symlink_metadata(root.join(SEALED)) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        _ => bail!("protected identity requires platform unlock"),
    }
}

fn decode(peer: &[u8], hybrid: &[u8]) -> Result<Identities> {
    Ok((Keypair::from_protobuf_encoding(peer)?, Arc::new(PqcIdentity::from_persisted_bytes(hybrid)?)))
}

impl IdentityKey {
    pub fn new(bytes: Vec<u8>) -> Result<Self> {
        let bytes = Zeroizing::new(bytes);
        ensure!(bytes.len() == crypto::KEY_LEN, "invalid wrapping material");
        let mut key = crypto::TransferKey([0; crypto::KEY_LEN]);
        key.0.copy_from_slice(&bytes);
        Ok(Self(key))
    }

    pub(crate) fn matrix_secrets(&self) -> Result<crate::mobile_matrix::MatrixSecrets> {
        crate::mobile_matrix::MatrixSecrets::derive(&self.0.0)
    }

    pub(crate) fn open(self, root: &Path) -> Result<Identities> {
        let vault = root.join(SEALED);
        let paths = [root.join(PEER_FILE), root.join(pqc::IDENTITY_FILE)];
        let old = [read(&paths[0])?, read(&paths[1])?];
        if read(&vault)?.is_none() {
            let (peer, hybrid) = match (&old[0], &old[1]) {
                (None, None) => (
                    Zeroizing::new(Keypair::generate_ed25519().to_protobuf_encoding()?),
                    PqcIdentity::generate()?.persisted_bytes()?,
                ),
                (Some(peer), Some(hybrid)) => {
                    decode(peer, hybrid)?;
                    (peer.clone(), hybrid.clone())
                }
                _ => bail!("incomplete legacy identity"),
            };
            let mut plain = Zeroizing::new(Vec::with_capacity(peer.len() + hybrid.len()));
            plain.extend_from_slice(&peer);
            plain.extend_from_slice(&hybrid);
            let nonce = crypto::generate_file_nonce()?;
            let mut envelope = nonce.to_vec();
            envelope.extend(crypto::encrypt_chunk(&self.0, &nonce, DOMAIN, &plain)?);
            atomic_file::create_private(&vault, &envelope)?;
        }

        // Read back and authenticate the actual commit before retiring either
        // legacy file. A crash between the two replacements is recoverable.
        let committed = read(&vault)?.ok_or_else(|| anyhow::anyhow!("identity missing"))?;
        ensure!(committed.len() > crypto::NONCE_LEN, "truncated identity");
        let (nonce, ciphertext) = committed.split_at(crypto::NONCE_LEN);
        let plain = Zeroizing::new(crypto::decrypt_chunk(&self.0, nonce.try_into()?, DOMAIN, ciphertext)?);
        ensure!(plain.len() > pqc::IDENTITY_FILE_LEN, "invalid identity pair");
        let (peer, hybrid) = plain.split_at(plain.len() - pqc::IDENTITY_FILE_LEN);
        let identities = decode(peer, hybrid)?;
        for (previous, expected) in old.iter().zip([peer, hybrid]) {
            if let Some(bytes) = previous {
                ensure!(bytes.as_slice() == MARKER || bytes.as_slice() == expected, "conflicting identity");
            }
        }
        // A retry may follow a failed directory sync during first publication.
        #[cfg(unix)]
        fs::File::open(root)?.sync_all()?;
        // Invalid legacy encodings prevent an older build minting replacements.
        for (path, previous) in paths.iter().zip(old) {
            if previous.as_ref().is_none_or(|bytes| bytes.as_slice() != MARKER) {
                atomic_file::replace(path, MARKER, None)?;
            }
        }
        #[cfg(unix)]
        fs::File::open(root)?.sync_all()?;
        Ok(identities)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> IdentityKey {
        IdentityKey::new(vec![13; 32]).unwrap()
    }

    #[test]
    fn migrate_both_keys_and_recover_interrupted_retirement() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let peer = Keypair::generate_ed25519();
        let hybrid = PqcIdentity::generate()?;
        let bytes = hybrid.persisted_bytes()?;
        fs::write(root.join(PEER_FILE), peer.to_protobuf_encoding()?)?;
        assert!(key().open(root).is_err());
        assert!(!root.join(SEALED).exists());
        fs::write(root.join(pqc::IDENTITY_FILE), bytes.as_slice())?;
        key().open(root)?;
        assert_eq!(fs::read(root.join(PEER_FILE))?, MARKER);
        fs::write(root.join(pqc::IDENTITY_FILE), bytes.as_slice())?;
        let (restored, pqc) = key().open(root)?;
        assert_eq!(restored.public(), peer.public());
        assert_eq!(pqc.announcement_capability(), hybrid.announcement_capability());
        assert_eq!(fs::read(root.join(pqc::IDENTITY_FILE))?, MARKER);
        assert!(require_unprotected(root).is_err());
        Ok(())
    }

    #[test]
    fn missing_corrupt_or_wrong_key_never_rotates_identity() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let path = root.join(SEALED);
        key().open(root)?;
        assert!(IdentityKey::new(vec![14; 32])?.open(root).is_err());
        let mut bytes = fs::read(&path)?;
        bytes[0] ^= 1;
        fs::write(&path, &bytes)?;
        assert!(key().open(root).is_err());
        assert_eq!(fs::read(&path)?, bytes);
        fs::remove_file(&path)?;
        assert!(key().open(root).is_err());
        assert!(!path.exists());
        Ok(())
    }
}
