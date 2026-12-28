use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use serde::Deserialize;

use crate::build_plan::BuildPlan;
use crate::config::{BuildConfig, validate_appliance_settings, validate_output_name};
use crate::harness::{canonical_harness_target, resolve_harness_file, validate_harness_source};
use crate::volume::VolumeDefinition;
use crate::workspace::WorkspaceDefinition;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EkibenDefinition {
    pub ekiben: EkibenMetadata,
    pub system: SystemDefinition,
    pub workload: WorkloadDefinition,
    pub resources: ResourcesDefinition,
    #[serde(default)]
    pub workspace: Option<WorkspaceDefinition>,
    #[serde(default)]
    pub volumes: Vec<VolumeDefinition>,
    #[serde(default)]
    pub harness: Option<HarnessDefinition>,
    #[serde(skip)]
    definition_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EkibenMetadata {
    pub name: String,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SystemDefinition {
    pub image: String,
    #[serde(default)]
    pub setup: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessDefinition {
    #[serde(default)]
    pub install: Option<String>,
    #[serde(default)]
    pub files: Vec<HarnessFileDefinition>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessFileDefinition {
    pub source: String,
    pub target: String,
}

impl HarnessDefinition {
    pub fn validate(&self) -> Result<()> {
        if let Some(install) = &self.install
            && install.trim().is_empty()
        {
            bail!("ekiben harness install must not be empty");
        }
        if self.install.is_none() && self.files.is_empty() {
            bail!("ekiben harness must define files or an installation script");
        }
        for file in &self.files {
            file.validate()?;
        }
        Ok(())
    }
}

impl HarnessFileDefinition {
    pub fn validate(&self) -> Result<()> {
        validate_harness_source(&self.source)?;
        canonical_harness_target(&self.target)?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadDefinition {
    pub entrypoint: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourcesDefinition {
    pub cpus: u8,
    pub memory_mib: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BuildOverrides {
    pub image: Option<String>,
    pub entrypoint: Option<String>,
    pub args: Vec<String>,
    pub output: Option<PathBuf>,
    pub cpus: Option<u8>,
    pub memory_mib: Option<u32>,
    pub force: bool,
}

impl EkibenDefinition {
    pub fn parse(input: &str) -> Result<Self> {
        let definition: Self =
            toml::from_str(input).context("failed to parse ekiben definition")?;
        definition.validate()?;
        Ok(definition)
    }

    pub fn from_path(path: &Path) -> Result<Self> {
        let contents = fs::read_to_string(path)
            .with_context(|| format!("failed to read ekiben definition {}", path.display()))?;
        let mut definition = Self::parse(&contents)
            .with_context(|| format!("invalid ekiben definition {}", path.display()))?;
        let base_dir = definition_dir(path)?;
        if let Some(harness) = &definition.harness {
            for file in &harness.files {
                resolve_harness_file(Some(&base_dir), &file.source, &file.target)
                    .with_context(|| format!("invalid ekiben definition {}", path.display()))?;
            }
        }
        definition.definition_dir = Some(base_dir);
        Ok(definition)
    }

    pub fn validate(&self) -> Result<()> {
        validate_output_name(&self.ekiben.name)?;
        if self.ekiben.version.trim().is_empty() {
            bail!("ekiben version must not be empty");
        }
        if self.system.image.trim().is_empty() {
            bail!("ekiben system image must not be empty");
        }
        if let Some(setup) = &self.system.setup
            && setup.trim().is_empty()
        {
            bail!("ekiben system setup must not be empty");
        }
        if let Some(harness) = &self.harness {
            harness.validate()?;
        }
        if self.workload.entrypoint.trim().is_empty() {
            bail!("ekiben workload entrypoint must not be empty");
        }
        validate_appliance_settings(
            self.resources.cpus,
            self.resources.memory_mib,
            Some(&self.ekiben.name),
            self.workspace.as_ref(),
            &self.volumes,
        )
    }

    pub fn default_output(&self) -> PathBuf {
        PathBuf::from(&self.ekiben.name)
    }

    pub fn resolve_build_config(&self, overrides: BuildOverrides) -> Result<BuildConfig> {
        self.validate()?;
        resolve_build_config(Some(self), overrides)
    }
}

pub fn resolve_build_config(
    definition: Option<&EkibenDefinition>,
    overrides: BuildOverrides,
) -> Result<BuildConfig> {
    let (appliance, image, entrypoint, output, cpus, memory_mib, workspace, volumes, build_plan) =
        match definition {
            Some(definition) => {
                definition.validate()?;
                let harness_files = match &definition.harness {
                    Some(harness) => harness
                        .files
                        .iter()
                        .map(|file| {
                            resolve_harness_file(
                                definition.definition_dir.as_deref(),
                                &file.source,
                                &file.target,
                            )
                        })
                        .collect::<Result<Vec<_>>>()?,
                    None => Vec::new(),
                };
                (
                    Some(definition.ekiben.name.clone()),
                    definition.system.image.clone(),
                    definition.workload.entrypoint.clone(),
                    definition.default_output(),
                    definition.resources.cpus,
                    definition.resources.memory_mib,
                    definition.workspace.clone(),
                    definition.volumes.clone(),
                    BuildPlan {
                        system_setup: definition.system.setup.clone(),
                        harness_files,
                        harness_install: definition
                            .harness
                            .as_ref()
                            .and_then(|harness| harness.install.clone()),
                    },
                )
            }
            None => (
                None,
                String::new(),
                String::new(),
                PathBuf::new(),
                DEFAULT_CPUS,
                DEFAULT_MEMORY_MIB,
                None,
                Vec::new(),
                BuildPlan::default(),
            ),
        };

    let config = BuildConfig {
        appliance,
        image: overrides.image.unwrap_or(image),
        entrypoint: overrides.entrypoint.unwrap_or(entrypoint),
        args: overrides.args,
        output: overrides.output.unwrap_or(output),
        cpus: overrides.cpus.unwrap_or(cpus),
        memory_mib: overrides.memory_mib.unwrap_or(memory_mib),
        workspace,
        volumes,
        build_plan,
        force: overrides.force,
    };
    config.validate()?;
    Ok(config)
}

fn definition_dir(path: &Path) -> Result<PathBuf> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    std::path::absolute(parent).with_context(|| {
        format!(
            "failed to resolve definition directory for {}",
            path.display()
        )
    })
}

const DEFAULT_CPUS: u8 = 1;
const DEFAULT_MEMORY_MIB: u32 = 512;

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../examples/Ekiben.toml");
    const SECOND_EXAMPLE: &str = include_str!("../../../examples/alpine-uname/Ekiben.toml");
    const ALPINE_APPLIANCE: &str = include_str!("../../../examples/alpine-shell/Appliance.toml");
    const PYTHON_APPLIANCE: &str = include_str!("../../../examples/python-slim/Appliance.toml");
    const OPENSUSE_APPLIANCE: &str =
        include_str!("../../../examples/opensuse-tumbleweed-dev/Appliance.toml");
    const PI_APPLIANCE: &str = include_str!("../../../examples/pi-coding-agent/Appliance.toml");
    const COMBINED_PROVISIONING: &str = r#"[ekiben]
name = "hello"
version = "0.1.0"

[system]
image = "alpine:latest"
setup = """
#!/bin/sh
apk add --no-cache curl
"""

[harness]
install = """
#!/bin/sh
install-agent
"""

[workload]
entrypoint = "/bin/echo"

[resources]
cpus = 2
memory_mib = 1024
"#;

    fn valid_definition() -> &'static str {
        r#"
[ekiben]
name = "hello"
version = "0.1.0"

[system]
image = "alpine:latest"

[workload]
entrypoint = "/bin/echo"

[resources]
cpus = 2
memory_mib = 1024
"#
    }

    #[test]
    fn parses_examples() {
        let first = EkibenDefinition::parse(EXAMPLE).unwrap();
        assert_eq!(first.ekiben.name, "alpine-shell");
        assert_eq!(first.ekiben.version, "0.1.0");
        assert_eq!(first.system.image, "alpine:latest");
        assert_eq!(first.workload.entrypoint, "/bin/sh");
        assert_eq!(first.resources.cpus, 1);
        assert_eq!(first.resources.memory_mib, 512);

        let second = EkibenDefinition::parse(SECOND_EXAMPLE).unwrap();
        assert_eq!(second.ekiben.name, "alpine-uname");
        assert_eq!(second.workload.entrypoint, "/bin/uname");
        assert_eq!(second.resources.cpus, 2);
        assert_eq!(second.resources.memory_mib, 256);
    }

    #[test]
    fn parses_reference_appliance_examples() {
        let alpine = EkibenDefinition::parse(ALPINE_APPLIANCE).unwrap();
        assert_eq!(alpine.ekiben.name, "alpine-shell");
        assert_eq!(alpine.workload.entrypoint, "/bin/sh");
        assert!(alpine.workspace.is_none());
        assert!(alpine.volumes.is_empty());

        let python = EkibenDefinition::parse(PYTHON_APPLIANCE).unwrap();
        assert_eq!(python.ekiben.name, "python-slim");
        assert_eq!(python.system.image, "python:3.13-slim");
        assert_eq!(python.workload.entrypoint, "/usr/local/bin/python3");

        let opensuse = EkibenDefinition::parse(OPENSUSE_APPLIANCE).unwrap();
        assert_eq!(opensuse.ekiben.name, "opensuse-dev");
        assert_eq!(opensuse.workload.entrypoint, "/bin/bash");

        let pi = EkibenDefinition::parse(PI_APPLIANCE).unwrap();
        assert_eq!(pi.ekiben.name, "pi-coding-agent");
        assert_eq!(pi.workload.entrypoint, "/usr/local/bin/pi");
        let workspace = pi.workspace.unwrap();
        assert_eq!(workspace.source, "cwd");
        assert_eq!(workspace.target, "/workspace");
        assert_eq!(workspace.mode, crate::WorkspaceMode::ReadWrite);
        assert_eq!(pi.volumes.len(), 1);
        assert_eq!(pi.volumes[0].name, "sessions");
        assert_eq!(pi.volumes[0].target, "/root/.pi/agent");
    }

    #[test]
    fn parses_valid_definition() {
        let definition = EkibenDefinition::parse(valid_definition()).unwrap();
        assert_eq!(definition.ekiben.name, "hello");
        assert_eq!(definition.ekiben.version, "0.1.0");
        assert_eq!(definition.system.image, "alpine:latest");
        assert_eq!(definition.workload.entrypoint, "/bin/echo");
        assert_eq!(definition.resources.cpus, 2);
        assert_eq!(definition.resources.memory_mib, 1024);
    }

    #[test]
    fn rejects_unknown_fields() {
        let unknown_top_level = format!("{}\n[extra]\nvalue = 1\n", valid_definition());
        assert!(EkibenDefinition::parse(&unknown_top_level).is_err());

        let unknown_field = valid_definition().replace(
            "version = \"0.1.0\"",
            "version = \"0.1.0\"\nchannel = \"stable\"",
        );
        assert!(EkibenDefinition::parse(&unknown_field).is_err());

        let unknown_system_field = valid_definition().replace(
            "image = \"alpine:latest\"",
            "image = \"alpine:latest\"\narchitecture = \"x86_64\"",
        );
        assert!(EkibenDefinition::parse(&unknown_system_field).is_err());
    }

    #[test]
    fn rejects_missing_required_fields() {
        for field in [
            "name = \"hello\"",
            "version = \"0.1.0\"",
            "image = \"alpine:latest\"",
            "entrypoint = \"/bin/echo\"",
            "cpus = 2",
            "memory_mib = 1024",
        ] {
            let invalid = valid_definition().replacen(field, "", 1);
            assert!(
                EkibenDefinition::parse(&invalid).is_err(),
                "missing field was accepted: {field}"
            );
        }
    }

    #[test]
    fn rejects_empty_required_values() {
        for (field, value) in [
            ("name = \"hello\"", "name = \"   \""),
            ("version = \"0.1.0\"", "version = \"   \""),
            ("image = \"alpine:latest\"", "image = \"   \""),
            ("entrypoint = \"/bin/echo\"", "entrypoint = \"   \""),
        ] {
            let invalid = valid_definition().replacen(field, value, 1);
            assert!(
                EkibenDefinition::parse(&invalid).is_err(),
                "empty value was accepted for: {field}"
            );
        }
    }

    #[test]
    fn rejects_invalid_resources() {
        let zero_cpus = valid_definition().replace("cpus = 2", "cpus = 0");
        assert!(EkibenDefinition::parse(&zero_cpus).is_err());
        let zero_memory = valid_definition().replace("memory_mib = 1024", "memory_mib = 0");
        assert!(EkibenDefinition::parse(&zero_memory).is_err());
    }

    #[test]
    fn rejects_invalid_output_names() {
        for name in [
            "",
            " ",
            "../escape",
            "directory/name",
            "back\\slash",
            ".hidden",
            "name with space",
            "-option",
        ] {
            let invalid = valid_definition().replacen(
                "name = \"hello\"",
                &format!("name = \"{}\"", name.replace('\\', "\\\\")),
                1,
            );
            assert!(
                EkibenDefinition::parse(&invalid).is_err(),
                "invalid output name was accepted: {name:?}"
            );
        }
    }

    #[test]
    fn resolves_overrides_over_definition() {
        let definition = EkibenDefinition::parse(valid_definition()).unwrap();
        let config = definition
            .resolve_build_config(BuildOverrides {
                image: Some("busybox:latest".into()),
                entrypoint: Some("/bin/sh".into()),
                args: vec!["-c".into(), "true".into()],
                output: Some(PathBuf::from("custom/output")),
                cpus: Some(4),
                memory_mib: Some(2048),
                force: true,
            })
            .unwrap();
        assert_eq!(config.image, "busybox:latest");
        assert_eq!(config.entrypoint, "/bin/sh");
        assert_eq!(config.args, ["-c", "true"]);
        assert_eq!(config.output, PathBuf::from("custom/output"));
        assert_eq!(config.cpus, 4);
        assert_eq!(config.memory_mib, 2048);
        assert!(config.build_plan.is_empty());
        assert!(config.force);
    }

    #[test]
    fn uses_definition_values_without_overrides() {
        let definition = EkibenDefinition::parse(valid_definition()).unwrap();
        let config = definition
            .resolve_build_config(BuildOverrides::default())
            .unwrap();
        assert_eq!(config.image, "alpine:latest");
        assert_eq!(config.entrypoint, "/bin/echo");
        assert!(config.args.is_empty());
        assert_eq!(config.output, PathBuf::from("hello"));
        assert_eq!(config.cpus, 2);
        assert_eq!(config.memory_mib, 1024);
        assert!(config.build_plan.is_empty());
        assert!(!config.force);
    }

    #[test]
    fn resolves_cli_only_config_with_defaults() {
        let config = resolve_build_config(
            None,
            BuildOverrides {
                image: Some("alpine:latest".into()),
                entrypoint: Some("/bin/sh".into()),
                output: Some(PathBuf::from("shell")),
                ..BuildOverrides::default()
            },
        )
        .unwrap();
        assert_eq!(config.image, "alpine:latest");
        assert_eq!(config.entrypoint, "/bin/sh");
        assert_eq!(config.output, PathBuf::from("shell"));
        assert_eq!(config.cpus, 1);
        assert_eq!(config.memory_mib, 512);
        assert!(config.build_plan.is_empty());
    }

    #[test]
    fn resolves_combined_provisioning_into_build_plan() {
        let definition = EkibenDefinition::parse(COMBINED_PROVISIONING).unwrap();
        let config = definition
            .resolve_build_config(BuildOverrides::default())
            .unwrap();
        assert_eq!(
            config.build_plan.system_setup.as_deref(),
            Some("#!/bin/sh\napk add --no-cache curl\n")
        );
        assert_eq!(
            config.build_plan.harness_install.as_deref(),
            Some("#!/bin/sh\ninstall-agent\n")
        );
        assert!(!config.build_plan.is_empty());
    }

    #[test]
    fn cli_overrides_preserve_provisioning_plan() {
        let definition = EkibenDefinition::parse(COMBINED_PROVISIONING).unwrap();
        let config = definition
            .resolve_build_config(BuildOverrides {
                image: Some("busybox:latest".into()),
                entrypoint: Some("/bin/sh".into()),
                args: vec!["-c".into(), "true".into()],
                output: Some(PathBuf::from("custom")),
                cpus: Some(4),
                memory_mib: Some(2048),
                force: true,
            })
            .unwrap();
        assert_eq!(config.image, "busybox:latest");
        assert_eq!(config.entrypoint, "/bin/sh");
        assert_eq!(config.args, ["-c", "true"]);
        assert_eq!(config.output, PathBuf::from("custom"));
        assert_eq!(config.cpus, 4);
        assert_eq!(config.memory_mib, 2048);
        assert!(config.force);
        assert_eq!(
            config.build_plan.system_setup.as_deref(),
            Some("#!/bin/sh\napk add --no-cache curl\n")
        );
        assert_eq!(
            config.build_plan.harness_install.as_deref(),
            Some("#!/bin/sh\ninstall-agent\n")
        );
    }

    #[test]
    fn validates_resolved_config() {
        let definition = EkibenDefinition::parse(valid_definition()).unwrap();
        assert!(
            definition
                .resolve_build_config(BuildOverrides {
                    cpus: Some(0),
                    ..BuildOverrides::default()
                })
                .is_err()
        );
        assert!(
            resolve_build_config(
                None,
                BuildOverrides {
                    image: Some("alpine:latest".into()),
                    entrypoint: Some(" ".into()),
                    output: Some(PathBuf::from("shell")),
                    ..BuildOverrides::default()
                },
            )
            .is_err()
        );
    }
    #[test]
    fn parses_repeated_volume_sections() {
        let with_volumes = format!(
            "{}\n[[volumes]]\nname = \"data\"\ntarget = \"/var/lib/data\"\n\n[[volumes]]\nname = \"cache\"\ntarget = \"/cache\"\n",
            valid_definition()
        );
        let definition = EkibenDefinition::parse(&with_volumes).unwrap();
        assert_eq!(
            definition.volumes,
            vec![
                VolumeDefinition {
                    name: "data".into(),
                    target: "/var/lib/data".into(),
                },
                VolumeDefinition {
                    name: "cache".into(),
                    target: "/cache".into(),
                },
            ]
        );
    }

    #[test]
    fn rejects_invalid_volume_sections() {
        let base = format!(
            "{}\n[[volumes]]\nname = \"data\"\ntarget = \"/data\"\n",
            valid_definition()
        );
        let invalid = [
            base.replace("name = \"data\"", "name = \"../data\""),
            base.replace("name = \"data\"", "name = \"-data\""),
            base.replace("name = \"data\"", "name = \"data\"\nextra = true"),
            base.replace("target = \"/data\"", "target = \"data\""),
            base.replace("target = \"/data\"", "target = \"/\""),
            base.replace("target = \"/data\"", "target = \"/data/../etc\""),
            base.replace("target = \"/data\"", "target = \"/data:bad\""),
            format!(
                "{}{}\n",
                base, "[[volumes]]\nname = \"data\"\ntarget = \"/other\""
            ),
            format!(
                "{}{}\n",
                base, "[[volumes]]\nname = \"other\"\ntarget = \"/data/\""
            ),
        ];
        for invalid in invalid {
            assert!(
                EkibenDefinition::parse(&invalid).is_err(),
                "accepted invalid volume manifest:\n{invalid}"
            );
        }
        let workspace_collision = format!(
            "{}{}{}",
            valid_definition(),
            "\n[workspace]\nsource = \"cwd\"\ntarget = \"/workspace\"\nmode = \"rw\"\n",
            "[[volumes]]\nname = \"data\"\ntarget = \"/workspace/\"\n"
        );
        assert!(EkibenDefinition::parse(&workspace_collision).is_err());
    }

    #[test]
    fn parses_workspace_section() {
        let with_workspace = format!(
            "{}\n[workspace]\nsource = \"cwd\"\ntarget = \"/workspace\"\nmode = \"ro\"\n",
            valid_definition()
        );
        let definition = EkibenDefinition::parse(&with_workspace).unwrap();
        let workspace = definition.workspace.unwrap();
        assert_eq!(workspace.source, "cwd");
        assert_eq!(workspace.target, "/workspace");
        assert_eq!(workspace.mode, crate::WorkspaceMode::ReadOnly);
    }

    #[test]
    fn rejects_invalid_workspace_sections() {
        let base = format!(
            "{}\n[workspace]\nsource = \"cwd\"\ntarget = \"/workspace\"\nmode = \"rw\"\n",
            valid_definition()
        );
        for invalid in [
            base.replace("source = \"cwd\"", "source = \"home\""),
            base.replace("target = \"/workspace\"", "target = \"workspace\""),
            base.replace("target = \"/workspace\"", "target = \"/\""),
            base.replace("target = \"/workspace\"", "target = \"/workspace/../etc\""),
            base.replace("mode = \"rw\"", "mode = \"readonly\""),
            base.replace("mode = \"rw\"", "mode = \"rw\"\nextra = true"),
        ] {
            assert!(
                EkibenDefinition::parse(&invalid).is_err(),
                "accepted invalid workspace manifest:\n{invalid}"
            );
        }
    }

    #[test]
    fn existing_definitions_have_no_provisioning() {
        let definition = EkibenDefinition::parse(valid_definition()).unwrap();
        assert!(definition.system.setup.is_none());
        assert!(definition.harness.is_none());
    }

    #[test]
    fn parses_system_setup_with_multiline_string() {
        let input = valid_definition().replace(
            "image = \"alpine:latest\"",
            r#"image = "alpine:latest"
setup = """
#!/bin/sh
apk add --no-cache git
""""#,
        );
        let definition = EkibenDefinition::parse(&input).unwrap();
        assert_eq!(
            definition.system.setup.as_deref(),
            Some("#!/bin/sh\napk add --no-cache git\n")
        );
        assert!(definition.harness.is_none());
    }

    #[test]
    fn parses_harness_install_with_multiline_string() {
        let input = format!(
            "{}\n{}",
            valid_definition(),
            r#"[harness]
install = """
#!/bin/sh
curl -fsSL https://example.com/install.sh | sh
"""
"#
        );
        let definition = EkibenDefinition::parse(&input).unwrap();
        assert!(definition.system.setup.is_none());
        let harness = definition.harness.unwrap();
        assert_eq!(
            harness.install.as_deref(),
            Some("#!/bin/sh\ncurl -fsSL https://example.com/install.sh | sh\n")
        );
    }

    #[test]
    fn parses_combined_system_and_harness_provisioning() {
        let definition = EkibenDefinition::parse(COMBINED_PROVISIONING).unwrap();
        assert_eq!(
            definition.system.setup.as_deref(),
            Some("#!/bin/sh\napk add --no-cache curl\n")
        );
        assert_eq!(
            definition
                .harness
                .as_ref()
                .and_then(|h| h.install.as_deref()),
            Some("#!/bin/sh\ninstall-agent\n")
        );
    }

    #[test]
    fn rejects_empty_provisioning_scripts() {
        for script in ["", "   ", " \\t\\n "] {
            let setup = format!(
                "{}\\nsetup = {}\\n",
                valid_definition(),
                toml::Value::String(script.to_string())
            );
            assert!(
                EkibenDefinition::parse(&setup).is_err(),
                "empty setup was accepted: {script:?}"
            );

            let install = format!(
                "{}\\n[harness]\\ninstall = {}\\n",
                valid_definition(),
                toml::Value::String(script.to_string())
            );
            assert!(
                EkibenDefinition::parse(&install).is_err(),
                "empty install was accepted: {script:?}"
            );
        }
    }

    #[test]
    fn rejects_invalid_provisioning_definitions() {
        let missing_install = format!("{}\n[harness]\n", valid_definition());
        assert!(EkibenDefinition::parse(&missing_install).is_err());

        let unknown_harness_field = format!(
            "{}\n[harness]\ninstall = \"install-agent\"\nversion = \"1\"\n",
            valid_definition()
        );
        assert!(EkibenDefinition::parse(&unknown_harness_field).is_err());

        let unknown_system_field = valid_definition().replace(
            "image = \"alpine:latest\"",
            "image = \"alpine:latest\"\nsetup_file = \"setup.sh\"",
        );
        assert!(EkibenDefinition::parse(&unknown_system_field).is_err());
    }
    #[test]
    fn parses_repeated_harness_files() {
        let input = format!(
            "{}\n{}",
            valid_definition(),
            r#"[harness]
install = "install-agent"

[[harness.files]]
source = "harness/bin/tool"
target = "/usr/local/bin/tool"

[[harness.files]]
source = "harness/data"
target = "/opt/harness/data/"
"#
        );
        let definition = EkibenDefinition::parse(&input).unwrap();
        let harness = definition.harness.unwrap();
        assert_eq!(harness.install.as_deref(), Some("install-agent"));
        assert_eq!(
            harness.files,
            vec![
                HarnessFileDefinition {
                    source: "harness/bin/tool".into(),
                    target: "/usr/local/bin/tool".into(),
                },
                HarnessFileDefinition {
                    source: "harness/data".into(),
                    target: "/opt/harness/data/".into(),
                },
            ]
        );
    }

    #[test]
    fn parses_harness_with_files_only() {
        let input = format!(
            "{}\n{}",
            valid_definition(),
            r#"[[harness.files]]
source = "harness/tool"
target = "/usr/local/bin/tool"
"#
        );
        let definition = EkibenDefinition::parse(&input).unwrap();
        let harness = definition.harness.unwrap();
        assert!(harness.install.is_none());
        assert_eq!(harness.files.len(), 1);
    }

    #[test]
    fn rejects_empty_or_invalid_harness_definitions() {
        for invalid in [
            format!("{}\n[harness]\n", valid_definition()),
            format!("{}\n[harness]\nfiles = []\n", valid_definition()),
            format!(
                "{}\n[[harness.files]]\nsource = \"\"\ntarget = \"/opt/x\"\n",
                valid_definition()
            ),
            format!(
                "{}\n[[harness.files]]\nsource = \"..\"\ntarget = \"/opt/x\"\n",
                valid_definition()
            ),
            format!(
                "{}\n[[harness.files]]\nsource = \"harness/x\"\ntarget = \"opt/x\"\n",
                valid_definition()
            ),
            format!(
                "{}\n[[harness.files]]\nsource = \"harness/x\"\ntarget = \"/opt/../x\"\n",
                valid_definition()
            ),
            format!(
                "{}\n[[harness.files]]\nsource = \"harness/x\"\ntarget = \"/\"\n",
                valid_definition()
            ),
            format!(
                "{}\n[[harness.files]]\n target = \"/opt/x\"\n",
                valid_definition()
            ),
            format!(
                "{}\n[[harness.files]]\nsource = \"harness/x\"\n",
                valid_definition()
            ),
            format!(
                "{}\n[[harness.files]]\nsource = \"harness/x\"\ntarget = \"/opt/x\"\nextra = true\n",
                valid_definition()
            ),
        ] {
            assert!(
                EkibenDefinition::parse(&invalid).is_err(),
                "accepted invalid harness definition:\n{invalid}"
            );
        }
    }

    #[test]
    fn resolves_relative_harness_sources_against_definition_directory() {
        let root =
            std::env::temp_dir().join(format!("ekiben-definition-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("harness").join("bin")).unwrap();
        fs::write(root.join("harness").join("bin").join("tool"), b"tool").unwrap();
        let manifest = root.join("Ekiben.toml");
        fs::write(
            &manifest,
            format!(
                "{}\n{}",
                valid_definition(),
                r#"[[harness.files]]
source = "harness/bin/tool"
target = "/usr/local/bin/tool"
"#
            ),
        )
        .unwrap();

        let definition = EkibenDefinition::from_path(&manifest).unwrap();
        let config = definition
            .resolve_build_config(BuildOverrides::default())
            .unwrap();
        assert_eq!(config.build_plan.harness_files.len(), 1);
        assert_eq!(
            config.build_plan.harness_files[0].source,
            root.join("harness").join("bin").join("tool")
        );
        assert_eq!(
            config.build_plan.harness_files[0].target,
            "/usr/local/bin/tool"
        );

        fs::remove_file(root.join("harness").join("bin").join("tool")).unwrap();
        assert!(EkibenDefinition::from_path(&manifest).is_err());

        fs::remove_dir_all(root).unwrap();
    }
}
