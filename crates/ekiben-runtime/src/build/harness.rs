use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use microsandbox::sandbox::{FsSetAttrs, Sandbox as MicrosandboxSandbox, SandboxFsOps};

use crate::harness::{HarnessEntry, HarnessFile, collect_harness_entries};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HarnessCopyOp {
    EnsureDir { path: String },
    CopyFile { source: PathBuf, target: String },
    SetMode { path: String, mode: u32 },
}

pub(crate) async fn inject_harness_files(
    sandbox: &MicrosandboxSandbox,
    files: &[HarnessFile],
) -> Result<()> {
    let operations = harness_copy_operations(files)?;
    if operations.is_empty() {
        return Ok(());
    }
    let fs = sandbox.fs();
    execute_copy_operations(operations, |operation| {
        let fs = fs.clone();
        async move { apply_harness_copy_operation(&fs, operation).await }
    })
    .await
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

fn describe_copy_op(operation: &HarnessCopyOp) -> String {
    match operation {
        HarnessCopyOp::EnsureDir { path } => format!("create guest directory {path}"),
        HarnessCopyOp::CopyFile { source, target } => {
            format!("copy {} to {target}", source.display())
        }
        HarnessCopyOp::SetMode { path, mode } => format!("set mode {mode:o} on {path}"),
    }
}

async fn apply_harness_copy_operation(fs: &SandboxFsOps, operation: HarnessCopyOp) -> Result<()> {
    let description = describe_copy_op(&operation);
    match operation {
        HarnessCopyOp::EnsureDir { path } => ensure_guest_dir(fs, &path)
            .await
            .with_context(|| format!("failed to {description}")),
        HarnessCopyOp::CopyFile { source, target } => fs
            .copy_from_host(&source, &target)
            .await
            .with_context(|| format!("failed to {description}")),
        HarnessCopyOp::SetMode { path, mode } => fs
            .set_stat(
                &path,
                true,
                FsSetAttrs {
                    mode: Some(mode),
                    ..Default::default()
                },
            )
            .await
            .with_context(|| format!("failed to {description}")),
    }
}

async fn ensure_guest_dir(fs: &SandboxFsOps, path: &str) -> Result<()> {
    let mut current = String::new();
    for component in path.split('/').filter(|component| !component.is_empty()) {
        current.push('/');
        current.push_str(component);
        if !fs
            .exists(&current)
            .await
            .with_context(|| format!("failed to inspect guest directory {current}"))?
        {
            fs.mkdir(&current)
                .await
                .with_context(|| format!("failed to create guest directory {current}"))?;
        }
    }
    Ok(())
}

async fn execute_copy_operations<F, Fut>(operations: Vec<HarnessCopyOp>, mut apply: F) -> Result<()>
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
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Mutex};

    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "ekiben-harness-build-test-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn write_file(path: &std::path::Path, contents: &[u8], mode: u32) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, contents).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn builds_operations_for_files_directories_and_skips_git() {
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
