use std::path::PathBuf;

use anyhow::{Context as _, Result, bail};

use crate::build_plan::BuildPlan;
use crate::volume::{VolumeDefinition, validate_volumes};
use crate::workspace::{WorkspaceDefinition, canonical_workspace_target};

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
