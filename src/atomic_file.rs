use std::{
    fs::Permissions,
    io::{self, Write},
    path::{Path, PathBuf},
};

/// Write and sync a private sibling before replacing the destination. persist()
/// uses rename on Unix and MoveFileExW with REPLACE_EXISTING on Windows.
pub fn replace(path: &Path, bytes: &[u8], permissions: Option<Permissions>) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "destination has no parent directory",
        )
    })?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    if let Some(permissions) = permissions {
        temporary.as_file().set_permissions(permissions)?;
    }
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Publish a new credential only after its bytes are durable. A concurrent
/// creator or a previous login always retains ownership of the existing file.
pub(crate) fn create_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary
        .persist_noclobber(path)
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    std::fs::File::open(parent)?.sync_all()?;
    Ok(())
}

pub async fn replace_private(path: PathBuf, bytes: Vec<u8>) -> anyhow::Result<()> {
    tokio::task::spawn_blocking(move || replace(&path, &bytes, None)).await??;
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::{fs, os::windows::fs::OpenOptionsExt};

    #[test]
    fn sharing_violation_leaves_previous_commit_readable_until_retry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.json");
        replace(&path, b"first", None).unwrap();
        // Allow reading and writing, but deny FILE_SHARE_DELETE.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&path)
            .unwrap();
        assert!(replace(&path, b"second", None).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"first");
        drop(held);
        replace(&path, b"second", None).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
    }
}

#[cfg(test)]
mod create_tests {
    use super::*;

    #[test]
    fn existing_credentials_survive_a_competing_install() -> io::Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("session");
        create_private(&path, b"first")?;
        let error = create_private(&path, b"second").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path)?, b"first");
        assert_eq!(std::fs::read_dir(directory.path())?.count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(path)?.permissions().mode() & 0o077, 0);
        }
        Ok(())
    }
}
