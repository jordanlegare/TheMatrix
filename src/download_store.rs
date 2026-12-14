use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Resolve the one user-visible download location used by both frontends.
/// Prefer the OS/XDG Downloads location; when it is unavailable, fall back to
/// ~/Downloads before using the application-data directory as a last resort.
pub fn default_downloads_dir(data_dir: &Path) -> PathBuf {
    resolve_downloads_dir(
        dirs::download_dir(),
        dirs::home_dir(),
        data_dir,
    )
}

fn resolve_downloads_dir(
    download_dir: Option<PathBuf>,
    home_dir: Option<PathBuf>,
    data_dir: &Path,
) -> PathBuf {
    download_dir
        .or_else(|| home_dir.map(|home| home.join("Downloads")))
        .unwrap_or_else(|| data_dir.join("Downloads"))
        .join("TheMatrix")
}

/// Install a fully verified temporary file without ever replacing an existing
/// download. Prefer a same-filesystem hard link (atomic and no-clobber); fall
/// back to create_new plus a streamed copy on filesystems that do not support it.
fn restrict_download_permissions(path: &Path) -> Result<()> {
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

fn installed_filename_matches(filename: &str, requested_filename: &str, digest: &str) -> bool {
    let safe_name = Path::new(requested_filename)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .unwrap_or("received-file.bin");
    if filename == safe_name {
        return true;
    }

    let name_path = Path::new(safe_name);
    let stem = name_path.file_stem().and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("received-file");
    let extension = name_path.extension().and_then(|value| value.to_str());
    let digest_suffix: String = digest.chars().take(12).collect();
    let deterministic_name = match extension {
        Some(extension) => format!("{stem}-{digest_suffix}.{extension}"),
        None => format!("{stem}-{digest_suffix}"),
    };
    if filename == deterministic_name {
        return true;
    }

    let unique_prefix = format!("{stem}-{digest_suffix}-");
    let Some(unique_name) = filename.strip_prefix(&unique_prefix) else {
        return false;
    };
    let unique_id = match extension {
        Some(extension) => {
            let suffix = format!(".{extension}");
            let Some(value) = unique_name.strip_suffix(&suffix) else {
                return false;
            };
            value
        }
        None => unique_name,
    };
    uuid::Uuid::parse_str(unique_id).is_ok()
}

pub(crate) async fn hash_file(path: &Path) -> Result<String> {
    const HASH_BUFFER_SIZE: usize = 64 * 1024;
    let mut file = tokio::fs::File::open(path).await
        .with_context(|| format!("could not open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0_u8; HASH_BUFFER_SIZE];
    loop {
        let count = file.read(&mut buffer).await
            .with_context(|| format!("could not read {}", path.display()))?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Verify one exact installed path before the DHT is allowed to advertise it as
/// the plaintext copy associated with a completed download.
pub async fn verify_installed_file(path: &Path, total_bytes: u64, digest: &str) -> Result<()> {
    let metadata = tokio::fs::metadata(path).await
        .with_context(|| format!("could not inspect installed download {}", path.display()))?;
    if !metadata.is_file() || metadata.len() != total_bytes {
        bail!(
            "installed download {} is not a regular file of the expected {} bytes",
            path.display(),
            total_bytes
        );
    }
    let actual = hash_file(path).await?;
    if !actual.eq_ignore_ascii_case(digest) {
        bail!("installed download {} does not match its expected SHA-256", path.display());
    }
    Ok(())
}

/// Return an already-installed download only when its no-clobber filename,
/// exact length, and SHA-256 all match the incoming manifest.
pub async fn find_verified_existing_file(
    downloads_dir: &Path,
    filename: &str,
    total_bytes: u64,
    digest: &str,
) -> Result<Option<PathBuf>> {
    let mut directory = match tokio::fs::read_dir(downloads_dir).await {
        Ok(directory) => directory,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("could not scan Downloads for an existing verified file"),
    };
    while let Some(entry) = directory.next_entry().await
        .context("could not enumerate Downloads while checking for an existing verified file")?
    {
        let is_file = entry.file_type().await
            .map(|file_type| file_type.is_file())
            .unwrap_or(false);
        if !is_file {
            continue;
        }
        let candidate_name = entry.file_name().to_string_lossy().into_owned();
        if !installed_filename_matches(&candidate_name, filename, digest) {
            continue;
        }
        let length_matches = entry.metadata().await
            .map(|metadata| metadata.len() == total_bytes)
            .unwrap_or(false);
        if !length_matches {
            continue;
        }
        match hash_file(&entry.path()).await {
            Ok(actual) if actual.eq_ignore_ascii_case(digest) => return Ok(Some(entry.path())),
            Ok(_) | Err(_) => {}
        }
    }
    Ok(None)
}

pub async fn install_verified_file(
    temporary: &Path,
    downloads_dir: &Path,
    filename: &str,
    digest: &str,
) -> Result<PathBuf> {
    tokio::fs::create_dir_all(downloads_dir)
        .await
        .context("could not create Downloads directory")?;
    // Every output is decrypted plaintext. Restrict the source before creating
    // a hard link so the final destination inherits owner-only permissions.
    restrict_download_permissions(temporary)?;

    let safe_name = Path::new(filename)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")
        .unwrap_or("received-file.bin");
    let name_path = Path::new(safe_name);
    let stem = name_path.file_stem().and_then(|value| value.to_str())
        .filter(|value| !value.is_empty())
        .unwrap_or("received-file");
    let extension = name_path.extension().and_then(|value| value.to_str());
    let digest_suffix: String = digest.chars().take(12).collect();
    let digest_suffix = if digest_suffix.is_empty() { "download".to_owned() } else { digest_suffix };

    for attempt in 0..128 {
        let candidate_name = match attempt {
            0 => safe_name.to_owned(),
            1 => match extension {
                Some(extension) => format!("{stem}-{digest_suffix}.{extension}"),
                None => format!("{stem}-{digest_suffix}"),
            },
            _ => {
                let unique = uuid::Uuid::new_v4();
                match extension {
                    Some(extension) => format!("{stem}-{digest_suffix}-{unique}.{extension}"),
                    None => format!("{stem}-{digest_suffix}-{unique}"),
                }
            }
        };
        let destination = downloads_dir.join(candidate_name);

        match tokio::fs::hard_link(temporary, &destination).await {
            Ok(()) => {
                // The verified bytes are now installed under a unique name.
                // Failure to remove the temporary link is cleanup-only.
                let _ = tokio::fs::remove_file(temporary).await;
                return Ok(destination);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(link_error) => {
                // Some filesystems do not support hard links. create_new keeps
                // the same no-clobber guarantee even though the fallback copy
                // is visible while it is being written.
                match tokio::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&destination)
                    .await
                {
                    Ok(mut output) => {
                        if let Err(error) = restrict_download_permissions(&destination) {
                            let _ = tokio::fs::remove_file(&destination).await;
                            return Err(error);
                        }
                        let copy_result = async {
                            let mut input = tokio::fs::File::open(temporary)
                                .await
                                .context("could not open verified temporary download")?;
                            tokio::io::copy(&mut input, &mut output)
                                .await
                                .context("could not copy verified download into Downloads")?;
                            output.flush().await
                                .context("could not flush installed download")?;
                            output.sync_all().await
                                .context("could not sync installed download")?;
                            Ok::<(), anyhow::Error>(())
                        }.await;

                        if let Err(copy_error) = copy_result {
                            let _ = tokio::fs::remove_file(&destination).await;
                            return Err(copy_error);
                        }
                        let _ = tokio::fs::remove_file(temporary).await;
                        return Ok(destination);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => {
                        return Err(error).with_context(|| {
                            format!(
                                "could not reserve download destination (hard-link fallback after: {link_error})"
                            )
                        });
                    }
                }
            }
        }
    }

    bail!("could not reserve a unique download filename after 128 attempts")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn downloads_fallback_prefers_home_downloads_over_hidden_app_data() {
        let data_dir = Path::new("/home/example/.local/share/thematrix");
        assert_eq!(
            resolve_downloads_dir(None, Some(PathBuf::from("/home/example")), data_dir),
            PathBuf::from("/home/example/Downloads/TheMatrix")
        );
    }

    #[tokio::test]
    async fn exact_seeded_download_path_must_exist_and_match_the_manifest() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-download-verify-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create directory");
        let path = directory.join("saved.bin");
        let bytes = b"saved plaintext";
        let digest = hex::encode(Sha256::digest(bytes));

        assert!(verify_installed_file(&path, bytes.len() as u64, &digest).await.is_err());
        tokio::fs::write(&path, bytes).await.expect("write saved file");
        verify_installed_file(&path, bytes.len() as u64, &digest)
            .await.expect("verify exact installed file");
        assert!(verify_installed_file(&path, bytes.len() as u64 + 1, &digest).await.is_err());

        tokio::fs::remove_dir_all(directory).await.expect("remove directory");
    }

    #[tokio::test]
    async fn existing_verified_download_is_detected_for_duplicate_transfers() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-download-dedup-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create download directory");
        let temporary = directory.join("source.part");
        let bytes = b"already installed and authenticated";
        tokio::fs::write(&temporary, bytes).await.expect("write temporary payload");
        let digest = hex::encode(Sha256::digest(bytes));
        let installed = install_verified_file(
            &temporary,
            &directory,
            "archive.tar.gz",
            &digest,
        ).await.expect("install verified download");

        let found = find_verified_existing_file(
            &directory,
            "archive.tar.gz",
            bytes.len() as u64,
            &digest,
        ).await.expect("search existing verified download");
        assert_eq!(found.as_deref(), Some(installed.as_path()));

        let wrong_digest = hex::encode(Sha256::digest(b"different payload with other bytes"));
        let not_found = find_verified_existing_file(
            &directory,
            "archive.tar.gz",
            bytes.len() as u64,
            &wrong_digest,
        ).await.expect("search with incorrect digest");
        assert!(not_found.is_none());

        let wrong_size = find_verified_existing_file(
            &directory,
            "archive.tar.gz",
            bytes.len() as u64 + 1,
            &digest,
        ).await.expect("search with incorrect size");
        assert!(wrong_size.is_none());

        tokio::fs::remove_dir_all(directory).await.expect("remove test directory");
    }

    #[tokio::test]
    async fn concurrent_downloads_never_replace_each_other() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-download-install-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create download directory");
        let first = directory.join("first.part");
        let second = directory.join("second.part");
        let first_bytes = b"first verified payload";
        let second_bytes = b"second verified payload";
        tokio::fs::write(&first, first_bytes).await.expect("write first temporary file");
        tokio::fs::write(&second, second_bytes).await.expect("write second temporary file");

        let first_digest = hex::encode(Sha256::digest(first_bytes));
        let second_digest = hex::encode(Sha256::digest(second_bytes));
        let (first_result, second_result) = tokio::join!(
            install_verified_file(&first, &directory, "same-name.bin", &first_digest),
            install_verified_file(&second, &directory, "same-name.bin", &second_digest),
        );
        let first_path = first_result.expect("install first payload");
        let second_path = second_result.expect("install second payload");

        assert_ne!(first_path, second_path);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&first_path).expect("inspect first file").permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(&second_path).expect("inspect second file").permissions().mode() & 0o777,
                0o600
            );
        }
        let first_saved = tokio::fs::read(&first_path).await.expect("read first saved file");
        let second_saved = tokio::fs::read(&second_path).await.expect("read second saved file");
        assert!(
            (first_saved == first_bytes && second_saved == second_bytes)
                || (first_saved == second_bytes && second_saved == first_bytes)
        );

        tokio::fs::remove_dir_all(&directory).await.expect("remove test directory");
    }
}
