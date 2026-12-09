// SPDX-License-Identifier: MIT
//! 暂存文件的生命期独立于“输入框已清空”：微信可能在受理后才打开源文件。
use crate::error::ReadError;
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};
use tempfile::TempDir;
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};

static STORE: OnceCell<Arc<Store>> = OnceCell::const_new();

struct Store {
    root: PathBuf,
    active: Mutex<HashSet<PathBuf>>,
    slots: Arc<Semaphore>,
}

pub(crate) struct StagedFile {
    directory: Option<TempDir>,
    path: PathBuf,
    store: Arc<Store>,
    _slot: OwnedSemaphorePermit,
    retained: bool,
}

async fn global_store() -> Result<Arc<Store>, ReadError> {
    Ok(STORE
        .get_or_try_init(|| async {
            #[cfg(target_os = "linux")]
            let suffix = nix::unistd::geteuid().as_raw();
            #[cfg(not(target_os = "linux"))]
            let suffix = std::process::id();
            let root = std::env::temp_dir().join(format!("wechat-ui-daemon-files-{suffix}"));
            let store = tokio::task::spawn_blocking(move || Store::open(root))
                .await
                .map_err(|_| ReadError::FileStorageUnavailable)??;
            let weak = Arc::downgrade(&store);
            tokio::spawn(async move {
                // 一个清理任务处理整个 outbox；不为每个文件保留一个长时定时任务。
                while let Some(store) = weak.upgrade() {
                    let _ = tokio::task::spawn_blocking(move || {
                        store.sweep(
                            SystemTime::now(),
                            Duration::from_secs(super::FILE_RETENTION_SECS),
                        )
                    })
                    .await;
                    tokio::time::sleep(Duration::from_secs(600)).await;
                }
            });
            Ok::<_, ReadError>(store)
        })
        .await?
        .clone())
}

#[cfg(target_os = "linux")]
pub(super) async fn start_cleanup() -> Result<(), ReadError> {
    global_store().await.map(|_| ())
}

impl StagedFile {
    pub(super) async fn create(filename: &str) -> Result<Self, ReadError> {
        let store = global_store().await?;
        // 同时上传、排队、执行的文件最多八份，慢上传不会无限堆积在队列外。
        let slot = store
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| ReadError::Busy)?;
        let filename = filename.to_owned();
        tokio::task::spawn_blocking(move || store.allocate(filename, slot))
            .await
            .map_err(|_| ReadError::FileStorageUnavailable)?
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn retain(&mut self) {
        self.retained = true;
    }
}

impl Store {
    fn allocate(
        self: &Arc<Self>,
        filename: String,
        slot: OwnedSemaphorePermit,
    ) -> Result<StagedFile, ReadError> {
        let directory = tempfile::Builder::new()
            .prefix("upload-")
            .tempdir_in(&self.root)
            .map_err(|_| ReadError::FileStorageUnavailable)?;
        fs::create_dir(directory.path().join("payload"))
            .map_err(|_| ReadError::FileStorageUnavailable)?;
        let path = directory.path().join("payload").join(filename);
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(directory.path().to_owned());
        Ok(StagedFile {
            directory: Some(directory),
            path,
            store: self.clone(),
            _slot: slot,
            retained: false,
        })
    }
    fn open(root: PathBuf) -> Result<Arc<Self>, ReadError> {
        if !root.is_absolute() {
            return Err(ReadError::FileStorageUnavailable);
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(error) = builder.create(&root)
            && error.kind() != std::io::ErrorKind::AlreadyExists
        {
            return Err(ReadError::FileStorageUnavailable);
        }
        let meta = fs::symlink_metadata(&root).map_err(|_| ReadError::FileStorageUnavailable)?;
        if !meta.is_dir() || meta.file_type().is_symlink() {
            return Err(ReadError::FileStorageUnavailable);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o777 != 0o700 {
                return Err(ReadError::FileStorageUnavailable);
            }
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.uid() != nix::unistd::geteuid().as_raw() {
                return Err(ReadError::FileStorageUnavailable);
            }
        }
        Ok(Arc::new(Self {
            root,
            active: Mutex::new(HashSet::new()),
            slots: Arc::new(Semaphore::new(8)),
        }))
    }

    fn sweep(&self, now: SystemTime, retention: Duration) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_name().to_string_lossy().starts_with("upload-") {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_dir() || meta.file_type().is_symlink() {
                continue;
            }
            let active = self.active.lock().unwrap_or_else(|e| e.into_inner());
            if active.contains(&path) {
                continue;
            }
            let timestamp = fs::metadata(path.join("retained"))
                .and_then(|m| m.modified())
                .or_else(|_| meta.modified());
            if timestamp
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age >= retention)
                && fs::remove_dir_all(path).is_err()
            {
                tracing::warn!("could not clean an expired staged upload");
            }
        }
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        let Some(directory) = self.directory.take() else {
            return;
        };
        let store = self.store.clone();
        let retained = self.retained;
        let cleanup = move || {
            let path = directory.path().to_owned();
            if retained {
                // 先写结束时点再移出 active，清理线程不会误删仍在上传/排队的文件。
                if fs::write(path.join("retained"), b"").is_err() {
                    tracing::warn!("could not record staged upload retention time");
                }
                let _ = directory.keep();
            } else {
                drop(directory);
            }
            store
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&path);
        };
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn_blocking(cleanup);
        } else {
            cleanup();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lease(store: &Arc<Store>) -> StagedFile {
        store
            .allocate(
                "sample.txt".into(),
                store.slots.clone().try_acquire_owned().unwrap(),
            )
            .unwrap()
    }

    async fn settled(store: &Store) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while !store
                .active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn active_and_pasted_sources_survive_until_retention_but_unused_uploads_do_not() {
        let parent = tempfile::tempdir().unwrap();
        let store = Store::open(parent.path().join("outbox")).unwrap();
        let mut source = lease(&store);
        let path = source.path.clone();
        fs::write(&path, b"synthetic").unwrap();
        let future = SystemTime::now() + Duration::from_secs(2 * super::super::FILE_RETENTION_SECS);
        let retention = Duration::from_secs(super::super::FILE_RETENTION_SECS);
        store.sweep(future, retention);
        assert!(path.exists(), "active uploads must never be swept");
        source.retained = true;
        drop(source);
        settled(&store).await;
        store.sweep(SystemTime::now(), retention);
        assert_eq!(
            fs::read(&path).unwrap(),
            b"synthetic",
            "accepted files remain readable after command completion"
        );
        store.sweep(future, retention);
        assert!(!path.exists());

        let source = lease(&store);
        let path = source.directory.as_ref().unwrap().path().to_owned();
        drop(source);
        settled(&store).await;
        assert!(
            !path.exists(),
            "canceled or unpasted requests clean up immediately"
        );

        let orphan = store.root.join("upload-orphan");
        fs::create_dir(&orphan).unwrap();
        let other = store.root.join("unrelated");
        fs::create_dir(&other).unwrap();
        store.sweep(future, retention);
        assert!(!orphan.exists(), "restart recovers abandoned uploads");
        assert!(other.exists());
    }

    #[cfg(unix)]
    #[test]
    fn root_and_sweep_never_follow_symlinks() {
        let parent = tempfile::tempdir().unwrap();
        let store = Store::open(parent.path().join("outbox")).unwrap();
        let outside = parent.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("sentinel"), b"keep").unwrap();
        std::os::unix::fs::symlink(&outside, store.root.join("upload-link")).unwrap();
        store.sweep(SystemTime::now() + Duration::from_secs(100), Duration::ZERO);
        assert!(outside.join("sentinel").exists());
        let root_link = parent.path().join("root-link");
        std::os::unix::fs::symlink(&outside, &root_link).unwrap();
        assert!(matches!(
            Store::open(root_link),
            Err(ReadError::FileStorageUnavailable)
        ));
    }
}
