//! The platform supplies two private, app-owned directories, never picker paths.
use std::{
    fs::{self, File, TryLockError},
    path::{Component, Path, PathBuf},
};

use thematrix::StoragePaths;

use crate::EngineError;

fn validate(path: &Path) -> Result<(), EngineError> {
    if !path.is_absolute()
        || path.parent().is_none()
        || path.components().any(|part| part == Component::ParentDir)
        || path.is_symlink()
    {
        return Err(EngineError::InvalidOptions);
    }
    Ok(())
}

fn separate(data: &Path, downloads: &Path) -> Result<(), EngineError> {
    if data.starts_with(downloads) || downloads.starts_with(data) {
        return Err(EngineError::InvalidOptions);
    }
    Ok(())
}

fn lock(path: &Path) -> Result<File, EngineError> {
    let marker = path.join(".thematrix-engine.lock");
    if marker.is_symlink() {
        return Err(EngineError::InvalidOptions);
    }
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(marker)
        .map_err(|_| EngineError::StorageUnavailable)?;
    file.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => EngineError::Busy,
        TryLockError::Error(_) => EngineError::StorageUnavailable,
    })?;
    Ok(file)
}

// Keep both advisory locks until after the runtime and its blocking work exit.
// Never unlink a lock file while another process could hold its inode.
pub fn acquire(data: PathBuf, downloads: PathBuf) -> Result<(StoragePaths, [File; 2]), EngineError> {
    validate(&data)?;
    validate(&downloads)?;
    separate(&data, &downloads)?;
    let prepare = |path: PathBuf| {
        fs::create_dir_all(&path)
            .and_then(|()| path.canonicalize())
            .map_err(|_| EngineError::StorageUnavailable)
    };
    let data_dir = prepare(data)?;
    let downloads_dir = prepare(downloads)?;
    separate(&data_dir, &downloads_dir)?;
    let locks = [lock(&data_dir)?, lock(&downloads_dir)?];
    Ok((StoragePaths { data_dir, downloads_dir }, locks))
}
