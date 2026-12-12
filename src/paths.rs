use std::path::PathBuf;

/// Application-owned state and the destination for verified downloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoragePaths {
    pub data_dir: PathBuf,
    pub downloads_dir: PathBuf,
}

impl StoragePaths {
    pub(crate) fn desktop() -> Self {
        let data_dir = app_data_dir();
        let downloads_dir = crate::download_store::default_downloads_dir(&data_dir);
        Self { data_dir, downloads_dir }
    }
}

/// Existing on-disk root shared by desktop, terminal and offline operation.
pub(crate) fn app_data_dir() -> PathBuf {
    resolve_app_data_dir(dirs::data_local_dir())
}

fn resolve_app_data_dir(local: Option<PathBuf>) -> PathBuf {
    local.unwrap_or_else(std::env::temp_dir).join("thematrix")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_platform_data_root_and_existing_directory_name() {
        let local = PathBuf::from("local data");
        assert_eq!(
            resolve_app_data_dir(Some(local.clone())),
            local.join("thematrix")
        );
    }

    #[test]
    fn missing_platform_root_uses_legacy_temp_location() {
        assert_eq!(
            resolve_app_data_dir(None),
            std::env::temp_dir().join("thematrix")
        );
    }
}
