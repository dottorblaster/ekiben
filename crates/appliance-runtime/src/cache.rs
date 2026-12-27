use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

use crate::provisioning::ensure_private_dir;

const CACHE_SCHEMA: u32 = 1;
const HASH_BUFFER_BYTES: usize = 64 * 1024;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RuntimeIdentity {
    pub(crate) archive_sha256: String,
    pub(crate) version: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ImportedImage {
    pub(crate) snapshot_id: String,
    pub(crate) snapshot_digest: String,
    pub(crate) snapshot_reference: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OfflineImageMetadata {
    pub(crate) archive_sha256: String,
    pub(crate) runtime_archive_sha256: String,
    pub(crate) runtime_version: String,
    pub(crate) snapshot_id: String,
    pub(crate) snapshot_digest: String,
    pub(crate) snapshot_reference: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheOutcome {
    Created,
    Reused,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredOfflineImageMetadata {
    schema: u32,
    archive_sha256: String,
    runtime_archive_sha256: String,
    runtime_version: String,
    snapshot_id: String,
    snapshot_digest: String,
    snapshot_reference: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredProvisioningMetadata {
    schema: u32,
    runtime_archive_sha256: String,
    runtime_version: String,
}

#[derive(Clone)]
pub(crate) struct Cache {
    root: PathBuf,
}

struct FileLock {
    file: File,
}

pub(crate) struct TemporaryFile {
    path: PathBuf,
}

impl TemporaryFile {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

impl Cache {
    pub(crate) fn from_env() -> Result<Self> {
        let xdg_cache_home = std::env::var_os("XDG_CACHE_HOME");
        let home = std::env::var_os("HOME");
        let root = cache_root_from(xdg_cache_home.as_deref(), home.as_deref())?;
        Self::open_at(root)
    }

    pub(crate) fn open_at(root: impl Into<PathBuf>) -> Result<Self> {
        let root = ensure_private_dir(&root.into())?;
        Ok(Self { root })
    }

    pub(crate) fn create_temporary_file(&self, label: &str) -> Result<(TemporaryFile, File)> {
        let root = ensure_private_dir(&self.root)?;
        loop {
            let path = root.join(format!(".{label}-{}.tmp", unique_suffix()));
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => {
                    let temporary = TemporaryFile { path };
                    fs::set_permissions(temporary.path(), fs::Permissions::from_mode(0o600))
                        .with_context(|| {
                            format!("failed to secure {}", temporary.path().display())
                        })?;
                    return Ok((temporary, file));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("failed to create temporary file {}", path.display())
                    });
                }
            }
        }
    }

    pub(crate) async fn ensure_provisioning_metadata(
        &self,
        runtime: &RuntimeIdentity,
    ) -> Result<CacheOutcome> {
        validate_digest(&runtime.archive_sha256)?;
        let _lock = self.lock("provisioning", &runtime.archive_sha256).await?;
        let path = self.provisioning_metadata_path(&runtime.archive_sha256)?;
        if let Some(stored) =
            read_json::<StoredProvisioningMetadata>(&path, "provisioning cache metadata")?
        {
            validate_provisioning_metadata(&stored, runtime, &path)?;
            return Ok(CacheOutcome::Reused);
        }
        let stored = StoredProvisioningMetadata {
            schema: CACHE_SCHEMA,
            runtime_archive_sha256: runtime.archive_sha256.clone(),
            runtime_version: runtime.version.clone(),
        };
        write_json_atomic(&path, &stored)?;
        Ok(CacheOutcome::Created)
    }

    pub(crate) async fn ensure_offline_image<V, FutV, I, FutI>(
        &self,
        source_archive: &Path,
        runtime: &RuntimeIdentity,
        validate: V,
        import: I,
    ) -> Result<(OfflineImageMetadata, CacheOutcome)>
    where
        V: FnOnce(OfflineImageMetadata) -> FutV,
        FutV: Future<Output = Result<bool>>,
        I: FnOnce(PathBuf) -> FutI,
        FutI: Future<Output = Result<ImportedImage>>,
    {
        validate_digest(&runtime.archive_sha256)?;
        let archive_sha256 = sha256_file(source_archive).await.with_context(|| {
            format!(
                "failed to hash offline image archive {}",
                source_archive.display()
            )
        })?;
        let _lock = self.lock("offline-image", &archive_sha256).await?;
        if let Some(metadata) = self.read_offline_image_metadata(&archive_sha256)? {
            validate_offline_runtime(
                &metadata,
                runtime,
                &self.offline_image_metadata_path(&archive_sha256)?,
            )?;
            if validate(metadata.clone()).await? {
                return Ok((metadata, CacheOutcome::Reused));
            }
        }
        let entry_dir = self.offline_image_dir(&archive_sha256)?;
        let blob_path = self
            .ensure_archive_blob(&entry_dir, source_archive, &archive_sha256)
            .await?;
        let imported = import(blob_path).await?;
        let metadata = OfflineImageMetadata {
            archive_sha256: archive_sha256.clone(),
            runtime_archive_sha256: runtime.archive_sha256.clone(),
            runtime_version: runtime.version.clone(),
            snapshot_id: imported.snapshot_id,
            snapshot_digest: imported.snapshot_digest,
            snapshot_reference: imported.snapshot_reference,
        };
        self.write_offline_image_metadata(&metadata)?;
        Ok((metadata, CacheOutcome::Created))
    }

    fn offline_image_dir(&self, digest: &str) -> Result<PathBuf> {
        validate_digest(digest)?;
        let base = ensure_private_dir(&self.root.join("offline-images").join("sha256"))?;
        ensure_private_dir(&base.join(digest))
    }

    fn offline_image_metadata_path(&self, digest: &str) -> Result<PathBuf> {
        Ok(self.offline_image_dir(digest)?.join("metadata.json"))
    }

    fn read_offline_image_metadata(&self, digest: &str) -> Result<Option<OfflineImageMetadata>> {
        let path = self.offline_image_metadata_path(digest)?;
        let Some(stored) =
            read_json::<StoredOfflineImageMetadata>(&path, "offline image cache metadata")?
        else {
            return Ok(None);
        };
        if stored.schema != CACHE_SCHEMA {
            bail!(
                "unsupported offline image cache metadata schema {} at {} (expected {})",
                stored.schema,
                path.display(),
                CACHE_SCHEMA
            );
        }
        if stored.archive_sha256 != digest {
            bail!(
                "offline image cache metadata digest mismatch at {}: expected {}, found {}",
                path.display(),
                digest,
                stored.archive_sha256
            );
        }
        Ok(Some(OfflineImageMetadata {
            archive_sha256: stored.archive_sha256,
            runtime_archive_sha256: stored.runtime_archive_sha256,
            runtime_version: stored.runtime_version,
            snapshot_id: stored.snapshot_id,
            snapshot_digest: stored.snapshot_digest,
            snapshot_reference: stored.snapshot_reference,
        }))
    }

    fn write_offline_image_metadata(&self, metadata: &OfflineImageMetadata) -> Result<()> {
        let stored = StoredOfflineImageMetadata {
            schema: CACHE_SCHEMA,
            archive_sha256: metadata.archive_sha256.clone(),
            runtime_archive_sha256: metadata.runtime_archive_sha256.clone(),
            runtime_version: metadata.runtime_version.clone(),
            snapshot_id: metadata.snapshot_id.clone(),
            snapshot_digest: metadata.snapshot_digest.clone(),
            snapshot_reference: metadata.snapshot_reference.clone(),
        };
        write_json_atomic(
            &self.offline_image_metadata_path(&metadata.archive_sha256)?,
            &stored,
        )
    }

    fn provisioning_metadata_path(&self, digest: &str) -> Result<PathBuf> {
        validate_digest(digest)?;
        let base = ensure_private_dir(&self.root.join("provisioning").join("sha256"))?;
        let entry = ensure_private_dir(&base.join(digest))?;
        Ok(entry.join("metadata.json"))
    }

    async fn lock(&self, kind: &str, digest: &str) -> Result<FileLock> {
        validate_digest(digest)?;
        let locks_dir = ensure_private_dir(&self.root.join("locks"))?;
        let path = locks_dir.join(format!("{kind}-{digest}.lock"));
        let file = tokio::task::spawn_blocking(move || -> Result<File> {
            let mut options = OpenOptions::new();
            options.read(true).write(true).create(true).mode(0o600);
            let file = options
                .open(&path)
                .with_context(|| format!("failed to open cache lock {}", path.display()))?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
                .with_context(|| format!("failed to secure cache lock {}", path.display()))?;
            loop {
                let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
                if result == 0 {
                    return Ok(file);
                }
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error)
                        .with_context(|| format!("failed to lock cache file {}", path.display()));
                }
            }
        })
        .await
        .context("cache lock task failed")??;
        Ok(FileLock { file })
    }

    async fn ensure_archive_blob(
        &self,
        entry_dir: &Path,
        source_archive: &Path,
        expected_digest: &str,
    ) -> Result<PathBuf> {
        let blob_path = entry_dir.join("archive.msb");
        match tokio::fs::symlink_metadata(&blob_path).await {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() || !metadata.is_file() {
                    bail!(
                        "cached archive is not a regular file: {}",
                        blob_path.display()
                    );
                }
                let actual = sha256_file(&blob_path).await.with_context(|| {
                    format!("failed to hash cached archive {}", blob_path.display())
                })?;
                if actual == expected_digest {
                    return Ok(blob_path);
                }
                fs::remove_file(&blob_path).with_context(|| {
                    format!(
                        "failed to remove incomplete cached archive {}",
                        blob_path.display()
                    )
                })?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("failed to inspect cached archive {}", blob_path.display())
                });
            }
        }

        let temp_path = entry_dir.join(format!(".archive.tmp-{}", unique_suffix()));
        let result = async {
            let mut source = tokio::fs::File::open(source_archive)
                .await
                .with_context(|| {
                    format!(
                        "failed to open offline image archive {}",
                        source_archive.display()
                    )
                })?;
            let std_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp_path)
                .with_context(|| {
                    format!("failed to create cached archive {}", temp_path.display())
                })?;
            let mut destination = tokio::fs::File::from_std(std_file);
            let mut hasher = Sha256::new();
            let mut buffer = vec![0u8; HASH_BUFFER_BYTES];
            loop {
                let read = source
                    .read(&mut buffer)
                    .await
                    .with_context(|| format!("failed to read {}", source_archive.display()))?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
                destination
                    .write_all(&buffer[..read])
                    .await
                    .with_context(|| format!("failed to write {}", temp_path.display()))?;
            }
            let actual = hex::encode(hasher.finalize());
            if actual != expected_digest {
                bail!(
                    "archive contents changed while caching {}: expected {}, found {}",
                    source_archive.display(),
                    expected_digest,
                    actual
                );
            }
            destination
                .sync_all()
                .await
                .with_context(|| format!("failed to sync {}", temp_path.display()))?;
            drop(destination);
            fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600))
                .with_context(|| format!("failed to secure {}", temp_path.display()))?;
            tokio::fs::rename(&temp_path, &blob_path)
                .await
                .with_context(|| {
                    format!("failed to publish cached archive {}", blob_path.display())
                })?;
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(error) = result {
            let _ = tokio::fs::remove_file(&temp_path).await;
            return Err(error);
        }
        if let Ok(directory) = File::open(entry_dir) {
            let _ = directory.sync_all();
        }
        Ok(blob_path)
    }
}

fn validate_provisioning_metadata(
    stored: &StoredProvisioningMetadata,
    runtime: &RuntimeIdentity,
    path: &Path,
) -> Result<()> {
    if stored.schema != CACHE_SCHEMA {
        bail!(
            "unsupported provisioning cache metadata schema {} at {} (expected {})",
            stored.schema,
            path.display(),
            CACHE_SCHEMA
        );
    }
    if stored.runtime_archive_sha256 != runtime.archive_sha256 {
        bail!(
            "provisioning cache metadata digest mismatch at {}: expected {}, found {}",
            path.display(),
            runtime.archive_sha256,
            stored.runtime_archive_sha256
        );
    }
    if stored.runtime_version != runtime.version {
        bail!(
            "incompatible Microsandbox runtime version in provisioning cache metadata at {}: cached runtime is {}, current runtime is {}; remove the cache entry to reprovision",
            path.display(),
            stored.runtime_version,
            runtime.version
        );
    }
    Ok(())
}

fn validate_offline_runtime(
    metadata: &OfflineImageMetadata,
    runtime: &RuntimeIdentity,
    path: &Path,
) -> Result<()> {
    if metadata.runtime_archive_sha256 != runtime.archive_sha256
        || metadata.runtime_version != runtime.version
    {
        bail!(
            "incompatible Microsandbox runtime version for cached offline image {}: cached runtime is {} (archive sha256:{}), current runtime is {} (archive sha256:{}); remove {} to re-import",
            metadata.archive_sha256,
            metadata.runtime_version,
            metadata.runtime_archive_sha256,
            runtime.version,
            runtime.archive_sha256,
            path.display()
        );
    }
    Ok(())
}

pub(crate) async fn sha256_file(path: &Path) -> Result<String> {
    let mut file = tokio::fs::File::open(path)
        .await
        .with_context(|| format!("failed to open {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; HASH_BUFFER_BYTES];
    loop {
        let read = file
            .read(&mut buffer)
            .await
            .with_context(|| format!("failed to read {}", path.display()))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex::encode(hasher.finalize()))
}

fn validate_digest(digest: &str) -> Result<()> {
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        bail!("invalid SHA-256 digest: {digest}");
    }
    Ok(())
}

fn cache_root_from(xdg_cache_home: Option<&OsStr>, home: Option<&OsStr>) -> Result<PathBuf> {
    let cache_home = match xdg_cache_home.filter(|value| !value.is_empty()) {
        Some(value) => {
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                bail!(
                    "XDG_CACHE_HOME must be an absolute path: {}",
                    path.display()
                );
            }
            path
        }
        None => {
            let home = home
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "cannot resolve private cache storage: set XDG_CACHE_HOME or HOME"
                    )
                })?;
            if !home.is_absolute() {
                bail!("HOME must be an absolute path: {}", home.display());
            }
            home.join(".cache")
        }
    };
    Ok(cache_home.join("appliance").join("microsandbox"))
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path, label: &str) -> Result<Option<T>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_file() {
                bail!("{label} is not a regular file: {}", path.display());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to inspect {label} {}", path.display()));
        }
    }
    let mut file =
        File::open(path).with_context(|| format!("failed to open {label} {}", path.display()))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("failed to read {label} {}", path.display()))?;
    let value = serde_json::from_slice(&bytes)
        .with_context(|| format!("invalid {label} {}", path.display()))?;
    Ok(Some(value))
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("cache metadata path has no parent: {}", path.display()))?;
    ensure_private_dir(parent)?;
    let bytes = serde_json::to_vec_pretty(value)
        .with_context(|| format!("failed to serialize cache metadata {}", path.display()))?;
    let temp_path = parent.join(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("metadata"),
        unique_suffix()
    ));
    let write_result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp_path)
            .with_context(|| format!("failed to create {}", temp_path.display()))?;
        file.write_all(&bytes)
            .with_context(|| format!("failed to write {}", temp_path.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync {}", temp_path.display()))?;
        fs::set_permissions(&temp_path, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("failed to secure {}", temp_path.display()))?;
        Ok(())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp_path);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp_path, path) {
        let _ = fs::remove_file(&temp_path);
        return Err(error)
            .with_context(|| format!("failed to publish cache metadata {}", path.display()));
    }
    if let Ok(directory) = File::open(parent) {
        let _ = directory.sync_all();
    }
    Ok(())
}

fn unique_suffix() -> String {
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("{}-{timestamp:x}-{sequence:x}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    fn temp_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "appliance-cache-test-{}-{}-{name}",
            std::process::id(),
            unique_suffix()
        ));
        let _ = fs::remove_dir_all(&path);
        path
    }

    fn runtime_identity(archive_sha256: &str, version: &str) -> RuntimeIdentity {
        RuntimeIdentity {
            archive_sha256: archive_sha256.to_owned(),
            version: version.to_owned(),
        }
    }

    fn write_archive(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
    }

    async fn valid_artifact(path: &Path) -> bool {
        tokio::fs::metadata(path)
            .await
            .is_ok_and(|metadata| metadata.is_file())
    }

    #[test]
    fn resolves_cache_root_from_xdg_cache_home() {
        let path = cache_root_from(
            Some(OsStr::new("/tmp/xdg-cache")),
            Some(OsStr::new("/home/user")),
        )
        .unwrap();
        assert_eq!(path, PathBuf::from("/tmp/xdg-cache/appliance/microsandbox"));
    }

    #[test]
    fn resolves_cache_root_from_user_home() {
        let path = cache_root_from(None, Some(OsStr::new("/home/user"))).unwrap();
        assert_eq!(
            path,
            PathBuf::from("/home/user/.cache/appliance/microsandbox")
        );
    }

    #[test]
    fn rejects_relative_or_missing_cache_base_directories() {
        assert!(cache_root_from(Some(OsStr::new("relative")), None).is_err());
        assert!(cache_root_from(None, Some(OsStr::new("relative"))).is_err());
        assert!(cache_root_from(None, None).is_err());
        assert!(cache_root_from(Some(OsStr::new("")), Some(OsStr::new(""))).is_err());
    }

    #[tokio::test]
    async fn cache_hit_reuses_previously_imported_image() {
        let root = temp_path("hit");
        let cache = Cache::open_at(&root).unwrap();
        let source = root.join("image.msb");
        let artifact = root.join("snapshot.dat");
        write_archive(&source, b"first archive contents");
        let runtime = runtime_identity(&"a".repeat(64), "0.8.7");
        let calls = Arc::new(AtomicUsize::new(0));

        let (first, outcome) = cache
            .ensure_offline_image(
                &source,
                &runtime,
                |metadata| async move {
                    Ok(valid_artifact(Path::new(&metadata.snapshot_reference)).await)
                },
                |blob| {
                    let artifact = artifact.clone();
                    let calls = calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        assert!(blob.is_file());
                        tokio::fs::write(&artifact, b"snapshot").await?;
                        Ok(ImportedImage {
                            snapshot_id: "snap_1".into(),
                            snapshot_digest: "sha256:1".into(),
                            snapshot_reference: artifact.to_string_lossy().into_owned(),
                        })
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(outcome, CacheOutcome::Created);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let (second, outcome) = cache
            .ensure_offline_image(
                &source,
                &runtime,
                |metadata| async move {
                    Ok(valid_artifact(Path::new(&metadata.snapshot_reference)).await)
                },
                |_| async move { panic!("cache hit must not import again") },
            )
            .await
            .unwrap();
        assert_eq!(outcome, CacheOutcome::Reused);
        assert_eq!(second, first);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let metadata_path = cache
            .offline_image_metadata_path(&first.archive_sha256)
            .unwrap();
        let entry_dir = metadata_path.parent().unwrap();
        assert_eq!(fs::symlink_metadata(&root).unwrap().mode() & 0o777, 0o700);
        assert_eq!(
            fs::symlink_metadata(root.join("offline-images"))
                .unwrap()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(entry_dir).unwrap().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::symlink_metadata(&metadata_path).unwrap().mode() & 0o777,
            0o600
        );
        let entry_dir = entry_dir.to_path_buf();
        assert_eq!(
            fs::symlink_metadata(entry_dir.join("archive.msb"))
                .unwrap()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::read(entry_dir.join("archive.msb")).unwrap(),
            b"first archive contents"
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_initialization_imports_once() {
        let root = temp_path("concurrent");
        let cache = Cache::open_at(&root).unwrap();
        let source = root.join("image.msb");
        let artifact = root.join("snapshot.dat");
        write_archive(&source, b"concurrent archive contents");
        let runtime = runtime_identity(&"b".repeat(64), "0.8.7");
        let calls = Arc::new(AtomicUsize::new(0));
        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();

        let cache_first = cache.clone();
        let source_first = source.clone();
        let runtime_first = runtime.clone();
        let calls_first = calls.clone();
        let artifact_first = artifact.clone();
        let first = tokio::spawn(async move {
            cache_first
                .ensure_offline_image(
                    &source_first,
                    &runtime_first,
                    |metadata| async move {
                        Ok(valid_artifact(Path::new(&metadata.snapshot_reference)).await)
                    },
                    move |blob| async move {
                        calls_first.fetch_add(1, Ordering::SeqCst);
                        assert!(blob.is_file());
                        entered_tx.send(()).expect("test still waiting for import");
                        let _ = release_rx.await;
                        tokio::fs::write(&artifact_first, b"snapshot").await?;
                        Ok(ImportedImage {
                            snapshot_id: "snap_concurrent".into(),
                            snapshot_digest: "sha256:2".into(),
                            snapshot_reference: artifact_first.to_string_lossy().into_owned(),
                        })
                    },
                )
                .await
        });

        entered_rx
            .await
            .expect("first task did not enter the import closure");
        let mut tasks = vec![first];
        for _ in 0..7 {
            let cache = cache.clone();
            let source = source.clone();
            let runtime = runtime.clone();
            tasks.push(tokio::spawn(async move {
                cache
                    .ensure_offline_image(
                        &source,
                        &runtime,
                        |metadata| async move {
                            Ok(valid_artifact(Path::new(&metadata.snapshot_reference)).await)
                        },
                        |_| async move { panic!("cache hit must not import again") },
                    )
                    .await
            }));
        }
        release_tx.send(()).expect("import task is gone");

        let mut created = 0;
        let mut reused = 0;
        for task in tasks {
            let (_, outcome) = task.await.unwrap().unwrap();
            match outcome {
                CacheOutcome::Created => created += 1,
                CacheOutcome::Reused => reused += 1,
            }
        }
        assert_eq!(created, 1);
        assert_eq!(reused, 7);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn interrupted_import_is_never_complete() {
        let root = temp_path("interrupted");
        let cache = Cache::open_at(&root).unwrap();
        let source = root.join("image.msb");
        let artifact = root.join("snapshot.dat");
        write_archive(&source, b"interrupted archive contents");
        let runtime = runtime_identity(&"c".repeat(64), "0.8.7");
        let digest = sha256_file(&source).await.unwrap();

        let failed = cache
            .ensure_offline_image(
                &source,
                &runtime,
                |_| async { Ok(false) },
                |_| async { bail!("simulated interruption") },
            )
            .await;
        assert!(failed.is_err());
        let metadata_path = cache.offline_image_metadata_path(&digest).unwrap();
        assert!(!metadata_path.exists());
        let entry_dir = metadata_path.parent().unwrap();
        assert!(entry_dir.join("archive.msb").is_file());
        let names: Vec<_> = fs::read_dir(entry_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("archive.msb")]);
        fs::write(entry_dir.join("archive.msb"), b"partial").unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let (metadata, outcome) = cache
            .ensure_offline_image(
                &source,
                &runtime,
                |_| async { Ok(false) },
                |blob| {
                    let artifact = artifact.clone();
                    let calls = calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        assert!(blob.is_file());
                        tokio::fs::write(&artifact, b"snapshot").await?;
                        Ok(ImportedImage {
                            snapshot_id: "snap_interrupted".into(),
                            snapshot_digest: "sha256:3".into(),
                            snapshot_reference: artifact.to_string_lossy().into_owned(),
                        })
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(outcome, CacheOutcome::Created);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(metadata.archive_sha256, digest);
        assert!(metadata_path.is_file());
        assert_eq!(
            fs::read(entry_dir.join("archive.msb")).unwrap(),
            b"interrupted archive contents"
        );

        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn changed_archive_contents_are_imported_under_new_digest() {
        let root = temp_path("changed");
        let cache = Cache::open_at(&root).unwrap();
        let source = root.join("image.msb");
        let artifact_first = root.join("snapshot-first.dat");
        let artifact_second = root.join("snapshot-second.dat");
        let runtime = runtime_identity(&"d".repeat(64), "0.8.7");
        let calls = Arc::new(AtomicUsize::new(0));

        write_archive(&source, b"version one");
        let (first, outcome) = cache
            .ensure_offline_image(
                &source,
                &runtime,
                |metadata| async move {
                    Ok(valid_artifact(Path::new(&metadata.snapshot_reference)).await)
                },
                |blob| {
                    let artifact = artifact_first.clone();
                    let calls = calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        assert!(blob.is_file());
                        tokio::fs::write(&artifact, b"snapshot one").await?;
                        Ok(ImportedImage {
                            snapshot_id: "snap_one".into(),
                            snapshot_digest: "sha256:4".into(),
                            snapshot_reference: artifact.to_string_lossy().into_owned(),
                        })
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(outcome, CacheOutcome::Created);

        write_archive(&source, b"version two with different contents");
        let (second, outcome) = cache
            .ensure_offline_image(
                &source,
                &runtime,
                |metadata| async move {
                    Ok(valid_artifact(Path::new(&metadata.snapshot_reference)).await)
                },
                |blob| {
                    let artifact = artifact_second.clone();
                    let calls = calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        assert!(blob.is_file());
                        tokio::fs::write(&artifact, b"snapshot two").await?;
                        Ok(ImportedImage {
                            snapshot_id: "snap_two".into(),
                            snapshot_digest: "sha256:5".into(),
                            snapshot_reference: artifact.to_string_lossy().into_owned(),
                        })
                    }
                },
            )
            .await
            .unwrap();
        assert_eq!(outcome, CacheOutcome::Created);
        assert_ne!(first.archive_sha256, second.archive_sha256);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(
            cache
                .offline_image_metadata_path(&first.archive_sha256)
                .unwrap()
                .is_file()
        );
        assert!(
            cache
                .offline_image_metadata_path(&second.archive_sha256)
                .unwrap()
                .is_file()
        );
        assert_eq!(
            fs::read(
                cache
                    .offline_image_dir(&first.archive_sha256)
                    .unwrap()
                    .join("archive.msb")
            )
            .unwrap(),
            b"version one"
        );
        assert_eq!(
            fs::read(
                cache
                    .offline_image_dir(&second.archive_sha256)
                    .unwrap()
                    .join("archive.msb")
            )
            .unwrap(),
            b"version two with different contents"
        );

        write_archive(&source, b"version one");
        let (again, outcome) = cache
            .ensure_offline_image(
                &source,
                &runtime,
                |metadata| async move {
                    Ok(valid_artifact(Path::new(&metadata.snapshot_reference)).await)
                },
                |_| async move { panic!("original contents must reuse the old cache entry") },
            )
            .await
            .unwrap();
        assert_eq!(outcome, CacheOutcome::Reused);
        assert_eq!(again, first);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn missing_imported_snapshot_triggers_reimport() {
        let root = temp_path("missing-artifact");
        let cache = Cache::open_at(&root).unwrap();
        let source = root.join("image.msb");
        let artifact = root.join("snapshot.dat");
        write_archive(&source, b"fresh store archive");
        let runtime = runtime_identity(&"e".repeat(64), "0.8.7");
        let calls = Arc::new(AtomicUsize::new(0));
        let import = |blob: PathBuf, artifact: PathBuf, calls: Arc<AtomicUsize>| async move {
            calls.fetch_add(1, Ordering::SeqCst);
            assert!(blob.is_file());
            tokio::fs::write(&artifact, b"snapshot").await?;
            Ok(ImportedImage {
                snapshot_id: "snap_fresh".into(),
                snapshot_digest: "sha256:6".into(),
                snapshot_reference: artifact.to_string_lossy().into_owned(),
            })
        };

        cache
            .ensure_offline_image(
                &source,
                &runtime,
                |metadata| async move {
                    Ok(valid_artifact(Path::new(&metadata.snapshot_reference)).await)
                },
                |blob| import(blob, artifact.clone(), calls.clone()),
            )
            .await
            .unwrap();
        fs::remove_file(&artifact).unwrap();
        let (_, outcome) = cache
            .ensure_offline_image(
                &source,
                &runtime,
                |metadata| async move {
                    Ok(valid_artifact(Path::new(&metadata.snapshot_reference)).await)
                },
                |blob| import(blob, artifact.clone(), calls.clone()),
            )
            .await
            .unwrap();
        assert_eq!(outcome, CacheOutcome::Created);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn incompatible_runtime_version_is_rejected_explicitly() {
        let root = temp_path("runtime-version");
        let cache = Cache::open_at(&root).unwrap();
        let source = root.join("image.msb");
        let artifact = root.join("snapshot.dat");
        write_archive(&source, b"runtime versioned archive");
        let old_runtime = runtime_identity(&"f".repeat(64), "0.8.7");
        let new_runtime = runtime_identity(&"f".repeat(64), "0.9.0");

        cache
            .ensure_offline_image(
                &source,
                &old_runtime,
                |_| async { Ok(true) },
                |_| {
                    let artifact = artifact.clone();
                    async move {
                        tokio::fs::write(&artifact, b"snapshot").await?;
                        Ok(ImportedImage {
                            snapshot_id: "snap_runtime".into(),
                            snapshot_digest: "sha256:7".into(),
                            snapshot_reference: artifact.to_string_lossy().into_owned(),
                        })
                    }
                },
            )
            .await
            .unwrap();

        let error = cache
            .ensure_offline_image(
                &source,
                &new_runtime,
                |_| async { Ok(true) },
                |_| async move { panic!("incompatible runtime must not trigger a silent reimport") },
            )
            .await
            .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("incompatible Microsandbox runtime version"));
        assert!(message.contains("0.8.7"));
        assert!(message.contains("0.9.0"));

        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn provisioning_metadata_is_content_addressed_and_versioned() {
        let root = temp_path("provisioning");
        let cache = Cache::open_at(&root).unwrap();
        let runtime = runtime_identity(&"1".repeat(64), "0.8.7");

        assert_eq!(
            cache.ensure_provisioning_metadata(&runtime).await.unwrap(),
            CacheOutcome::Created
        );
        assert_eq!(
            cache.ensure_provisioning_metadata(&runtime).await.unwrap(),
            CacheOutcome::Reused
        );
        let path = cache
            .provisioning_metadata_path(&runtime.archive_sha256)
            .unwrap();
        assert!(path.is_file());
        assert_eq!(
            fs::symlink_metadata(path.parent().unwrap()).unwrap().mode() & 0o777,
            0o700
        );
        assert_eq!(fs::symlink_metadata(&path).unwrap().mode() & 0o777, 0o600);

        let incompatible = runtime_identity(&"1".repeat(64), "0.9.0");
        let error = cache
            .ensure_provisioning_metadata(&incompatible)
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("incompatible Microsandbox runtime version")
        );

        let other = runtime_identity(&"2".repeat(64), "0.9.0");
        assert_eq!(
            cache.ensure_provisioning_metadata(&other).await.unwrap(),
            CacheOutcome::Created
        );

        fs::remove_dir_all(&root).unwrap();
    }
}
