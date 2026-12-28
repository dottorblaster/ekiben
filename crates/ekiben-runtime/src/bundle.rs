use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Read as _, Seek as _, SeekFrom};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use ekiben_bundle::{BundleReader, BundleWriter, FOOTER_SIZE, MAGIC};
use serde::{Deserialize, Serialize};

use crate::build::{BuildProgress, BuildStage};
use crate::cache::Cache;
use crate::config::{BuildConfig, validate_appliance_settings};
use crate::export::{export_image_with_progress, export_with_plan};
use crate::runtime::{Runtime, RuntimeConfig};
use crate::volume::VolumeDefinition;
use crate::workspace::WorkspaceDefinition;

const MANIFEST_SCHEMA: u32 = 1;
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EkibenManifest {
    pub schema: u32,
    pub image: String,
    pub entrypoint: String,
    pub args: Vec<String>,
    pub cpus: u8,
    pub memory_mib: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appliance: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<WorkspaceDefinition>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub volumes: Vec<VolumeDefinition>,
}

impl EkibenManifest {
    pub fn validate(&self) -> Result<()> {
        if self.schema != MANIFEST_SCHEMA {
            bail!(
                "unsupported ekiben manifest schema {} (expected {})",
                self.schema,
                MANIFEST_SCHEMA
            );
        }
        if self.image.trim().is_empty() {
            bail!("ekiben image reference must not be empty");
        }
        if self.entrypoint.trim().is_empty() {
            bail!("ekiben entrypoint must not be empty");
        }
        validate_appliance_settings(
            self.cpus,
            self.memory_mib,
            self.appliance.as_deref(),
            self.workspace.as_ref(),
            &self.volumes,
        )
    }
}

pub async fn build_ekiben(config: BuildConfig) -> Result<()> {
    let executable =
        std::env::current_exe().context("failed to resolve the current ekiben executable")?;
    build_ekiben_from_executable(&executable, config).await
}

fn manifest_from_build_config(config: &BuildConfig) -> EkibenManifest {
    EkibenManifest {
        schema: MANIFEST_SCHEMA,
        image: config.image.clone(),
        entrypoint: config.entrypoint.clone(),
        args: config.args.clone(),
        cpus: config.cpus,
        memory_mib: config.memory_mib,
        appliance: config.appliance.clone(),
        workspace: config.workspace.clone(),
        volumes: config.volumes.clone(),
    }
}

async fn build_ekiben_from_executable(executable: &Path, config: BuildConfig) -> Result<()> {
    let started = Instant::now();
    config.validate()?;
    let manifest = manifest_from_build_config(&config);
    manifest.validate()?;
    validate_output(&config.output, config.force)?;

    let progress = BuildProgress::enabled();
    let parent = output_parent(&config.output)?;
    let temp_dir = TempDir::create(parent)?;
    let archive_path = temp_dir.path().join("image.msb");

    let exported = if config.build_plan.is_empty() {
        export_image_with_progress(&manifest.image, &archive_path, progress).await
    } else {
        export_with_plan(
            &manifest.image,
            config.cpus,
            config.memory_mib,
            &config.build_plan,
            &archive_path,
            progress,
        )
        .await
    };
    exported.with_context(|| format!("failed to export guest image {}", manifest.image))?;

    progress.stage(BuildStage::PackagingExecutable);
    let package_stage = || format!("failed stage {}", BuildStage::PackagingExecutable.label());
    let manifest_bytes = serde_json::to_vec(&manifest)
        .context("failed to serialize ekiben manifest")
        .with_context(package_stage)?;
    let temp_output = temp_dir.path().join("output");
    assemble_bundle(executable, &archive_path, &manifest_bytes, &temp_output)
        .with_context(package_stage)?;
    publish_output(&temp_output, &config.output, config.force).with_context(package_stage)?;

    let size = fs::metadata(&config.output)
        .with_context(|| {
            format!(
                "failed to measure built executable {}",
                config.output.display()
            )
        })?
        .len();
    progress.success(&config.output, size, started.elapsed());
    Ok(())
}

pub struct BundledEkiben {
    manifest: EkibenManifest,
    reader: BundleReader<File>,
}

impl BundledEkiben {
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

        let reader = BundleReader::open(file).context("invalid ekiben bundle")?;
        let manifest: EkibenManifest = serde_json::from_value(reader.manifest().clone())
            .context("invalid ekiben bundle manifest")?;
        manifest
            .validate()
            .context("invalid ekiben bundle manifest")?;
        Ok(Some(Self { manifest, reader }))
    }

    pub fn manifest(&self) -> &EkibenManifest {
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
        let volumes = self
            .manifest
            .volumes
            .iter()
            .map(VolumeDefinition::resolve)
            .collect::<Result<Vec<_>>>()?;
        let mut config = RuntimeConfig::new(
            self.manifest.image.clone(),
            self.manifest.cpus,
            self.manifest.memory_mib,
        );
        config.appliance = self.manifest.appliance.clone();
        config.workspace = workspace;
        config.volumes = volumes;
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
            "failed to open current ekiben executable {}",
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
    let buffer = writer.finish().context("failed to finish ekiben bundle")?;
    let file = buffer
        .into_inner()
        .map_err(|error| anyhow::anyhow!("failed to flush ekiben bundle: {}", error.error()))?;
    file.sync_all().context("failed to sync ekiben bundle")?;
    drop(file);
    fs::set_permissions(output, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("failed to make {} executable", output.display()))?;
    Ok(())
}

fn publish_output(temp_output: &Path, output: &Path, force: bool) -> Result<()> {
    if force {
        fs::rename(temp_output, output)
            .with_context(|| format!("failed to publish ekiben bundle to {}", output.display()))?;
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
                    format!("failed to publish ekiben bundle to {}", output.display())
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
            let path = parent.join(format!(".ekiben-build-{}", unique_suffix()));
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
    use crate::BuildPlan;
    use ekiben_bundle::BundleReader;
    use std::os::unix::fs::MetadataExt;

    fn temp_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ekiben-bundle-build-test-{}-{name}-{}",
            std::process::id(),
            unique_suffix()
        ));
        let _ = fs::remove_dir_all(&path);
        path
    }

    #[test]
    fn manifest_excludes_build_plan_provisioning() {
        let config = BuildConfig {
            appliance: Some("demo".into()),
            image: "alpine:latest".into(),
            entrypoint: "/bin/sh".into(),
            args: Vec::new(),
            output: PathBuf::from("demo"),
            cpus: 1,
            memory_mib: 512,
            workspace: None,
            volumes: Vec::new(),
            build_plan: BuildPlan {
                system_setup: Some("#!/bin/sh\napk add --no-cache git\n".into()),
                harness_files: Vec::new(),
                harness_install: Some("#!/bin/sh\ninstall-agent\n".into()),
            },
            force: false,
        };
        let manifest = manifest_from_build_config(&config);
        let json = serde_json::to_value(&manifest).unwrap();
        let text = json.to_string();
        assert!(!text.contains("system_setup"));
        assert!(!text.contains("harness_install"));
        assert!(!text.contains("apk add --no-cache git"));
        assert!(!text.contains("install-agent"));
        let parsed: EkibenManifest = serde_json::from_value(json).unwrap();
        assert_eq!(parsed, manifest);
    }

    #[test]
    fn validates_manifest_fields() {
        let valid = EkibenManifest {
            schema: MANIFEST_SCHEMA,
            image: "alpine:latest".into(),
            entrypoint: "/bin/sh".into(),
            args: vec!["-c".into(), "true".into()],
            cpus: 1,
            memory_mib: 512,
            appliance: None,
            workspace: None,
            volumes: Vec::new(),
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
    fn validates_manifest_volumes_and_appliance_identity() {
        let mut manifest = EkibenManifest {
            schema: MANIFEST_SCHEMA,
            image: "alpine:latest".into(),
            entrypoint: "/bin/sh".into(),
            args: Vec::new(),
            cpus: 1,
            memory_mib: 512,
            appliance: None,
            workspace: None,
            volumes: vec![VolumeDefinition {
                name: "data".into(),
                target: "/data".into(),
            }],
        };
        assert!(manifest.validate().is_err());

        manifest.appliance = Some("demo".into());
        assert!(manifest.validate().is_ok());

        manifest.volumes.push(VolumeDefinition {
            name: "other".into(),
            target: "/data/".into(),
        });
        assert!(manifest.validate().is_err());

        manifest.volumes = vec![VolumeDefinition {
            name: "data".into(),
            target: "/data".into(),
        }];
        manifest.appliance = Some("../bad".into());
        assert!(manifest.validate().is_err());
    }

    #[test]
    fn serializes_and_deserializes_volumes() {
        let manifest = EkibenManifest {
            schema: MANIFEST_SCHEMA,
            image: "alpine:latest".into(),
            entrypoint: "/bin/sh".into(),
            args: Vec::new(),
            cpus: 1,
            memory_mib: 512,
            appliance: Some("demo".into()),
            workspace: None,
            volumes: vec![
                VolumeDefinition {
                    name: "data".into(),
                    target: "/data".into(),
                },
                VolumeDefinition {
                    name: "cache".into(),
                    target: "/cache".into(),
                },
            ],
        };
        let bytes = serde_json::to_vec(&manifest).unwrap();
        let parsed: EkibenManifest = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed, manifest);
        parsed.validate().unwrap();
    }

    #[test]
    fn deserializes_manifest_without_workspace() {
        let manifest: EkibenManifest = serde_json::from_value(serde_json::json!({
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
        let executable_path = root.join("ekiben");
        let image_path = root.join("image.msb");
        let output_path = root.join("bundle");
        fs::write(&executable_path, b"native executable bytes").unwrap();
        fs::write(&image_path, b"guest image bytes").unwrap();
        let manifest = EkibenManifest {
            schema: MANIFEST_SCHEMA,
            image: "alpine:latest".into(),
            entrypoint: "/bin/sh".into(),
            args: vec!["-c".into()],
            cpus: 2,
            memory_mib: 256,
            appliance: None,
            workspace: None,
            volumes: Vec::new(),
        };
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();

        assemble_bundle(&executable_path, &image_path, &manifest_bytes, &output_path).unwrap();

        assert_eq!(
            fs::symlink_metadata(&output_path).unwrap().mode() & 0o777,
            0o755
        );
        let mut reader = BundleReader::open(File::open(&output_path).unwrap()).unwrap();
        let parsed: EkibenManifest = serde_json::from_value(reader.manifest().clone()).unwrap();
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
        assert!(BundledEkiben::open(&plain).unwrap().is_none());

        let executable_path = root.join("ekiben");
        let image_path = root.join("image.msb");
        let bundle_path = root.join("bundle");
        fs::write(&executable_path, b"native executable bytes").unwrap();
        fs::write(&image_path, b"guest image bytes").unwrap();
        let manifest = EkibenManifest {
            schema: MANIFEST_SCHEMA,
            image: "alpine:latest".into(),
            entrypoint: "/bin/sh".into(),
            args: Vec::new(),
            cpus: 1,
            memory_mib: 512,
            appliance: None,
            workspace: None,
            volumes: Vec::new(),
        };
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        assemble_bundle(&executable_path, &image_path, &manifest_bytes, &bundle_path).unwrap();
        let opened = BundledEkiben::open(&bundle_path).unwrap().unwrap();
        assert_eq!(opened.manifest(), &manifest);

        fs::remove_dir_all(&root).unwrap();
    }
}
