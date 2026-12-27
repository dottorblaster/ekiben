use std::ffi::OsStr;
use std::fs::{self, DirBuilder, Permissions};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use microsandbox::config::GlobalConfig;
use microsandbox::setup::{self, InstallOptions, InstallSource, Version};
use microsandbox::{LocalContext, SecretStoreMode};

const EMBEDDED_RUNTIME_SHA256: &str =
    "7a7b6914f58bc0806585b128ce99b26088b2572a42be87531ef4424281b42572";
const EMBEDDED_RUNTIME_VERSION: &str = "0.8.7";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProvisionedRuntime {
    home: PathBuf,
    config_path: PathBuf,
    msb_path: PathBuf,
    libkrunfw_path: PathBuf,
    runtime_version: String,
}

impl ProvisionedRuntime {
    pub(crate) fn local_context(&self) -> Result<LocalContext> {
        let context = LocalContext::builder()
            .home(&self.home)
            .config_path(&self.config_path)
            .secret_store(SecretStoreMode::File)
            .disable_metrics_sample(true)
            .build()
            .context("failed to build microsandbox local context")?;

        let resolved = setup::resolve_runtime(context.config())
            .context("failed to resolve provisioned microsandbox runtime")?;
        if resolved.msb_path != self.msb_path || resolved.libkrunfw_path != self.libkrunfw_path {
            bail!(
                "resolved runtime ({}, {}) does not match provisioned runtime ({}, {}); unset MSB_PATH and MSB_LIBKRUNFW_PATH",
                resolved.msb_path.display(),
                resolved.libkrunfw_path.display(),
                self.msb_path.display(),
                self.libkrunfw_path.display()
            );
        }

        Ok(context)
    }

    pub(crate) fn runtime_version(&self) -> &str {
        &self.runtime_version
    }

    pub(crate) fn archive_sha256(&self) -> &str {
        EMBEDDED_RUNTIME_SHA256
    }
}

pub(crate) fn default_home() -> Result<PathBuf> {
    let xdg_data_home = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    private_home_from(xdg_data_home.as_deref(), home.as_deref())
}

pub(crate) async fn provision_embedded(home: &Path) -> Result<ProvisionedRuntime> {
    if !home.is_absolute() {
        bail!(
            "private runtime home must be an absolute path: {}",
            home.display()
        );
    }

    let home = ensure_private_dir(home)?;
    let config_path = home.join("config.json");
    let config = GlobalConfig {
        home: Some(home.clone()),
        ..Default::default()
    };

    let resolved = setup::install_runtime(
        &config,
        InstallOptions {
            source: InstallSource::EmbeddedArchive,
            force: false,
            verify: true,
            expected_archive_sha256: Some(EMBEDDED_RUNTIME_SHA256.to_string()),
            ..Default::default()
        },
    )
    .await
    .context("failed to provision embedded microsandbox runtime")?;

    let version = setup::resolve_runtime_version(&resolved.msb_path)
        .with_context(|| {
            format!(
                "failed to read provisioned microsandbox runtime version from {}",
                resolved.msb_path.display()
            )
        })?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "provisioned microsandbox runtime {} does not report a version",
                resolved.msb_path.display()
            )
        })?;
    validate_runtime_version(&version, EMBEDDED_RUNTIME_VERSION, &resolved.msb_path)?;

    Ok(ProvisionedRuntime {
        home,
        config_path,
        msb_path: resolved.msb_path,
        libkrunfw_path: resolved.libkrunfw_path,
        runtime_version: version.to_string(),
    })
}

fn validate_runtime_version(version: &Version, expected: &str, path: &Path) -> Result<()> {
    let expected = Version::parse(expected)
        .with_context(|| format!("invalid expected runtime version {expected}"))?;
    if version != &expected {
        bail!(
            "incompatible microsandbox runtime version at {}: expected {}, found {}",
            path.display(),
            expected,
            version
        );
    }
    Ok(())
}

fn private_home_from(xdg_data_home: Option<&OsStr>, home: Option<&OsStr>) -> Result<PathBuf> {
    let data_home = match xdg_data_home.filter(|value| !value.is_empty()) {
        Some(value) => {
            let path = PathBuf::from(value);
            if !path.is_absolute() {
                bail!("XDG_DATA_HOME must be an absolute path: {}", path.display());
            }
            path
        }
        None => {
            let home = home
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "cannot resolve private runtime storage: set XDG_DATA_HOME or HOME"
                    )
                })?;
            if !home.is_absolute() {
                bail!("HOME must be an absolute path: {}", home.display());
            }
            home.join(".local").join("share")
        }
    };

    Ok(data_home.join("appliance").join("microsandbox"))
}

pub(crate) fn ensure_private_dir(path: &Path) -> Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if metadata.file_type().is_symlink() || !metadata.is_dir() {
                bail!(
                    "private runtime home is not a directory: {}",
                    path.display()
                );
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut builder = DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder.create(path).with_context(|| {
                format!("failed to create private runtime home {}", path.display())
            })?;
        }
        Err(error) => {
            return Err(error).with_context(|| {
                format!("failed to inspect private runtime home {}", path.display())
            });
        }
    }

    if !path.is_dir() {
        bail!(
            "private runtime home is not a directory: {}",
            path.display()
        );
    }
    fs::set_permissions(path, Permissions::from_mode(0o700))
        .with_context(|| format!("failed to secure runtime home {}", path.display()))?;
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::MetadataExt;

    fn temp_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "appliance-sandbox-test-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        let _ = fs::remove_file(&path);
        path
    }

    #[test]
    fn resolves_home_from_xdg_data_home() {
        let path = private_home_from(Some(OsStr::new("/tmp/xdg")), Some(OsStr::new("/home/user")))
            .unwrap();
        assert_eq!(path, PathBuf::from("/tmp/xdg/appliance/microsandbox"));
    }

    #[test]
    fn resolves_home_from_user_home() {
        let path = private_home_from(None, Some(OsStr::new("/home/user"))).unwrap();
        assert_eq!(
            path,
            PathBuf::from("/home/user/.local/share/appliance/microsandbox")
        );
    }

    #[test]
    fn rejects_relative_or_missing_base_directories() {
        assert!(private_home_from(Some(OsStr::new("relative")), None).is_err());
        assert!(private_home_from(None, Some(OsStr::new("relative"))).is_err());
        assert!(private_home_from(None, None).is_err());
        assert!(private_home_from(Some(OsStr::new("")), Some(OsStr::new(""))).is_err());
    }

    #[test]
    fn creates_and_enforces_private_directory() {
        let path = temp_path("private-dir");
        let home = ensure_private_dir(&path).unwrap();
        assert_eq!(home, path);
        let metadata = fs::symlink_metadata(&home).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o700);
        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn rejects_symlink_and_regular_file_runtime_homes() {
        let root = temp_path("not-dir");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("file");
        fs::write(&file, b"x").unwrap();
        assert!(ensure_private_dir(&file).is_err());

        let link = root.join("link");
        std::os::unix::fs::symlink(&root, &link).unwrap();
        assert!(ensure_private_dir(&link).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[tokio::test]
    async fn provisions_embedded_runtime_into_private_home() {
        let home = temp_path("provision");
        let runtime = provision_embedded(&home).await.unwrap();

        assert_eq!(runtime.home, home);
        assert_eq!(runtime.msb_path, home.join("bin").join("msb"));
        assert_eq!(
            runtime.libkrunfw_path,
            home.join("lib").join("libkrunfw.so.5.6.1")
        );
        assert!(runtime.msb_path.is_file());
        assert!(runtime.libkrunfw_path.is_file());
        assert_eq!(fs::symlink_metadata(&home).unwrap().mode() & 0o777, 0o700);

        let context = runtime.local_context().unwrap();
        assert_eq!(context.config().home(), home);
        drop(context);

        let again = provision_embedded(&home).await.unwrap();
        assert_eq!(again, runtime);
        assert_eq!(runtime.runtime_version(), "0.8.7");
        assert_eq!(runtime.archive_sha256(), EMBEDDED_RUNTIME_SHA256);

        fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn rejects_incompatible_runtime_version() {
        let path = Path::new("/tmp/msb");
        let expected = Version::parse("0.8.7").unwrap();
        assert!(validate_runtime_version(&expected, "0.8.7", path).is_ok());
        let newer = Version::parse("0.9.0").unwrap();
        let error = validate_runtime_version(&newer, "0.8.7", path).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("incompatible microsandbox runtime version")
        );
        assert!(error.to_string().contains("0.8.7"));
        assert!(error.to_string().contains("0.9.0"));
    }
}
