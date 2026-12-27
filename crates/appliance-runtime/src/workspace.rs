use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkspaceMode {
    #[serde(rename = "ro")]
    ReadOnly,
    #[serde(rename = "rw")]
    ReadWrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceDefinition {
    pub source: String,
    pub target: String,
    pub mode: WorkspaceMode,
}

impl WorkspaceDefinition {
    pub fn validate(&self) -> Result<()> {
        if self.source != "cwd" {
            bail!(
                "unsupported workspace source {:?} (expected \"cwd\")",
                self.source
            );
        }
        canonical_workspace_target(&self.target)?;
        Ok(())
    }

    pub(crate) fn resolve(&self) -> Result<WorkspaceConfig> {
        self.validate()?;
        let host = std::env::current_dir()
            .context("failed to resolve current working directory for workspace")?;
        Ok(WorkspaceConfig {
            host,
            target: canonical_workspace_target(&self.target)?,
            mode: self.mode,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceConfig {
    pub host: PathBuf,
    pub target: String,
    pub mode: WorkspaceMode,
}

impl WorkspaceConfig {
    pub(crate) fn validate(&self) -> Result<()> {
        if !self.host.is_absolute() {
            bail!(
                "workspace host path must be absolute: {}",
                self.host.display()
            );
        }
        canonical_workspace_target(&self.target)?;
        Ok(())
    }
}

pub(crate) fn canonical_workspace_target(target: &str) -> Result<String> {
    if target.is_empty() {
        bail!("workspace target must not be empty");
    }
    if target.contains('\0') {
        bail!("workspace target must not contain NUL");
    }
    if !target.starts_with('/') {
        bail!("workspace target must be an absolute guest path: {target}");
    }
    if target.contains(':') || target.contains(';') || target.contains(',') {
        bail!("workspace target must not contain ':', ';', or ',': {target}");
    }

    let mut components = Vec::new();
    for component in target.split('/') {
        match component {
            "" | "." => continue,
            ".." => bail!("workspace target must not contain '..': {target}"),
            component => components.push(component),
        }
    }
    if components.is_empty() {
        bail!("workspace target must not be guest root /");
    }
    Ok(format!("/{}", components.join("/")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_cwd_workspace_and_canonicalizes_target() {
        let workspace = WorkspaceDefinition {
            source: "cwd".into(),
            target: "/workspace/".into(),
            mode: WorkspaceMode::ReadOnly,
        };
        workspace.validate().unwrap();
        assert_eq!(
            canonical_workspace_target(&workspace.target).unwrap(),
            "/workspace"
        );
        assert_eq!(canonical_workspace_target("//a/./b").unwrap(), "/a/b");
    }

    #[test]
    fn rejects_unsupported_sources_and_invalid_targets() {
        let valid = WorkspaceDefinition {
            source: "cwd".into(),
            target: "/workspace".into(),
            mode: WorkspaceMode::ReadWrite,
        };
        for source in ["", "home", "CWD", "/tmp"] {
            let mut workspace = valid.clone();
            workspace.source = source.into();
            assert!(workspace.validate().is_err(), "accepted source {source:?}");
        }
        for target in [
            "",
            "workspace",
            "/",
            "/.",
            "/workspace/../etc",
            "/workspace:x",
            "/workspace;x",
            "/workspace,x",
            "/work\0space",
        ] {
            let mut workspace = valid.clone();
            workspace.target = target.into();
            assert!(workspace.validate().is_err(), "accepted target {target:?}");
        }
    }

    #[test]
    fn parses_supported_modes_only() {
        for (mode, expected) in [
            ("ro", WorkspaceMode::ReadOnly),
            ("rw", WorkspaceMode::ReadWrite),
        ] {
            let text = format!("source = \"cwd\"\ntarget = \"/workspace\"\nmode = \"{mode}\"");
            let parsed: WorkspaceDefinition = toml::from_str(&text).unwrap();
            assert_eq!(parsed.mode, expected);
        }
        for mode in ["readonly", "read-write", "w", ""] {
            let text = format!("source = \"cwd\"\ntarget = \"/workspace\"\nmode = \"{mode}\"");
            assert!(
                toml::from_str::<WorkspaceDefinition>(&text).is_err(),
                "accepted mode {mode:?}"
            );
        }
    }
}
