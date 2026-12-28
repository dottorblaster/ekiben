use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessFile {
    pub source: PathBuf,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HarnessEntry {
    Directory {
        target: String,
        mode: u32,
    },
    File {
        source: PathBuf,
        target: String,
        mode: u32,
    },
}

pub(crate) fn validate_harness_source(source: &str) -> Result<()> {
    if source.trim().is_empty() {
        bail!("harness file source must not be empty");
    }
    if source.contains('\0') {
        bail!("harness file source must not contain NUL");
    }
    if Path::new(source)
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        bail!("harness file source must not contain '..': {source}");
    }
    Ok(())
}

pub(crate) fn canonical_harness_target(target: &str) -> Result<String> {
    if target.is_empty() {
        bail!("harness file target must not be empty");
    }
    if target.contains('\0') {
        bail!("harness file target must not contain NUL");
    }
    if !target.starts_with('/') {
        bail!("harness file target must be an absolute guest path: {target}");
    }

    let mut components = Vec::new();
    for component in target.split('/') {
        match component {
            "" | "." => continue,
            ".." => bail!("harness file target must not contain '..': {target}"),
            component => components.push(component),
        }
    }
    if components.is_empty() {
        bail!("harness file target must not be guest root /");
    }
    Ok(format!("/{}", components.join("/")))
}

pub(crate) fn resolve_harness_file(
    base_dir: Option<&Path>,
    source: &str,
    target: &str,
) -> Result<HarnessFile> {
    validate_harness_source(source)?;
    let target = canonical_harness_target(target)?;
    let source_path = Path::new(source);
    let source = if source_path.is_relative() {
        let base = match base_dir {
            Some(base) => base.to_path_buf(),
            None => std::env::current_dir()
                .context("failed to resolve current directory for harness file source")?,
        };
        base.join(source_path)
    } else {
        source_path.to_path_buf()
    };
    let file = HarnessFile { source, target };
    collect_harness_entries(&file)?;
    Ok(file)
}

pub(crate) fn collect_harness_entries(file: &HarnessFile) -> Result<Vec<HarnessEntry>> {
    let metadata = fs::symlink_metadata(&file.source)
        .with_context(|| format!("failed to inspect harness file {}", file.source.display()))?;
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        bail!(
            "harness file source must not be a symbolic link: {}",
            file.source.display()
        );
    }
    let mode = metadata.permissions().mode() & 0o777;
    if file_type.is_file() {
        return Ok(vec![HarnessEntry::File {
            source: file.source.clone(),
            target: file.target.clone(),
            mode,
        }]);
    }
    if !file_type.is_dir() {
        bail!("unsupported harness file type: {}", file.source.display());
    }

    let mut entries = Vec::new();
    collect_directory(&file.source, &file.target, mode, &mut entries)?;
    Ok(entries)
}

fn collect_directory(
    source: &Path,
    target: &str,
    mode: u32,
    entries: &mut Vec<HarnessEntry>,
) -> Result<()> {
    entries.push(HarnessEntry::Directory {
        target: target.to_owned(),
        mode,
    });

    let mut children = fs::read_dir(source)
        .with_context(|| format!("failed to read harness directory {}", source.display()))?
        .collect::<std::io::Result<Vec<_>>>()
        .with_context(|| format!("failed to read harness directory {}", source.display()))?;
    children.sort_by_key(|entry| entry.file_name());

    for child in children {
        let name = child.file_name();
        if name == ".git" {
            continue;
        }
        let child_source = child.path();
        let metadata = fs::symlink_metadata(&child_source).with_context(|| {
            format!("failed to inspect harness path {}", child_source.display())
        })?;
        let file_type = metadata.file_type();
        if file_type.is_symlink() {
            bail!(
                "harness directory contains a symbolic link: {}",
                child_source.display()
            );
        }
        let name = name.to_str().ok_or_else(|| {
            anyhow::anyhow!(
                "harness path has a non-UTF-8 file name: {}",
                child_source.display()
            )
        })?;
        let child_target = format!("{target}/{name}");
        let mode = metadata.permissions().mode() & 0o777;
        if file_type.is_dir() {
            collect_directory(&child_source, &child_target, mode, entries)?;
        } else if file_type.is_file() {
            entries.push(HarnessEntry::File {
                source: child_source,
                target: child_target,
                mode,
            });
        } else {
            bail!("unsupported harness file type: {}", child_source.display());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("ekiben-harness-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn write_file(path: &Path, contents: &[u8], mode: u32) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn canonicalizes_and_rejects_unsafe_targets() {
        assert_eq!(
            canonical_harness_target("/opt//harness/./bin/").unwrap(),
            "/opt/harness/bin"
        );
        for target in ["", "opt/harness", "/", "/.", "/opt/../etc", "/opt/\0bad"] {
            assert!(
                canonical_harness_target(target).is_err(),
                "accepted target {target:?}"
            );
        }
    }

    #[test]
    fn rejects_invalid_sources() {
        for source in ["", "   ", "a/../b", "../outside", "/opt/../etc", "a\0b"] {
            assert!(
                validate_harness_source(source).is_err(),
                "accepted source {source:?}"
            );
        }
        assert!(validate_harness_source("harness/bin/tool").is_ok());
        assert!(validate_harness_source("/opt/harness").is_ok());
    }

    #[test]
    fn collects_files_directories_and_skips_git() {
        let root = temp_root("collect");
        let source = root.join("harness");
        write_file(&source.join("bin").join("tool"), b"#!/bin/sh\n", 0o755);
        write_file(
            &source.join("data").join("nested").join("a.txt"),
            b"a",
            0o640,
        );
        write_file(&source.join(".git").join("config"), b"secret", 0o600);
        write_file(
            &source.join("data").join(".git").join("HEAD"),
            b"ref",
            0o644,
        );

        let file = HarnessFile {
            source,
            target: "/opt/harness".into(),
        };
        let entries = collect_harness_entries(&file).unwrap();

        let paths: Vec<_> = entries
            .iter()
            .map(|entry| match entry {
                HarnessEntry::Directory { target, .. } => target.clone(),
                HarnessEntry::File { target, .. } => target.clone(),
            })
            .collect();
        assert_eq!(
            paths,
            [
                "/opt/harness",
                "/opt/harness/bin",
                "/opt/harness/bin/tool",
                "/opt/harness/data",
                "/opt/harness/data/nested",
                "/opt/harness/data/nested/a.txt",
            ]
        );
        let modes: Vec<_> = entries
            .iter()
            .filter_map(|entry| match entry {
                HarnessEntry::File { target, mode, .. } => Some((target.as_str(), *mode)),
                HarnessEntry::Directory { .. } => None,
            })
            .collect();
        assert_eq!(
            modes,
            [
                ("/opt/harness/bin/tool", 0o755),
                ("/opt/harness/data/nested/a.txt", 0o640),
            ]
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_symlinks_and_special_files() {
        let root = temp_root("special");
        let source = root.join("harness");
        fs::create_dir_all(&source).unwrap();
        let outside = root.join("outside");
        write_file(&outside, b"secret", 0o600);
        std::os::unix::fs::symlink(&outside, source.join("escape")).unwrap();
        let file = HarnessFile {
            source: source.clone(),
            target: "/opt/harness".into(),
        };
        assert!(collect_harness_entries(&file).is_err());

        std::fs::remove_file(source.join("escape")).unwrap();
        let socket = std::os::unix::net::UnixListener::bind(source.join("socket")).unwrap();
        let file = HarnessFile {
            source,
            target: "/opt/harness".into(),
        };
        assert!(collect_harness_entries(&file).is_err());
        drop(socket);

        let link_root = root.join("link");
        std::os::unix::fs::symlink(&root, &link_root).unwrap();
        let file = HarnessFile {
            source: link_root,
            target: "/opt/link".into(),
        };
        assert!(collect_harness_entries(&file).is_err());

        fs::remove_dir_all(root).unwrap();
    }
}
