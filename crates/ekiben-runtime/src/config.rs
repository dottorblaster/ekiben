use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};

use crate::harness::HarnessFile;
use crate::volume::{VolumeDefinition, validate_volumes};
use crate::workspace::{WorkspaceDefinition, canonical_workspace_target};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BuildPlan {
    pub system_setup: Option<String>,
    pub harness_files: Vec<HarnessFile>,
    pub harness_install: Option<String>,
}

impl BuildPlan {
    pub fn is_empty(&self) -> bool {
        self.system_setup.is_none()
            && self.harness_files.is_empty()
            && self.harness_install.is_none()
    }

    pub(crate) fn requires_guest_network(&self) -> bool {
        self.system_setup.is_some() || self.harness_install.is_some()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildConfig {
    pub appliance: Option<String>,
    pub image: String,
    pub entrypoint: String,
    pub args: Vec<String>,
    pub output: PathBuf,
    pub cpus: u8,
    pub memory_mib: u32,
    pub workspace: Option<WorkspaceDefinition>,
    pub volumes: Vec<VolumeDefinition>,
    pub build_plan: BuildPlan,
    pub force: bool,
}

impl BuildConfig {
    pub fn validate(&self) -> Result<()> {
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

pub(crate) fn validate_appliance_settings(
    cpus: u8,
    memory_mib: u32,
    appliance: Option<&str>,
    workspace: Option<&WorkspaceDefinition>,
    volumes: &[VolumeDefinition],
) -> Result<()> {
    let workspace_target = match workspace {
        Some(workspace) => {
            workspace.validate()?;
            Some(canonical_workspace_target(&workspace.target)?)
        }
        None => None,
    };
    validate_volumes(
        volumes
            .iter()
            .map(|volume| (volume.name.as_str(), volume.target.as_str())),
        workspace_target.as_deref(),
    )?;
    if !volumes.is_empty() || appliance.is_some() {
        let appliance =
            appliance.context("appliance identity is required when volumes are configured")?;
        validate_output_name(appliance)?;
    }
    validate_resources(cpus, memory_mib)
}

pub(crate) fn validate_resources(cpus: u8, memory_mib: u32) -> Result<()> {
    if cpus == 0 {
        bail!("runtime cpus must be greater than zero");
    }
    if memory_mib == 0 {
        bail!("runtime memory_mib must be greater than zero");
    }
    Ok(())
}

pub(crate) fn validate_output_name(name: &str) -> Result<()> {
    if name.trim().is_empty() {
        bail!("ekiben name must not be empty");
    }
    if name != name.trim() {
        bail!("ekiben name must not have leading or trailing whitespace");
    }
    if name.len() > 255 {
        bail!("ekiben name is too long");
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphanumeric() => {}
        _ => bail!("ekiben name must start with an ASCII letter or digit"),
    }
    if !chars
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.'))
    {
        bail!("ekiben name is not a valid output name: {name}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_plan_is_empty() {
        assert_eq!(BuildPlan::default(), BuildPlan::default());
        assert!(BuildPlan::default().is_empty());
        assert!(!BuildPlan::default().requires_guest_network());
    }

    #[test]
    fn detects_non_empty_plans() {
        let system_only = BuildPlan {
            system_setup: Some("setup".into()),
            ..BuildPlan::default()
        };
        assert!(!system_only.is_empty());
        assert!(system_only.requires_guest_network());

        let files_only = BuildPlan {
            harness_files: vec![HarnessFile {
                source: "/tmp/harness".into(),
                target: "/opt/harness".into(),
            }],
            ..BuildPlan::default()
        };
        assert!(!files_only.is_empty());
        assert!(!files_only.requires_guest_network());

        let harness_only = BuildPlan {
            harness_install: Some("install".into()),
            ..BuildPlan::default()
        };
        assert!(!harness_only.is_empty());
        assert!(harness_only.requires_guest_network());

        let combined = BuildPlan {
            system_setup: Some("setup".into()),
            harness_files: vec![HarnessFile {
                source: "/tmp/harness".into(),
                target: "/opt/harness".into(),
            }],
            harness_install: Some("install".into()),
        };
        assert!(!combined.is_empty());
        assert!(combined.requires_guest_network());
    }
}
