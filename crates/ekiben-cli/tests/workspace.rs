use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const IMAGE: &str = "alpine:latest";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn temp_root(_name: &str) -> PathBuf {
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let home = std::env::var_os("HOME").expect("HOME must be set for workspace test");
    let mut path = PathBuf::from(home);
    path.push(format!(".aw{}-{sequence}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn manifest(mode: Option<&str>) -> String {
    let workspace = mode.map_or_else(String::new, |mode| {
        format!("\n[workspace]\nsource = \"cwd\"\ntarget = \"/workspace\"\nmode = \"{mode}\"\n")
    });
    format!(
        r#"[appliance]
name = "workspace-test"
version = "0.1.0"

[system]
image = "{IMAGE}"

[workload]
entrypoint = "/bin/sh"

[resources]
cpus = 1
memory_mib = 512
{workspace}"#
    )
}

fn build_bundle(root: &Path, build_cwd: &Path, mode: Option<&str>) -> PathBuf {
    fs::create_dir_all(build_cwd).unwrap();
    let manifest_path = root.join("Appliance.toml");
    fs::write(&manifest_path, manifest(mode)).unwrap();
    let output = root.join("workspace-appliance");
    let result = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args(["build", "-f"])
        .arg(&manifest_path)
        .arg("--output")
        .arg(&output)
        .current_dir(build_cwd)
        .output()
        .expect("failed to execute appliance build");
    assert!(
        result.status.success(),
        "build stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    output
}

fn run_bundle(binary: &Path, cwd: &Path, root: &Path, script: &str) -> Output {
    Command::new(binary)
        .args(["-c", script])
        .current_dir(cwd)
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("HOME", root.join("home"))
        .env_remove("MSB_PATH")
        .env_remove("MSB_LIBKRUNFW_PATH")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .expect("failed to execute built appliance")
}

#[test]
fn rejects_invalid_workspace_manifests_before_exporting() {
    for section in [
        "[workspace]\nsource = \"home\"\ntarget = \"/workspace\"\nmode = \"rw\"\n",
        "[workspace]\nsource = \"cwd\"\ntarget = \"workspace\"\nmode = \"rw\"\n",
        "[workspace]\nsource = \"cwd\"\ntarget = \"/\"\nmode = \"rw\"\n",
        "[workspace]\nsource = \"cwd\"\ntarget = \"/workspace/../etc\"\nmode = \"rw\"\n",
        "[workspace]\nsource = \"cwd\"\ntarget = \"/workspace;bad\"\nmode = \"rw\"\n",
        "[workspace]\nsource = \"cwd\"\ntarget = \"/workspace\"\nmode = \"readonly\"\n",
        "[workspace]\nsource = \"cwd\"\ntarget = \"/workspace\"\nmode = \"rw\"\nextra = true\n",
    ] {
        let root = temp_root("invalid");
        let manifest_path = root.join("Appliance.toml");
        fs::write(&manifest_path, format!("{}{section}", manifest(None))).unwrap();
        let output = root.join("out");
        let result = Command::new(env!("CARGO_BIN_EXE_appliance"))
            .args(["build", "-f"])
            .arg(&manifest_path)
            .arg("--output")
            .arg(&output)
            .output()
            .expect("failed to execute appliance build");
        assert!(!result.status.success(), "accepted section:\n{section}");
        assert!(!output.exists());
        fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn shares_cwd_read_only_and_sets_workdir() {
    let root = temp_root("ro");
    let build_cwd = root.join("build");
    let work = root.join("work");
    fs::create_dir_all(&build_cwd).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::write(build_cwd.join("marker.txt"), "build-time").unwrap();
    fs::write(work.join("marker.txt"), "runtime-ro").unwrap();

    let binary = build_bundle(&root, &build_cwd, Some("ro"));
    let output = run_bundle(
        &binary,
        &work,
        &root,
        r#"set -eu
[ "$(pwd)" = "/workspace" ]
[ "$(cat marker.txt)" = "runtime-ro" ]
if touch created.txt 2>/dev/null; then
  exit 9
fi
printf ro-ok"#,
    );

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "ro-ok");
    assert!(!work.join("created.txt").exists());
    assert!(!build_cwd.join("created.txt").exists());

    fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn shares_cwd_read_write_and_persists_host_changes() {
    let root = temp_root("rw");
    let build_cwd = root.join("build");
    let work = root.join("work");
    fs::create_dir_all(&build_cwd).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::write(build_cwd.join("marker.txt"), "build-time").unwrap();
    fs::write(work.join("marker.txt"), "runtime-rw").unwrap();

    let binary = build_bundle(&root, &build_cwd, Some("rw"));
    let output = run_bundle(
        &binary,
        &work,
        &root,
        r#"set -eu
[ "$(pwd)" = "/workspace" ]
[ "$(cat marker.txt)" = "runtime-rw" ]
printf created > created.txt
printf rw-ok"#,
    );

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "rw-ok");
    assert_eq!(fs::read(work.join("created.txt")).unwrap(), b"created");
    assert!(!build_cwd.join("created.txt").exists());

    fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn workspace_is_isolated_from_host_and_not_shared_by_default() {
    let root = temp_root("isolation");
    let build_cwd = root.join("build");
    let work = root.join("work");
    let outside = root.join("outside");
    let home = root.join("home");
    fs::create_dir_all(&build_cwd).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::create_dir_all(home.join(".ssh")).unwrap();
    fs::write(work.join("visible.txt"), "visible").unwrap();
    fs::write(work.join("marker.txt"), "host-marker").unwrap();
    fs::write(outside.join("secret.txt"), "sibling-secret").unwrap();
    fs::write(home.join(".ssh").join("id_rsa"), "private-key").unwrap();

    let binary = build_bundle(&root, &build_cwd, Some("rw"));
    let output = run_bundle(
        &binary,
        &work,
        &root,
        r#"set -eu
[ "$(pwd)" = "/workspace" ]
[ "$(cat /workspace/visible.txt)" = "visible" ]
[ ! -e /workspace/secret.txt ]
[ ! -e /outside/secret.txt ]
[ ! -e /secret.txt ]
[ ! -e /root/.ssh/id_rsa ]
[ ! -e /workspace/.ssh/id_rsa ]
printf workspace-isolated"#,
    );

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "workspace-isolated"
    );

    let default_run = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args([
            "run",
            IMAGE,
            "--",
            "/bin/sh",
            "-c",
            "test ! -e /workspace && test ! -e marker.txt && printf default-isolated",
        ])
        .current_dir(&work)
        .output()
        .expect("failed to execute appliance run");
    assert!(
        default_run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&default_run.stderr)
    );
    assert_eq!(
        String::from_utf8(default_run.stdout).unwrap(),
        "default-isolated"
    );

    fs::remove_dir_all(&root).unwrap();
}
