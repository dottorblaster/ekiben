use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use appliance_bundle::{BundleReader, BundleWriter, FOOTER_SIZE, MAGIC};
use serde::{Deserialize, Serialize};

use crate::cache::Cache;
use crate::export::export_image;
use crate::runtime::{Runtime, RuntimeConfig, validate_resources};
use crate::workspace::WorkspaceDefinition;

const MANIFEST_SCHEMA: u32 = 1;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplianceManifest {
    pub schema: u32,
    pub image: String,
    pub entrypoint: String,
    pub args: Vec<String>,
    pub cpus: u8,
    pub memory_mib: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceDefinition>,
}

impl ApplianceManifest {
    pub fn validate(&self) -> Result<()> {
        if self.schema != MANIFEST_SCHEMA {
            bail!(
                "unsupported appliance manifest schema {} (expected {})",
                self.schema,
                MANIFEST_SCHEMA
            );
        }
        if self.image.trim().is_empty() {
            bail!("appliance image reference must not be empty");
        }
        if self.entrypoint.trim().is_empty() {
            bail!("appliance entrypoint must not be empty");
        }
        if let Some(workspace) = &self.workspace {
            workspace.validate()?;
        }
        validate_resources(self.cpus, self.memory_mib)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildConfig {
    pub image: String,
    pub entrypoint: String,
    pub args: Vec<String>,
    pub output: PathBuf,
    pub cpus: u8,
    pub memory_mib: u32,
    pub workspace: Option<WorkspaceDefinition>,
    pub force: bool,
}

impl BuildConfig {
    pub fn validate(&self) -> Result<()> {
        if self.image.trim().is_empty() {
            bail!("appliance image reference must not be empty");
        }
        if self.entrypoint.trim().is_empty() {
            bail!("appliance entrypoint must not be empty");
        }
        if let Some(workspace) = &self.workspace {
            workspace.validate()?;
        }
        validate_resources(self.cpus, self.memory_mib)
    }
}

pub async fn build_appliance(config: BuildConfig) -> Result<()> {
    let executable =
        std::env::current_exe().context("failed to resolve the current appliance executable")?;
    build_appliance_from_executable(&executable, config).await
}

async fn build_appliance_from_executable(executable: &Path, config: BuildConfig) -> Result<()> {
    config.validate()?;
    let manifest = ApplianceManifest {
        schema: MANIFEST_SCHEMA,
        image: config.image.clone(),
        entrypoint: config.entrypoint,
        args: config.args,
        cpus: config.cpus,
        memory_mib: config.memory_mib,
        workspace: config.workspace,
    };
    manifest.validate()?;
    validate_output(&config.output, config.force)?;

    let parent = output_parent(&config.output)?;
    let temp_dir = TempDir::create(parent)?;
    let archive_path = temp_dir.path().join("image.msb");

    export_image(&manifest.image, &archive_path)
        .await
        .with_context(|| format!("failed to export guest image {}", manifest.image))?;

    let manifest_bytes =
        serde_json::to_vec(&manifest).context("failed to serialize appliance manifest")?;
    let temp_output = temp_dir.path().join("output");
    assemble_bundle(executable, &archive_path, &manifest_bytes, &temp_output)?;
    publish_output(&temp_output, &config.output, config.force)?;
    Ok(())
}

pub struct BundledAppliance {
    manifest: ApplianceManifest,
    reader: BundleReader<File>,
}

impl BundledAppliance {
    pub fn open(path: &Path) -> Result<Option<Self>> {
        let mut file = File::open(path)
            .with_context(|| format!("failed to open executable {}", path.display()))?;
        let file_length = file
            .metadata()
            .with_context(|| format!("failed to inspect executable {}", path.display()))?
            .len();
        let footer_size = u64::try_from(FOOTER_SIZE).context("footer size overflow")?;
        if file_length < footer_size {
            return Ok(None);
        }
        let footer_offset = file_length
            .checked_sub(footer_size)
            .context("footer offset underflow")?;
        file.seek(SeekFrom::Start(footer_offset))
            .context("failed to seek executable footer")?;
        let mut magic = [0u8; MAGIC.len()];
        file.read_exact(&mut magic)
            .context("failed to read executable footer magic")?;
        if magic != MAGIC {
            return Ok(None);
        }

        let reader = BundleReader::open(file).context("invalid appliance bundle")?;
        let manifest: ApplianceManifest = serde_json::from_value(reader.manifest().clone())
            .context("invalid appliance bundle manifest")?;
        manifest
            .validate()
            .context("invalid appliance bundle manifest")?;
        Ok(Some(Self { manifest, reader }))
    }

    pub fn manifest(&self) -> &ApplianceManifest {
        &self.manifest
    }

    pub async fn into_runtime(mut self) -> Result<Runtime> {
        let cache = Cache::from_env()?;
        let (temporary, mut archive_file) = cache.create_temporary_file("bundle-image")?;
        self.reader
            .copy_image(&mut archive_file)
            .context("failed to extract bundled guest image")?;
        archive_file
            .sync_all()
            .context("failed to sync extracted bundled guest image")?;
        drop(archive_file);

        let archive_path = temporary.path().to_path_buf();
        let workspace = match &self.manifest.workspace {
            Some(workspace) => Some(workspace.resolve()?),
            None => None,
        };
        let mut config = RuntimeConfig::new(
            self.manifest.image.clone(),
            self.manifest.cpus,
            self.manifest.memory_mib,
        );
        config.workspace = workspace;
        Runtime::with_temporary_archive(config, archive_path, temporary).await
    }
}

fn validate_output(output: &Path, force: bool) -> Result<()> {
    if output.as_os_str().is_empty() {
        bail!("build output path must not be empty");
    }
    if output.file_name().is_none() {
        bail!("build output path must name a file: {}", output.display());
    }
    match fs::symlink_metadata(output) {
        Ok(metadata) => {
            if metadata.is_dir() {
                bail!("build output path is a directory: {}", output.display());
            }
            if !force {
                bail!(
                    "build output already exists: {} (use --force to overwrite)",
                    output.display()
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(error)
                .with_context(|| format!("failed to inspect build output {}", output.display()));
        }
    }

    let parent = output_parent(output)?;
    let metadata = fs::metadata(parent)
        .with_context(|| format!("failed to inspect output directory {}", parent.display()))?;
    if !metadata.is_dir() {
        bail!(
            "build output parent is not a directory: {}",
            parent.display()
        );
    }
    Ok(())
}

fn output_parent(output: &Path) -> Result<&Path> {
    match output.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => Ok(parent),
        _ => Ok(Path::new(".")),
    }
}

fn assemble_bundle(executable: &Path, image: &Path, manifest: &[u8], output: &Path) -> Result<()> {
    let executable_file = File::open(executable).with_context(|| {
        format!(
            "failed to open current appliance executable {}",
            executable.display()
        )
    })?;
    let image_file = File::open(image)
        .with_context(|| format!("failed to open guest image archive {}", image.display()))?;
    let output_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(output)
        .with_context(|| format!("failed to create temporary bundle {}", output.display()))?;

    let mut writer = BundleWriter::new(BufWriter::new(output_file));
    writer
        .write_executable(executable_file)
        .context("failed to write executable section")?;
    writer
        .write_image(image_file)
        .context("failed to write guest image section")?;
    writer
        .write_manifest(manifest)
        .context("failed to write manifest section")?;
    let buffer = writer
        .finish()
        .context("failed to finish appliance bundle")?;
    let file = buffer
        .into_inner()
        .map_err(|error| anyhow::anyhow!("failed to flush appliance bundle: {}", error.error()))?;
    file.sync_all().context("failed to sync appliance bundle")?;
    drop(file);
    fs::set_permissions(output, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("failed to make {} executable", output.display()))?;
    Ok(())
}

fn publish_output(temp_output: &Path, output: &Path, force: bool) -> Result<()> {
    if force {
        fs::rename(temp_output, output).with_context(|| {
            format!("failed to publish appliance bundle to {}", output.display())
        })?;
    } else {
        match fs::hard_link(temp_output, output) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                bail!(
                    "build output already exists: {} (use --force to overwrite)",
                    output.display()
                );
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("failed to publish appliance bundle to {}", output.display())
                });
            }
        }
    }
    if let Some(parent) = output.parent()
        && let Ok(directory) = File::open(parent)
    {
        let _ = directory.sync_all();
    }
    Ok(())
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn create(parent: &Path) -> Result<Self> {
        for _ in 0..16 {
            let path = parent.join(format!(".appliance-build-{}", unique_suffix()));
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!(
                            "failed to create temporary build directory in {}",
                            parent.display()
                        )
                    });
                }
            }
        }
        bail!(
            "failed to create unique temporary build directory in {}",
            parent.display()
        )
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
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
    use appliance_bundle::BundleReader;
    use std::os::unix::fs::MetadataExt;

    fn temp_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "appliance-bundle-build-test-{}-{name}-{}",
            std::process::id(),
            unique_suffix()
        ));
        let _ = fs::remove_dir_all(&path);
        path
    }

    #[test]
    fn validates_manifest_fields() {
        let valid = ApplianceManifest {
            schema: MANIFEST_SCHEMA,
            image: "alpine:latest".into(),
            entrypoint: "/bin/sh".into(),
            args: vec!["-c".into(), "true".into()],
            cpus: 1,
            memory_mib: 512,
            workspace: None,
        };
        assert!(valid.validate().is_ok());

        let mut invalid = valid.clone();
        invalid.schema = 2;
        assert!(invalid.validate().is_err());

        let mut invalid = valid.clone();
        invalid.image.clear();
        assert!(invalid.validate().is_err());

        let mut invalid = valid.clone();
        invalid.entrypoint = " ".into();
        assert!(invalid.validate().is_err());

        let mut invalid = valid.clone();
        invalid.cpus = 0;
        assert!(invalid.validate().is_err());

        let mut invalid = valid.clone();
        invalid.workspace = Some(WorkspaceDefinition {
            source: "home".into(),
            target: "/workspace".into(),
            mode: crate::WorkspaceMode::ReadOnly,
        });
        assert!(invalid.validate().is_err());

        let mut invalid = valid.clone();
        invalid.workspace = Some(WorkspaceDefinition {
            source: "cwd".into(),
            target: "workspace".into(),
            mode: crate::WorkspaceMode::ReadWrite,
        });
        assert!(invalid.validate().is_err());

        let mut with_workspace = valid.clone();
        with_workspace.workspace = Some(WorkspaceDefinition {
            source: "cwd".into(),
            target: "/workspace".into(),
            mode: crate::WorkspaceMode::ReadOnly,
        });
        assert!(with_workspace.validate().is_ok());

        let mut invalid = valid;
        invalid.memory_mib = 0;
        assert!(invalid.validate().is_err());
    }

    #[test]
    fn deserializes_manifest_without_workspace() {
        let manifest: ApplianceManifest = serde_json::from_value(serde_json::json!({
            "schema": MANIFEST_SCHEMA,
            "image": "alpine:latest",
            "entrypoint": "/bin/sh",
            "args": [],
            "cpus": 1,
            "memory_mib": 512
        }))
        .unwrap();
        assert!(manifest.workspace.is_none());
        manifest.validate().unwrap();
    }

    #[test]
    fn assembles_bundle_and_sets_permissions() {
        let root = temp_path("assemble");
        fs::create_dir_all(&root).unwrap();
        let executable_path = root.join("appliance");
        let image_path = root.join("image.msb");
        let output_path = root.join("bundle");
        fs::write(&executable_path, b"native executable bytes").unwrap();
        fs::write(&image_path, b"guest image bytes").unwrap();
        let manifest = ApplianceManifest {
            schema: MANIFEST_SCHEMA,
            image: "alpine:latest".into(),
            entrypoint: "/bin/sh".into(),
            args: vec!["-c".into()],
            cpus: 2,
            memory_mib: 256,
            workspace: None,
        };
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();

        assemble_bundle(&executable_path, &image_path, &manifest_bytes, &output_path).unwrap();

        assert_eq!(
            fs::symlink_metadata(&output_path).unwrap().mode() & 0o777,
            0o755
        );
        let mut reader = BundleReader::open(File::open(&output_path).unwrap()).unwrap();
        let parsed: ApplianceManifest = serde_json::from_value(reader.manifest().clone()).unwrap();
        assert_eq!(parsed, manifest);
        let mut copied = Vec::new();
        reader.copy_executable(&mut copied).unwrap();
        assert_eq!(copied, b"native executable bytes");
        let mut copied = Vec::new();
        reader.copy_image(&mut copied).unwrap();
        assert_eq!(copied, b"guest image bytes");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn refuses_existing_output_without_force() {
        let root = temp_path("force");
        fs::create_dir_all(&root).unwrap();
        let output_path = root.join("bundle");
        fs::write(&output_path, b"existing").unwrap();

        assert!(validate_output(&output_path, false).is_err());
        assert!(validate_output(&output_path, true).is_ok());

        let directory = root.join("directory");
        fs::create_dir_all(&directory).unwrap();
        assert!(validate_output(&directory, true).is_err());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn publish_does_not_overwrite_without_force() {
        let root = temp_path("publish");
        fs::create_dir_all(&root).unwrap();
        let temp_dir = TempDir::create(&root).unwrap();
        let temp_output = temp_dir.path().join("output");
        let output = root.join("bundle");
        fs::write(&temp_output, b"new bundle").unwrap();
        fs::write(&output, b"existing").unwrap();

        assert!(publish_output(&temp_output, &output, false).is_err());
        assert_eq!(fs::read(&output).unwrap(), b"existing");
        let temp_dir_path = temp_dir.path().to_path_buf();
        drop(temp_dir);
        assert!(!temp_dir_path.exists());

        let temp_dir = TempDir::create(&root).unwrap();
        let temp_output = temp_dir.path().join("output");
        fs::write(&temp_output, b"new bundle").unwrap();
        publish_output(&temp_output, &output, true).unwrap();
        assert_eq!(fs::read(&output).unwrap(), b"new bundle");
        let temp_dir_path = temp_dir.path().to_path_buf();
        drop(temp_dir);
        assert!(!temp_dir_path.exists());

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn opens_only_valid_bundle_magic() {
        let root = temp_path("open");
        fs::create_dir_all(&root).unwrap();
        let plain = root.join("plain");
        fs::write(&plain, b"plain executable").unwrap();
        assert!(BundledAppliance::open(&plain).unwrap().is_none());

        let executable_path = root.join("appliance");
        let image_path = root.join("image.msb");
        let bundle_path = root.join("bundle");
        fs::write(&executable_path, b"native executable bytes").unwrap();
        fs::write(&image_path, b"guest image bytes").unwrap();
        let manifest = ApplianceManifest {
            schema: MANIFEST_SCHEMA,
            image: "alpine:latest".into(),
            entrypoint: "/bin/sh".into(),
            args: Vec::new(),
            cpus: 1,
            memory_mib: 512,
            workspace: None,
        };
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        assemble_bundle(&executable_path, &image_path, &manifest_bytes, &bundle_path).unwrap();
        let opened = BundledAppliance::open(&bundle_path).unwrap().unwrap();
        assert_eq!(opened.manifest(), &manifest);

        fs::remove_dir_all(&root).unwrap();
    }
}
