use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail};
use ekiben_runtime::{Runtime, RuntimeConfig};
use microsandbox::context::Context as _;
use microsandbox::sandbox::{FsSetAttrs, PullPolicy};
use microsandbox::{LocalContext, RegistryAuth, SecretStoreMode};

const IMAGE: &str = "alpine:latest";
const PROGRAM: &str = "/usr/local/bin/hello-ekiben";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TempRoot {
    path: PathBuf,
}

impl TempRoot {
    fn create() -> Result<Self> {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let home = std::env::var_os("HOME").context("HOME must be set for snapshot test")?;
        let path = PathBuf::from(home).join(format!("ekr{}-{sequence}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .with_context(|| format!("failed to create temporary directory {}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct EnvGuard {
    saved: Vec<(&'static str, Option<OsString>)>,
}

impl EnvGuard {
    fn new() -> Self {
        Self { saved: Vec::new() }
    }

    fn remember(&mut self, key: &'static str) {
        if !self.saved.iter().any(|(saved, _)| *saved == key) {
            self.saved.push((key, std::env::var_os(key)));
        }
    }

    fn set(&mut self, key: &'static str, value: impl AsRef<OsStr>) {
        self.remember(key);
        unsafe {
            std::env::set_var(key, value);
        }
    }

    fn remove(&mut self, key: &'static str) {
        self.remember(key);
        unsafe {
            std::env::remove_var(key);
        }
    }

    fn isolate(&mut self, root: &Path, prefix: &str) {
        self.set("HOME", root.join(format!("{prefix}h")));
        self.set("XDG_DATA_HOME", root.join(format!("{prefix}d")));
        self.set("XDG_CACHE_HOME", root.join(format!("{prefix}c")));
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..).rev() {
            unsafe {
                match value {
                    Some(value) => std::env::set_var(key, value),
                    None => std::env::remove_var(key),
                }
            }
        }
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

fn provisioned_context(runtime_home: &Path) -> Result<LocalContext> {
    LocalContext::builder()
        .home(runtime_home)
        .config_path(runtime_home.join("config.json"))
        .secret_store(SecretStoreMode::File)
        .disable_metrics_sample(true)
        .build()
        .context("failed to build isolated microsandbox context")
}

#[tokio::test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
async fn guest_filesystem_modifications_survive_export_and_offline_restore() -> Result<()> {
    let temp = TempRoot::create()?;
    let mut env = EnvGuard::new();
    env.remove("MSB_PATH");
    env.remove("MSB_LIBKRUNFW_PATH");
    env.isolate(temp.path(), "o");

    {
        let runtime = Runtime::new(RuntimeConfig::new(IMAGE, 1, 512)).await?;
        drop(runtime);
    }

    let runtime_home = temp.path().join("od").join("ekiben").join("microsandbox");
    let context = provisioned_context(&runtime_home)?;

    let suffix = unique_suffix();
    let marker = format!("hello-ekiben-{suffix}");
    let sandbox_name = format!("ekiben-box-{suffix}");
    let snapshot_group = format!("ekiben-snap-{suffix}");

    let sandbox = context
        .sandboxes()
        .builder(sandbox_name.clone())
        .image(IMAGE)
        .cpus(1)
        .memory(512)
        .pull_policy(PullPolicy::IfMissing)
        .registry(|registry| registry.auth(RegistryAuth::Anonymous))
        .disable_network()
        .create()
        .await
        .context("failed to create temporary source sandbox")?;

    let prepared = sandbox
        .shell("mkdir -p /usr/local/bin")
        .await
        .context("failed to prepare guest binary directory")?;
    if !prepared.status().success {
        bail!(
            "failed to create /usr/local/bin in guest: {}",
            prepared.stderr()?
        );
    }

    let contents = format!("#!/bin/sh\nprintf '%s\\n' '{marker}'\n");
    sandbox
        .fs()
        .write(PROGRAM, contents.as_bytes())
        .await
        .context("failed to write guest executable")?;
    sandbox
        .fs()
        .set_stat(
            PROGRAM,
            true,
            FsSetAttrs {
                mode: Some(0o755),
                ..Default::default()
            },
        )
        .await
        .context("failed to mark guest file executable")?;

    let original_mode = sandbox
        .fs()
        .stat(PROGRAM)
        .await
        .context("failed to stat guest executable")?;
    assert_eq!(original_mode.mode & 0o777, 0o755);

    sandbox
        .stop()
        .await
        .context("failed to stop temporary source sandbox")?;

    let capture = sandbox
        .snapshot_with(&snapshot_group, |options| options)
        .await
        .context("failed to capture disk snapshot")?;
    let archive = temp.path().join("image.msb");
    capture
        .checkpoint
        .save_with(&archive, |options| options.with_image())
        .await
        .with_context(|| format!("failed to export snapshot archive to {}", archive.display()))?;

    capture
        .snapshot
        .remove()
        .await
        .context("failed to remove temporary snapshot group")?;
    sandbox
        .destroy()
        .await
        .context("failed to destroy temporary source sandbox")?;
    drop(sandbox);
    drop(capture);
    drop(context);

    env.isolate(temp.path(), "f");
    env.set("HTTP_PROXY", "http://127.0.0.1:1");
    env.set("HTTPS_PROXY", "http://127.0.0.1:1");
    env.set("ALL_PROXY", "http://127.0.0.1:1");
    env.remove("NO_PROXY");
    env.remove("no_proxy");

    let runtime = Runtime::from_archive(archive.as_path(), 1, 512)
        .await
        .context("failed to import archive into fresh runtime store")?;
    let restored = runtime
        .create_sandbox()
        .await
        .context("failed to restore sandbox from archive")?;

    let executed = restored
        .exec(PROGRAM, std::iter::empty::<&str>())
        .await
        .context("failed to execute restored guest program")?;
    if !executed.success() {
        bail!(
            "restored guest program exited with code {}: {}",
            executed.exit_code,
            executed.stderr
        );
    }
    assert_eq!(executed.stdout, format!("{marker}\n"));
    assert!(executed.stderr.is_empty());

    let mode = restored
        .exec("/bin/stat", ["-c", "%a", PROGRAM])
        .await
        .context("failed to inspect restored executable permissions")?;
    if !mode.success() {
        bail!("failed to stat restored executable: {}", mode.stderr);
    }
    assert_eq!(mode.stdout.trim(), "755");

    restored
        .destroy()
        .await
        .context("failed to destroy restored sandbox")?;
    drop(runtime);
    drop(env);

    fs::remove_dir_all(temp.path()).with_context(|| {
        format!(
            "failed to remove temporary test root {}",
            temp.path().display()
        )
    })?;
    Ok(())
}
