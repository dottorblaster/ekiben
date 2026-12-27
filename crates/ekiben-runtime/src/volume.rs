use std::collections::HashSet;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::workspace::canonical_workspace_target;

const MAX_VOLUME_NAME_BYTES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeDefinition {
    pub name: String,
    pub target: String,
}

impl VolumeDefinition {
    pub fn validate(&self) -> Result<()> {
        validate_volume_name(&self.name)?;
        canonical_volume_target(&self.target)?;
        Ok(())
    }

    pub(crate) fn resolve(&self) -> Result<VolumeConfig> {
        self.validate()?;
        Ok(VolumeConfig {
            name: self.name.clone(),
            target: canonical_volume_target(&self.target)?,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeConfig {
    pub name: String,
    pub target: String,
}

impl VolumeConfig {
    pub fn new(name: impl Into<String>, target: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            target: target.into(),
        }
    }
}

pub(crate) fn validate_volume_name(name: &str) -> Result<()> {
    if name.is_empty() {
        bail!("volume name must not be empty");
    }
    if name.len() > MAX_VOLUME_NAME_BYTES {
        bail!("volume name is too long");
    }
    let mut characters = name.chars();
    if !characters
        .next()
        .is_some_and(|character| character.is_ascii_alphanumeric())
    {
        bail!("volume name must start with an ASCII letter or digit: {name}");
    }
    if !characters
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_'))
    {
        bail!(
            "volume name must contain only ASCII letters, digits, dots, hyphens, and underscores: {name}"
        );
    }
    Ok(())
}

pub(crate) fn canonical_volume_target(target: &str) -> Result<String> {
    if target.is_empty() {
        bail!("volume target must not be empty");
    }
    if target.contains('\0') {
        bail!("volume target must not contain NUL");
    }
    if !target.starts_with('/') {
        bail!("volume target must be an absolute guest path: {target}");
    }
    if target.contains(':') || target.contains(';') || target.contains(',') {
        bail!("volume target must not contain ':', ';', or ',': {target}");
    }

    let mut components = Vec::new();
    for component in target.split('/') {
        match component {
            "" | "." => continue,
            ".." => bail!("volume target must not contain '..': {target}"),
            component => components.push(component),
        }
    }
    if components.is_empty() {
        bail!("volume target must not be guest root /");
    }
    Ok(format!("/{}", components.join("/")))
}

pub(crate) fn validate_volumes<'a>(
    volumes: impl IntoIterator<Item = (&'a str, &'a str)>,
    workspace_target: Option<&str>,
) -> Result<()> {
    let workspace_target = workspace_target
        .map(canonical_workspace_target)
        .transpose()?;
    let mut names = HashSet::new();
    let mut targets = HashSet::new();

    for (name, target) in volumes {
        validate_volume_name(name)?;
        let target = canonical_volume_target(target)?;
        if !names.insert(name.to_owned()) {
            bail!("duplicate volume name: {name}");
        }
        if !targets.insert(target.clone()) {
            bail!("multiple volumes cannot use the same guest target: {target}");
        }
        if workspace_target.as_deref() == Some(target.as_str()) {
            bail!("volume target {target} collides with workspace target");
        }
    }
    Ok(())
}

pub(crate) fn native_volume_name(appliance: &str, volume: &str) -> String {
    let namespace = hex::encode(Sha256::digest(appliance.as_bytes()));
    format!("ekiben-{namespace}-{volume}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_canonicalizes_volume_targets() {
        assert_eq!(
            canonical_volume_target("/var/lib//app/./data/").unwrap(),
            "/var/lib/app/data"
        );
        for target in [
            "",
            "data",
            "/",
            "/.",
            "/data/../etc",
            "/data:bad",
            "/data;bad",
            "/data,bad",
            "/data\0bad",
        ] {
            assert!(
                canonical_volume_target(target).is_err(),
                "accepted target {target:?}"
            );
        }
    }

    #[test]
    fn validates_volume_names() {
        for name in ["data", "my-data", "my_data", "my.data", "A1"] {
            validate_volume_name(name).unwrap();
        }
        for name in [
            "",
            "-data",
            ".data",
            "data/path",
            "data path",
            "data:path",
            "d\u{e8}ta",
            &"a".repeat(MAX_VOLUME_NAME_BYTES + 1),
        ] {
            assert!(
                validate_volume_name(name).is_err(),
                "accepted name {name:?}"
            );
        }
    }

    #[test]
    fn rejects_duplicate_names_targets_and_workspace_collisions() {
        assert!(validate_volumes([("a", "/a"), ("b", "/b")], Some("/workspace")).is_ok());
        assert!(validate_volumes([("a", "/a"), ("a", "/b")], None).is_err());
        assert!(validate_volumes([("a", "/a"), ("b", "/a/")], None).is_err());
        assert!(validate_volumes([("a", "/workspace")], Some("/workspace/")).is_err());
        assert!(validate_volumes([("a", "/a"), ("b", "/a/./")], None).is_err());
    }

    #[test]
    fn namespaces_native_volume_names_by_stable_appliance_identity() {
        let first = native_volume_name("app-one", "data");
        assert_eq!(first, native_volume_name("app-one", "data"));
        assert_ne!(first, native_volume_name("app-two", "data"));
        assert_ne!(first, native_volume_name("app-one", "other"));
        assert_ne!(
            native_volume_name("app-a", "b-c"),
            native_volume_name("app-a-b", "c")
        );
        validate_volume_name(&first).unwrap();
    }
}
