use std::collections::HashSet;
use std::fs;
use std::future::Future;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessFile {
    pub source: PathBuf,
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HarnessCopyOp {
    EnsureDir { path: String },
    CopyFile { source: PathBuf, target: String },
    SetMode { path: String, mode: u32 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HarnessEntry {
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

fn collect_harness_entries(file: &HarnessFile) -> Result<Vec<HarnessEntry>> {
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
    collect_directory(
        &file.source,
        &file.target,
        metadata.permissions().mode() & 0o777,
        &mut entries,
    )?;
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

pub(crate) fn harness_copy_operations(files: &[HarnessFile]) -> Result<Vec<HarnessCopyOp>> {
    let mut operations = Vec::new();
    let mut ensured = HashSet::new();
    let mut directory_modes = Vec::new();

    for file in files {
        for entry in collect_harness_entries(file)? {
            match entry {
                HarnessEntry::Directory { target, mode } => {
                    ensure_dir_operation(&target, &mut ensured, &mut operations);
                    directory_modes.push((target, mode));
                }
                HarnessEntry::File {
                    source,
                    target,
                    mode,
                } => {
                    if let Some(parent) = guest_parent(&target) {
                        ensure_dir_operation(parent, &mut ensured, &mut operations);
                    }
                    operations.push(HarnessCopyOp::CopyFile {
                        source,
                        target: target.clone(),
                    });
                    operations.push(HarnessCopyOp::SetMode { path: target, mode });
                }
            }
        }
    }

    for (path, mode) in directory_modes.into_iter().rev() {
        operations.push(HarnessCopyOp::SetMode { path, mode });
    }
    Ok(operations)
}

fn ensure_dir_operation(
    path: &str,
    ensured: &mut HashSet<String>,
    operations: &mut Vec<HarnessCopyOp>,
) {
    if path == "/" || !ensured.insert(path.to_owned()) {
        return;
    }
    operations.push(HarnessCopyOp::EnsureDir {
        path: path.to_owned(),
    });
}

fn guest_parent(path: &str) -> Option<&str> {
    let index = path.rfind('/')?;
    if index == 0 {
        None
    } else {
        Some(&path[..index])
    }
}

pub(crate) fn describe_copy_op(operation: &HarnessCopyOp) -> String {
    match operation {
        HarnessCopyOp::EnsureDir { path } => format!("create guest directory {path}"),
        HarnessCopyOp::CopyFile { source, target } => {
            format!("copy {} to {target}", source.display())
        }
        HarnessCopyOp::SetMode { path, mode } => {
            format!("set mode {mode:o} on {path}")
        }
    }
}

pub(crate) async fn execute_copy_operations<F, Fut>(
    operations: Vec<HarnessCopyOp>,
    mut apply: F,
) -> Result<()>
where
    F: FnMut(HarnessCopyOp) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    for operation in operations {
        let description = describe_copy_op(&operation);
        apply(operation)
            .await
            .with_context(|| format!("failed to copy harness files: {description}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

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
        let operations = harness_copy_operations(&[file]).unwrap();

        let copied: Vec<_> = operations
            .iter()
            .filter_map(|operation| match operation {
                HarnessCopyOp::CopyFile { source, target } => Some((
                    source.file_name().unwrap().to_str().unwrap(),
                    target.clone(),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            copied,
            vec![
                ("tool", "/opt/harness/bin/tool".to_owned()),
                ("a.txt", "/opt/harness/data/nested/a.txt".to_owned()),
            ]
        );
        assert!(operations.iter().any(|operation| matches!(
            operation,
            HarnessCopyOp::EnsureDir { path } if path == "/opt/harness/data/nested"
        )));
        let file_mode = operations.iter().find_map(|operation| match operation {
            HarnessCopyOp::SetMode { path, mode } if path == "/opt/harness/bin/tool" => Some(*mode),
            _ => None,
        });
        assert_eq!(file_mode, Some(0o755));
        let directory_mode = operations.iter().find_map(|operation| match operation {
            HarnessCopyOp::SetMode { path, mode } if path == "/opt/harness/data" => Some(*mode),
            _ => None,
        });
        assert_eq!(directory_mode, Some(0o755 & 0o777));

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
        assert!(harness_copy_operations(&[file]).is_err());

        std::fs::remove_file(source.join("escape")).unwrap();
        let socket = std::os::unix::net::UnixListener::bind(source.join("socket")).unwrap();
        let file = HarnessFile {
            source,
            target: "/opt/harness".into(),
        };
        assert!(harness_copy_operations(&[file]).is_err());
        drop(socket);

        let link_root = root.join("link");
        std::os::unix::fs::symlink(&root, &link_root).unwrap();
        let file = HarnessFile {
            source: link_root,
            target: "/opt/link".into(),
        };
        assert!(harness_copy_operations(&[file]).is_err());

        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn executes_copy_operations_with_permissions_and_directories() {
        let root = temp_root("execute");
        let source = root.join("harness");
        write_file(&source.join("bin").join("tool"), b"tool-bytes", 0o755);
        write_file(&source.join("share").join("message.txt"), b"message", 0o644);

        let file = HarnessFile {
            source: source.clone(),
            target: "/opt/harness".into(),
        };
        let operations = harness_copy_operations(&[file]).unwrap();

        #[derive(Default)]
        struct Guest {
            directories: HashSet<String>,
            files: std::collections::HashMap<String, Vec<u8>>,
            modes: std::collections::HashMap<String, u32>,
        }

        let guest = Arc::new(Mutex::new(Guest::default()));
        execute_copy_operations(operations, |operation| {
            let guest = Arc::clone(&guest);
            match operation {
                HarnessCopyOp::EnsureDir { path } => {
                    let mut guest = guest.lock().unwrap();
                    let mut current = String::new();
                    for component in path.split('/').filter(|component| !component.is_empty()) {
                        current.push('/');
                        current.push_str(component);
                        guest.directories.insert(current.clone());
                    }
                }
                HarnessCopyOp::CopyFile { source, target } => {
                    let contents = fs::read(source).unwrap();
                    guest.lock().unwrap().files.insert(target, contents);
                }
                HarnessCopyOp::SetMode { path, mode } => {
                    guest.lock().unwrap().modes.insert(path, mode);
                }
            }
            async { Ok(()) }
        })
        .await
        .unwrap();

        let guest = guest.lock().unwrap();
        assert!(guest.directories.contains("/opt/harness/bin"));
        assert!(guest.directories.contains("/opt/harness/share"));
        assert_eq!(
            guest.files.get("/opt/harness/bin/tool").map(Vec::as_slice),
            Some(b"tool-bytes".as_slice())
        );
        assert_eq!(
            guest
                .files
                .get("/opt/harness/share/message.txt")
                .map(Vec::as_slice),
            Some(b"message".as_slice())
        );
        assert_eq!(guest.modes.get("/opt/harness/bin/tool"), Some(&0o755));
        assert_eq!(
            guest.modes.get("/opt/harness/share/message.txt"),
            Some(&0o644)
        );

        let dir_mode = fs::metadata(source.join("bin"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(guest.modes.get("/opt/harness/bin"), Some(&dir_mode));
        fs::remove_dir_all(root).unwrap();
    }
}
