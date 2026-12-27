use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use microsandbox::sandbox::MountBuilder;
use microsandbox::sandbox::PullPolicy;
use microsandbox::snapshot::SnapshotReference;
use microsandbox::{Context as _, LocalContext, Sandbox as MicrosandboxSandbox};

use crate::cache::{Cache, ImportedImage, RuntimeIdentity, TemporaryFile};
use crate::config::{validate_output_name, validate_resources};
use crate::provisioning::{default_home, provision_embedded};
use crate::volume::{VolumeConfig, canonical_volume_target, native_volume_name, validate_volumes};
use crate::workspace::{WorkspaceConfig, WorkspaceMode, canonical_workspace_target};

static NEXT_SANDBOX_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeConfig {
    pub image: String,
    pub cpus: u8,
    pub memory_mib: u32,
    pub appliance: Option<String>,
    pub workspace: Option<WorkspaceConfig>,
    pub volumes: Vec<VolumeConfig>,
}

impl RuntimeConfig {
    pub fn new(image: impl Into<String>, cpus: u8, memory_mib: u32) -> Self {
        Self {
            image: image.into(),
            cpus,
            memory_mib,
            appliance: None,
            workspace: None,
            volumes: Vec::new(),
        }
    }

    fn validate(&self) -> Result<()> {
        if self.image.trim().is_empty() {
            bail!("runtime image reference must not be empty");
        }
        let workspace_target = match &self.workspace {
            Some(workspace) => {
                workspace.validate()?;
                Some(canonical_workspace_target(&workspace.target)?)
            }
            None => None,
        };
        validate_volumes(
            self.volumes
                .iter()
                .map(|volume| (volume.name.as_str(), volume.target.as_str())),
            workspace_target.as_deref(),
        )?;
        if !self.volumes.is_empty() {
            let appliance = self
                .appliance
                .as_deref()
                .context("runtime volumes require an appliance identity")?;
            validate_output_name(appliance)?;
        } else if let Some(appliance) = &self.appliance {
            validate_output_name(appliance)?;
        }
        validate_resources(self.cpus, self.memory_mib)
    }
}

fn validate_archive(archive: &Path) -> Result<()> {
    if archive.as_os_str().is_empty() {
        bail!("runtime archive path must not be empty");
    }
    if archive.is_dir() {
        bail!("runtime archive path is a directory: {}", archive.display());
    }
    Ok(())
}

fn configure_workspace_mount(workspace: &WorkspaceConfig, mount: MountBuilder) -> MountBuilder {
    let mount = mount.bind(workspace.host.clone());
    if workspace.mode == WorkspaceMode::ReadOnly {
        mount.readonly()
    } else {
        mount
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CommandOutput {
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }
}

struct ArchiveSource {
    path: PathBuf,
    _temporary: Option<TemporaryFile>,
}

impl ArchiveSource {
    fn file(path: PathBuf) -> Self {
        Self {
            path,
            _temporary: None,
        }
    }

    fn temporary(path: PathBuf, temporary: TemporaryFile) -> Self {
        Self {
            path,
            _temporary: Some(temporary),
        }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

pub struct Runtime {
    context: LocalContext,
    config: RuntimeConfig,
    archive: Option<ArchiveSource>,
    cache: Cache,
    runtime_identity: RuntimeIdentity,
}

impl Runtime {
    pub async fn new(config: RuntimeConfig) -> Result<Self> {
        config.validate()?;
        Self::with_archive(config, None).await
    }

    pub async fn from_archive(
        archive: impl Into<PathBuf>,
        cpus: u8,
        memory_mib: u32,
    ) -> Result<Self> {
        let archive = archive.into();
        validate_archive(&archive)?;
        validate_resources(cpus, memory_mib)?;
        let config = RuntimeConfig {
            image: String::new(),
            cpus,
            memory_mib,
            appliance: None,
            workspace: None,
            volumes: Vec::new(),
        };
        Self::with_archive(config, Some(archive)).await
    }

    async fn with_archive(config: RuntimeConfig, archive: Option<PathBuf>) -> Result<Self> {
        Self::with_archive_source(config, archive.map(ArchiveSource::file)).await
    }

    pub(crate) async fn with_temporary_archive(
        config: RuntimeConfig,
        path: PathBuf,
        temporary: TemporaryFile,
    ) -> Result<Self> {
        Self::with_archive_source(config, Some(ArchiveSource::temporary(path, temporary))).await
    }

    async fn with_archive_source(
        config: RuntimeConfig,
        archive: Option<ArchiveSource>,
    ) -> Result<Self> {
        let home = default_home()?;
        let provisioned = provision_embedded(&home).await?;
        let runtime_identity = RuntimeIdentity {
            archive_sha256: provisioned.archive_sha256().to_owned(),
            version: provisioned.runtime_version().to_owned(),
        };
        let cache = Cache::from_env()?;
        cache
            .ensure_provisioning_metadata(&runtime_identity)
            .await?;
        let context = provisioned.local_context()?;
        Ok(Self {
            context,
            config,
            archive,
            cache,
            runtime_identity,
        })
    }

    pub fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    fn resolved_volumes(&self) -> Result<Vec<(String, String)>> {
        if self.config.volumes.is_empty() {
            return Ok(Vec::new());
        }
        let appliance = self
            .config
            .appliance
            .as_deref()
            .context("runtime volumes require an appliance identity")?;
        self.config
            .volumes
            .iter()
            .map(|volume| {
                Ok((
                    canonical_volume_target(&volume.target)?,
                    native_volume_name(appliance, &volume.name),
                ))
            })
            .collect()
    }

    pub async fn create_sandbox(&self) -> Result<Sandbox> {
        let id = unique_sandbox_id();
        let volumes = self.resolved_volumes()?;
        let inner = match &self.archive {
            Some(archive) => {
                let archive_path = archive.path();
                let context = &self.context;
                let (metadata, _) = self
                    .cache
                    .ensure_offline_image(
                        archive_path,
                        &self.runtime_identity,
                        |metadata| {
                            let reference = metadata.snapshot_reference.clone();
                            let expected_digest = metadata.snapshot_digest.clone();
                            async move {
                                let path = Path::new(&reference);
                                if !path.starts_with(context.snapshots_dir()) || !path.is_dir() {
                                    return Ok(false);
                                }
                                let checkpoint = context
                                    .checkpoints()
                                    .open_ref(SnapshotReference::path(&reference))
                                    .await
                                    .with_context(|| {
                                        format!("failed to open cached snapshot {}", path.display())
                                    })?;
                                if checkpoint.digest() != expected_digest {
                                    bail!(
                                        "cached snapshot {} digest mismatch: expected {}, found {}",
                                        path.display(),
                                        expected_digest,
                                        checkpoint.digest()
                                    );
                                }
                                Ok(true)
                            }
                        },
                        |blob_path| {
                            let context = &self.context;
                            async move {
                                let imported = context
                                    .checkpoints()
                                    .load(&blob_path, None)
                                    .await
                                    .with_context(|| {
                                    format!(
                                        "failed to import offline image archive {}",
                                        blob_path.display()
                                    )
                                })?;
                                Ok(ImportedImage {
                                    snapshot_id: imported.id().to_owned(),
                                    snapshot_digest: imported.digest().to_owned(),
                                    snapshot_reference: imported.reference().value().to_owned(),
                                })
                            }
                        },
                    )
                    .await
                    .with_context(|| {
                        format!(
                            "failed to provision offline guest image from archive {}",
                            archive_path.display()
                        )
                    })?;
                let mut builder = self
                    .context
                    .sandboxes()
                    .restore_ref(SnapshotReference::path(metadata.snapshot_reference))
                    .name(id.clone())
                    .cpus(self.config.cpus)
                    .memory(self.config.memory_mib)
                    .pull_policy(PullPolicy::Never);
                if let Some(workspace) = &self.config.workspace {
                    builder = builder
                        .workdir(workspace.target.clone())
                        .volume(workspace.target.clone(), |mount| {
                            configure_workspace_mount(workspace, mount)
                        });
                }
                for (target, volume_name) in &volumes {
                    let volume_name = volume_name.clone();
                    builder = builder.volume(target.clone(), move |mount| {
                        mount.named_with(volume_name, |volume| volume.ensure_exists())
                    });
                }
                builder.restore().await.with_context(|| {
                    format!(
                        "failed to create sandbox {id} from archive {}",
                        archive_path.display()
                    )
                })?
            }
            None => {
                let mut builder = self
                    .context
                    .sandboxes()
                    .builder(id.clone())
                    .image(self.config.image.as_str())
                    .cpus(self.config.cpus)
                    .memory(self.config.memory_mib);
                if let Some(workspace) = &self.config.workspace {
                    builder = builder
                        .workdir(workspace.target.clone())
                        .volume(workspace.target.clone(), |mount| {
                            configure_workspace_mount(workspace, mount)
                        });
                }
                for (target, volume_name) in &volumes {
                    let volume_name = volume_name.clone();
                    builder = builder.volume(target.clone(), move |mount| {
                        mount.named_with(volume_name, |volume| volume.ensure_exists())
                    });
                }
                builder
                    .create()
                    .await
                    .with_context(|| format!("failed to create sandbox {id}"))?
            }
        };
        Ok(Sandbox {
            id,
            inner: Some(inner),
        })
    }
}

pub struct Sandbox {
    id: String,
    inner: Option<MicrosandboxSandbox>,
}

impl Sandbox {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub async fn exec(
        &self,
        command: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<CommandOutput> {
        let inner = self
            .inner
            .as_ref()
            .context("sandbox has already been destroyed")?;
        let output = inner
            .exec(command, args)
            .await
            .with_context(|| format!("failed to execute command in sandbox {}", self.id))?;
        let stdout = output
            .stdout()
            .context("guest command stdout is not valid UTF-8")?;
        let stderr = output
            .stderr()
            .context("guest command stderr is not valid UTF-8")?;
        Ok(CommandOutput {
            exit_code: output.status().code,
            stdout,
            stderr,
        })
    }

    pub(crate) async fn exec_stream(
        &self,
        command: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> Result<microsandbox::ExecHandle> {
        let inner = self
            .inner
            .as_ref()
            .context("sandbox has already been destroyed")?;
        inner
            .exec_stream(command, args)
            .await
            .with_context(|| format!("failed to execute command in sandbox {}", self.id))
    }

    pub async fn exec_interactive(
        &self,
        command: impl Into<String>,
        args: impl IntoIterator<Item = impl Into<String>>,
        tty: bool,
    ) -> Result<i32> {
        let inner = self
            .inner
            .as_ref()
            .context("sandbox has already been destroyed")?;
        let program = command.into();
        let args = args.into_iter().map(Into::into).collect();
        crate::interactive::exec(inner, &self.id, program, args, tty).await
    }

    pub async fn shutdown(&self) -> Result<()> {
        let inner = self
            .inner
            .as_ref()
            .context("sandbox has already been destroyed")?;
        inner
            .stop()
            .await
            .with_context(|| format!("failed to shut down sandbox {}", self.id))
    }

    pub async fn destroy(mut self) -> Result<()> {
        let inner = self
            .inner
            .as_ref()
            .context("sandbox has already been destroyed")?;
        let result = inner
            .destroy()
            .await
            .with_context(|| format!("failed to destroy sandbox {}", self.id));
        if result.is_ok() {
            self.inner = None;
        }
        result
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let Some(inner) = self.inner.take() else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = inner.destroy().await;
            });
        }
    }
}

pub(crate) fn unique_sandbox_id() -> String {
    let sequence = NEXT_SANDBOX_ID.fetch_add(1, Ordering::Relaxed);
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    format!("ekiben-{}-{timestamp:x}-{sequence:x}", std::process::id())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_runtime_config() {
        assert!(
            RuntimeConfig::new("alpine:latest", 1, 512)
                .validate()
                .is_ok()
        );
        assert!(RuntimeConfig::new("", 1, 512).validate().is_err());
        assert!(RuntimeConfig::new("   ", 1, 512).validate().is_err());
        assert!(
            RuntimeConfig::new("alpine:latest", 0, 512)
                .validate()
                .is_err()
        );
        assert!(
            RuntimeConfig::new("alpine:latest", 1, 0)
                .validate()
                .is_err()
        );
    }

    #[test]
    fn validates_runtime_workspace_config() {
        let workspace = WorkspaceConfig {
            host: PathBuf::from("/tmp/workspace"),
            target: "/workspace".into(),
            mode: WorkspaceMode::ReadOnly,
        };
        let mut config = RuntimeConfig::new("alpine:latest", 1, 512);
        config.workspace = Some(workspace);
        assert!(config.validate().is_ok());

        config.workspace = Some(WorkspaceConfig {
            host: PathBuf::from("relative"),
            target: "/workspace".into(),
            mode: WorkspaceMode::ReadWrite,
        });
        assert!(config.validate().is_err());

        config.workspace = Some(WorkspaceConfig {
            host: PathBuf::from("/tmp/workspace"),
            target: "/workspace/../etc".into(),
            mode: WorkspaceMode::ReadWrite,
        });
        assert!(config.validate().is_err());
    }

    #[test]
    fn validates_archive_inputs() {
        assert!(validate_archive(Path::new("alpine.msb")).is_ok());
        assert!(validate_archive(Path::new("")).is_err());
        let directory = std::env::temp_dir().join(format!(
            "ekiben-runtime-test-{}-directory",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        assert!(validate_archive(&directory).is_err());
        std::fs::remove_dir_all(&directory).unwrap();
        assert!(validate_resources(0, 512).is_err());
        assert!(validate_resources(1, 0).is_err());
        assert!(validate_resources(1, 512).is_ok());
    }

    #[test]
    fn generates_valid_unique_sandbox_ids() {
        let first = unique_sandbox_id();
        let second = unique_sandbox_id();
        assert_ne!(first, second);
        assert!(first.len() <= microsandbox::MAX_SANDBOX_NAME_BYTES);
        assert!(microsandbox::validate_sandbox_name(&first).is_ok());
    }

    #[test]
    fn validates_runtime_volume_config() {
        let mut config = RuntimeConfig::new("alpine:latest", 1, 512);
        config.volumes = vec![VolumeConfig::new("data", "/data")];
        assert!(config.validate().is_err());

        config.appliance = Some("demo".into());
        assert!(config.validate().is_ok());

        config.volumes = vec![
            VolumeConfig::new("data", "/data"),
            VolumeConfig::new("other", "/data/"),
        ];
        assert!(config.validate().is_err());

        config.volumes = vec![VolumeConfig::new("data", "/workspace")];
        config.workspace = Some(WorkspaceConfig {
            host: PathBuf::from("/tmp/workspace"),
            target: "/workspace".into(),
            mode: WorkspaceMode::ReadWrite,
        });
        assert!(config.validate().is_err());

        config.volumes = Vec::new();
        config.appliance = Some("../escape".into());
        assert!(config.validate().is_err());
    }

    #[test]
    fn reports_command_success() {
        let output = CommandOutput {
            exit_code: 0,
            stdout: "ok".to_string(),
            stderr: String::new(),
        };
        assert!(output.success());
        assert!(
            !CommandOutput {
                exit_code: 1,
                ..output
            }
            .success()
        );
    }
}
