use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use microsandbox::{Context as _, LocalContext, Sandbox as MicrosandboxSandbox};

use crate::provisioning::{default_home, provision_embedded};

static NEXT_SANDBOX_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeConfig {
    pub image: String,
    pub cpus: u8,
    pub memory_mib: u32,
}

impl RuntimeConfig {
    pub fn new(image: impl Into<String>, cpus: u8, memory_mib: u32) -> Self {
        Self {
            image: image.into(),
            cpus,
            memory_mib,
        }
    }

    fn validate(&self) -> Result<()> {
        if self.image.trim().is_empty() {
            bail!("runtime image reference must not be empty");
        }
        if self.cpus == 0 {
            bail!("runtime cpus must be greater than zero");
        }
        if self.memory_mib == 0 {
            bail!("runtime memory_mib must be greater than zero");
        }
        Ok(())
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

pub struct Runtime {
    context: LocalContext,
    config: RuntimeConfig,
}

impl Runtime {
    pub async fn new(config: RuntimeConfig) -> Result<Self> {
        config.validate()?;
        let home = default_home()?;
        let provisioned = provision_embedded(&home).await?;
        let context = provisioned.local_context()?;
        Ok(Self { context, config })
    }

    pub fn config(&self) -> &RuntimeConfig {
        &self.config
    }

    pub async fn create_sandbox(&self) -> Result<Sandbox> {
        let id = unique_sandbox_id();
        let inner = self
            .context
            .sandboxes()
            .builder(id.clone())
            .image(self.config.image.as_str())
            .cpus(self.config.cpus)
            .memory(self.config.memory_mib)
            .create()
            .await
            .with_context(|| format!("failed to create sandbox {id}"))?;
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
    format!(
        "appliance-{}-{timestamp:x}-{sequence:x}",
        std::process::id()
    )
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
    fn generates_valid_unique_sandbox_ids() {
        let first = unique_sandbox_id();
        let second = unique_sandbox_id();
        assert_ne!(first, second);
        assert!(first.len() <= microsandbox::MAX_SANDBOX_NAME_BYTES);
        assert!(microsandbox::validate_sandbox_name(&first).is_ok());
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
