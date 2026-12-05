use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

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
