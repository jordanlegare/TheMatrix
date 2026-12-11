use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use librqbit::{
    AddTorrent, AddTorrentOptions, Session,
    api::TorrentIdOrHash,
};
use tokio::sync::OnceCell;
use tracing::{info, warn};

use crate::{dht::DhtHandle, matrix::MatrixController};

const MAX_TORRENT_FILE_BYTES: u64 = 16 * 1024 * 1024;
const TORRENT_PROGRESS_INTERVAL: Duration = Duration::from_millis(750);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TorrentPhase {
    Downloading,
    DisconnectingTracker,
    SharingToRoom,
    Seeded,
    Failed,
}

impl TorrentPhase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Downloading => "Downloading via BitTorrent",
            Self::DisconnectingTracker => "Disconnecting from BitTorrent",
            Self::SharingToRoom => "Sharing with encrypted room peers",
            Self::Seeded => "Room seeding active",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TorrentJob {
    room_id: String,
    pub info_hash: String,
    pub name: String,
    pub completed_bytes: u64,
    pub total_bytes: u64,
    pub phase: TorrentPhase,
    pub shared_files: usize,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct TorrentManager {
    inner: Arc<TorrentManagerInner>,
}

struct TorrentManagerInner {
    output_dir: PathBuf,
    session: OnceCell<Arc<Session>>,
    imports: tokio::sync::Mutex<()>,
    jobs: RwLock<HashMap<String, TorrentJob>>,
}

impl TorrentManager {
    pub fn new(downloads_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(TorrentManagerInner {
                output_dir: downloads_dir.join("torrent-intake"),
                session: OnceCell::new(),
                imports: tokio::sync::Mutex::new(()),
                jobs: RwLock::new(HashMap::new()),
            }),
        }
    }

    pub fn snapshot(&self) -> Vec<TorrentJob> {
        let mut jobs = self.inner.jobs.read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .cloned()
            .collect::<Vec<_>>();
        jobs.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())
            .then_with(|| a.info_hash.cmp(&b.info_hash)));
        jobs
    }

    pub async fn shutdown(&self) {
        if let Some(session) = self.inner.session.get() {
            session.stop().await;
        }
    }

    async fn session(&self) -> Result<Arc<Session>> {
        let output_dir = self.inner.output_dir.clone();
        let session = self.inner.session.get_or_try_init(|| async move {
            tokio::fs::create_dir_all(&output_dir).await
                .with_context(|| format!("create torrent download directory {}", output_dir.display()))?;
            Session::new(output_dir).await.context("start BitTorrent session")
        }).await?;
        Ok(session.clone())
    }

    pub async fn add_torrent(
        &self,
        torrent_path: &Path,
        controller: MatrixController,
        dht: DhtHandle,
    ) -> Result<TorrentJob> {
        if !is_torrent_file(torrent_path) {
            bail!("select a .torrent metainfo file");
        }
        let metadata = tokio::fs::metadata(torrent_path).await
            .with_context(|| format!("inspect torrent file {}", torrent_path.display()))?;
        if !metadata.is_file() {
            bail!("the selected .torrent path is not a regular file");
        }
        if metadata.len() == 0 || metadata.len() > MAX_TORRENT_FILE_BYTES {
            bail!("torrent metainfo must be between 1 byte and 16 MiB");
        }

        let room_id = controller.active_room_id()
            .context("select an encrypted Matrix room before importing a torrent")?;
        // Startup and offline-to-online attachment both install the Matrix
        // announcement bridge before its initial room replay has necessarily
        // completed. Force/await the authoritative snapshot here as a final
        // safety barrier instead of rejecting a valid import during that race.
        controller.ensure_dht_room_snapshot(&dht).await
            .context("authorize the running P2P worker for torrent import")?;
        if dht.active_room_id().as_deref() != Some(room_id.as_str()) {
            bail!("the running P2P worker did not retain authorization for the currently selected Matrix room");
        }

        let bytes = tokio::fs::read(torrent_path).await
            .with_context(|| format!("read torrent metainfo {}", torrent_path.display()))?;
        if bytes.len() as u64 > MAX_TORRENT_FILE_BYTES {
            bail!("torrent metainfo grew beyond the 16 MiB safety limit while being read");
        }

        let info_hash = librqbit::torrent_from_bytes(&bytes)
            .context("parse torrent metainfo")?.info_hash.as_string();
        let _import = self.inner.imports.lock().await;
        let previous = self.inner.jobs.read()
            .unwrap_or_else(std::sync::PoisonError::into_inner).get(&info_hash).cloned();
        let shared_files = match previous {
            Some(job) if job.phase == TorrentPhase::Failed && job.room_id == room_id => job.shared_files,
            Some(job) if job.phase == TorrentPhase::Failed => 0,
            Some(job) if job.room_id == room_id => return Ok(job),
            Some(_) => bail!("this torrent already belongs to a different room intake job"),
            None => 0,
        };
        let session = self.session().await?;
        // Each imported torrent gets its own fresh output directory. This avoids
        // overwriting unrelated user files and gives the share step a bounded root.
        let output_folder = self.inner.output_dir.join(format!("torrent-{}", uuid::Uuid::new_v4()));
        let options = AddTorrentOptions {
            output_folder: Some(output_folder.to_string_lossy().into_owned()),
            ..AddTorrentOptions::default()
        };
        let handle = session.add_torrent(
            AddTorrent::from_bytes(bytes),
            Some(options),
        ).await.context("add .torrent to the BitTorrent download session")?
            .into_handle()
            .context("BitTorrent did not create a downloadable torrent handle")?;
        if let Err(error) = handle.wait_until_initialized().await {
            session.delete(TorrentIdOrHash::Id(handle.id()), false).await
                .context("detach uninitialized torrent")?;
            return Err(error).context("initialize torrent metadata and files");
        }

        let name = handle.name()
            .filter(|name| !name.trim().is_empty())
            .or_else(|| torrent_path.file_stem().map(|name| name.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "Imported torrent".to_owned());
        let stats = handle.stats();
        let job = TorrentJob {
            room_id: room_id.clone(),
            info_hash: info_hash.clone(),
            name: name.clone(),
            completed_bytes: stats.progress_bytes,
            total_bytes: stats.total_bytes,
            phase: TorrentPhase::Downloading,
            shared_files,
            error: None,
        };
        self.inner.jobs.write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(info_hash.clone(), job.clone());

        info!(torrent = %name, %info_hash, total_bytes = stats.total_bytes, "queued torrent download");
        tokio::spawn(run_torrent(
            self.inner.clone(),
            session,
            handle,
            info_hash,
            room_id,
            controller,
            dht,
        ));
        Ok(job)
    }
}

fn is_torrent_file(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext.to_string_lossy().eq_ignore_ascii_case("torrent"))
}

fn update_job(
    inner: &TorrentManagerInner,
    info_hash: &str,
    update: impl FnOnce(&mut TorrentJob),
) {
    if let Some(job) = inner.jobs.write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_mut(info_hash)
    {
        update(job);
    }
}

fn fail_job(inner: &TorrentManagerInner, info_hash: &str, error: impl ToString) {
    let message = error.to_string();
    warn!(%info_hash, %message, "torrent intake job failed");
    update_job(inner, info_hash, |job| {
        job.phase = TorrentPhase::Failed;
        job.error = Some(message);
    });
}

async fn run_torrent(
    inner: Arc<TorrentManagerInner>,
    session: Arc<Session>,
    handle: Arc<librqbit::ManagedTorrent>,
    info_hash: String,
    room_id: String,
    controller: MatrixController,
    dht: DhtHandle,
) {
    let mut completion = Box::pin(handle.wait_until_completed());
    let mut progress_tick = tokio::time::interval(TORRENT_PROGRESS_INTERVAL);
    let cancellation = session.cancellation_token().clone();
    let completion_result = loop {
        tokio::select! {
            result = &mut completion => break Some(result),
            _ = cancellation.cancelled() => break None,
            _ = progress_tick.tick() => {
                let stats = handle.stats();
                update_job(&inner, &info_hash, |job| {
                    job.completed_bytes = stats.progress_bytes;
                    job.total_bytes = stats.total_bytes;
                });
            }
        }
    };
    let Some(completion_result) = completion_result else {
        update_job(&inner, &info_hash, |job| {
            job.phase = TorrentPhase::Failed;
            job.error = Some("BitTorrent session stopped before the download completed.".to_owned());
        });
        return;
    };
    if let Err(error) = completion_result {
        let _ = session.delete(TorrentIdOrHash::Id(handle.id()), false).await;
        fail_job(&inner, &info_hash, format!("BitTorrent download failed: {error:#}"));
        return;
    }

    let stats = handle.stats();
    update_job(&inner, &info_hash, |job| {
        job.completed_bytes = stats.total_bytes;
        job.total_bytes = stats.total_bytes;
        job.phase = TorrentPhase::DisconnectingTracker;
    });

    // Forgetting the completed torrent closes its BitTorrent session state and
    // prevents further tracker announces or BitTorrent seeding. Payload files stay
    // on disk and are handed over to TheMatrix's encrypted P2P transfer layer.
    let output_folder = handle.output_folder().to_path_buf();
    if let Err(error) = session.delete(TorrentIdOrHash::Id(handle.id()), false).await {
        fail_job(&inner, &info_hash, format!("could not detach completed torrent from trackers: {error:#}"));
        return;
    }

    update_job(&inner, &info_hash, |job| job.phase = TorrentPhase::SharingToRoom);
    let files = match collect_regular_files(&output_folder).await {
        Ok(files) if !files.is_empty() => files,
        Ok(_) => {
            fail_job(&inner, &info_hash, "torrent completed but contained no regular payload files");
            return;
        }
        Err(error) => {
            fail_job(&inner, &info_hash, format!("enumerate completed torrent files: {error:#}"));
            return;
        }
    };

    // A retry of the same immutable metainfo in the same room resumes its
    // sorted file list after the last confirmed room publication.
    let shared_files = inner.jobs.read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&info_hash).map_or(0, |job| job.shared_files);
    for path in files.iter().skip(shared_files) {
        if controller.active_room_id().as_deref() != Some(room_id.as_str())
            || dht.active_room_id().as_deref() != Some(room_id.as_str())
        {
            fail_job(&inner, &info_hash, "the selected Matrix room or its P2P authorization changed before room seeding");
            return;
        }
        let filename = path.file_name().map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        if let Err(error) = controller.share_file_p2p(path, &dht).await {
            fail_job(&inner, &info_hash, format!("could not seed {filename} to the selected Matrix room: {error:#}"));
            return;
        }
        update_job(&inner, &info_hash, |job| job.shared_files += 1);
    }

    update_job(&inner, &info_hash, |job| {
        job.phase = TorrentPhase::Seeded;
        job.error = None;
    });
    info!(%info_hash, files = files.len(), "torrent payload files are now shared through TheMatrix");
}

async fn collect_regular_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut pending = vec![root.to_path_buf()];
    let mut files = Vec::new();
    while let Some(directory) = pending.pop() {
        let mut entries = tokio::fs::read_dir(&directory).await
            .with_context(|| format!("read completed torrent directory {}", directory.display()))?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            let file_type = entry.file_type().await
                .with_context(|| format!("inspect completed torrent entry {}", path.display()))?;
            if file_type.is_dir() {
                pending.push(path);
            } else if file_type.is_file() {
                files.push(path);
            }
            // Symlinks and special files are deliberately not followed or shared.
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::{collect_regular_files, is_torrent_file};
    use std::path::Path;

    #[test]
    fn torrent_extension_is_case_insensitive() {
        assert!(is_torrent_file(Path::new("episode.torrent")));
        assert!(is_torrent_file(Path::new("EPISODE.TORRENT")));
        assert!(!is_torrent_file(Path::new("episode.torrent.txt")));
        assert!(!is_torrent_file(Path::new("episode.magnet")));
    }

    #[tokio::test]
    async fn completed_payload_collection_recurses_and_skips_symlinks() {
        let root = std::env::temp_dir().join(format!("thematrix-torrent-test-{}", uuid::Uuid::new_v4()));
        let nested = root.join("season").join("episode");
        tokio::fs::create_dir_all(&nested).await.unwrap();
        tokio::fs::write(root.join("readme.txt"), b"torrent payload").await.unwrap();
        tokio::fs::write(nested.join("part.mkv"), b"nested payload").await.unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(root.join("readme.txt"), root.join("linked-file")).unwrap();
        }

        let mut files = collect_regular_files(&root).await.unwrap();
        files.sort();
        let mut expected = vec![root.join("readme.txt"), nested.join("part.mkv")];
        expected.sort();
        assert_eq!(files, expected);

        tokio::fs::remove_dir_all(root).await.unwrap();
    }
}
