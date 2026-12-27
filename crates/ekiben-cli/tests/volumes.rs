use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const IMAGE: &str = "alpine:latest";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn temp_root() -> PathBuf {
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let home = std::env::var_os("HOME").expect("HOME must be set for volumes test");
    let mut path = PathBuf::from(home);
    path.push(format!(".av{}-{sequence}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn manifest(name: &str, version: &str, extra: &str) -> String {
    format!(
        r#"[ekiben]
name = "{name}"
version = "{version}"

[system]
image = "{IMAGE}"

[workload]
entrypoint = "/bin/sh"

[resources]
cpus = 1
memory_mib = 512

[[volumes]]
name = "data"
target = "/data"

[[volumes]]
name = "cache"
target = "/cache"
{extra}"#
    )
}

fn build_bundle(root: &Path, name: &str, output_name: &str, manifest: &str) -> PathBuf {
    let manifest_path = root.join(format!("{output_name}.toml"));
    fs::write(&manifest_path, manifest).unwrap();
    let output = root.join(output_name);
    let result = Command::new(env!("CARGO_BIN_EXE_ekiben"))
        .args(["build", "-f"])
        .arg(&manifest_path)
        .arg("--output")
        .arg(&output)
        .output()
        .expect("failed to execute ekiben build");
    assert!(
        result.status.success(),
        "build {name} stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    output
}

fn run_bundle(binary: &Path, root: &Path, script: &str) -> Output {
    Command::new(binary)
        .args(["-c", script])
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
        .expect("failed to execute built ekiben")
}

#[test]
fn rejects_invalid_volume_manifests_before_exporting() {
    let base = manifest("volume-test", "0.1.0", "");
    for invalid in [
        base.replace(
            "name = \"data\"\ntarget = \"/data\"",
            "name = \"data\"\ntarget = \"/data\"\n\n[[volumes]]\nname = \"data\"\ntarget = \"/other\"",
        ),
        base.replace(
            "name = \"cache\"\ntarget = \"/cache\"",
            "name = \"cache\"\ntarget = \"/data/\"",
        ),
        base.replace("name = \"data\"", "name = \"../data\""),
        base.replace("name = \"data\"", "name = \"-data\""),
        base.replace("target = \"/data\"", "target = \"data\""),
        base.replace("target = \"/data\"", "target = \"/\""),
        base.replace("target = \"/data\"", "target = \"/data/../etc\""),
        base.replace("target = \"/data\"", "target = \"/data:bad\""),
        base.replace(
            "target = \"/cache\"",
            "target = \"/cache\"\nextra = true",
        ),
        format!(
            "{base}\n[workspace]\nsource = \"cwd\"\ntarget = \"/workspace\"\nmode = \"rw\"\n"
        )
        .replace("target = \"/cache\"", "target = \"/workspace/\""),
    ] {
        let root = temp_root();
        let manifest_path = root.join("Ekiben.toml");
        fs::write(&manifest_path, invalid).unwrap();
        let output = root.join("out");
        let result = Command::new(env!("CARGO_BIN_EXE_ekiben"))
            .args(["build", "-f"])
            .arg(&manifest_path)
            .arg("--output")
            .arg(&output)
            .output()
            .expect("failed to execute ekiben build");
        assert!(!result.status.success(), "accepted invalid volume manifest");
        assert!(!output.exists());
        fs::remove_dir_all(&root).unwrap();
    }
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn named_volumes_survive_destruction_and_upgrades_but_guest_state_does_not() {
    let root = temp_root();
    let first = build_bundle(
        &root,
        "volume-test",
        "volume-v1",
        &manifest("volume-test", "0.1.0", ""),
    );

    let initial = run_bundle(
        &first,
        &root,
        r#"set -eu
printf first > /data/marker
printf cache-first > /cache/marker
printf transient > /root/transient
printf volume-v1"#,
    );
    assert!(
        initial.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&initial.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&initial.stdout), "volume-v1");

    let store_home = root.join("data").join("ekiben").join("microsandbox");
    assert!(store_home.join("volumes").is_dir());
    assert!(store_home.join("sandboxes").is_dir());
    assert!(
        root.join("cache")
            .join("ekiben")
            .join("microsandbox")
            .is_dir()
    );

    let second_guest = run_bundle(
        &first,
        &root,
        r#"set -eu
[ "$(cat /data/marker)" = "first" ]
[ "$(cat /cache/marker)" = "cache-first" ]
[ ! -e /root/transient ]
printf second > /data/marker
printf volume-fresh-guest"#,
    );
    assert!(
        second_guest.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&second_guest.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&second_guest.stdout),
        "volume-fresh-guest"
    );

    let upgraded = build_bundle(
        &root,
        "volume-test",
        "volume-v2",
        &manifest("volume-test", "0.2.0", ""),
    );
    let upgraded_run = run_bundle(
        &upgraded,
        &root,
        r#"set -eu
[ "$(cat /data/marker)" = "second" ]
[ "$(cat /cache/marker)" = "cache-first" ]
[ ! -e /root/transient ]
printf volume-upgrade"#,
    );
    assert!(
        upgraded_run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&upgraded_run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&upgraded_run.stdout),
        "volume-upgrade"
    );

    let other = build_bundle(
        &root,
        "volume-other",
        "volume-other",
        &manifest("volume-other", "0.1.0", ""),
    );
    let other_run = run_bundle(
        &other,
        &root,
        r#"set -eu
[ ! -e /data/marker ]
[ ! -e /cache/marker ]
printf isolated > /data/marker
printf volume-isolated"#,
    );
    assert!(
        other_run.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&other_run.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&other_run.stdout),
        "volume-isolated"
    );

    let original_again = run_bundle(
        &upgraded,
        &root,
        r#"set -eu
[ "$(cat /data/marker)" = "second" ]
printf volume-original-intact"#,
    );
    assert!(
        original_again.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&original_again.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&original_again.stdout),
        "volume-original-intact"
    );

    fs::remove_dir_all(&root).unwrap();
}
