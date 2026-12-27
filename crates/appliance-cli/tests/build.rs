use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const IMAGE: &str = "alpine:latest";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn temp_root(name: &str) -> PathBuf {
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let mut path = std::env::temp_dir();
    path.push(format!(
        "appliance-build-test-{}-{name}-{sequence}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn refuses_existing_output_without_force() {
    let root = temp_root("existing");
    let output = root.join("existing");
    fs::write(&output, b"keep me").unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args([
            "build",
            "--image",
            IMAGE,
            "--entrypoint",
            "/bin/sh",
            "--output",
            output.to_str().unwrap(),
        ])
        .output()
        .expect("failed to execute appliance build");

    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("already exists"));
    assert_eq!(fs::read(&output).unwrap(), b"keep me");
    let entries: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["existing"]);

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn validates_build_inputs_before_exporting() {
    let root = temp_root("validation");
    let output = root.join("out");

    for args in [
        vec!["--image", "", "--entrypoint", "/bin/sh"],
        vec!["--image", IMAGE, "--entrypoint", " "],
        vec!["--image", IMAGE, "--entrypoint", "/bin/sh", "--cpus", "0"],
        vec!["--image", IMAGE, "--entrypoint", "/bin/sh", "--memory", "0"],
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_appliance"));
        command
            .arg("build")
            .args(&args)
            .arg("--output")
            .arg(&output);
        let result = command.output().expect("failed to execute appliance build");
        assert!(!result.status.success(), "args: {args:?}");
        assert!(!output.exists());
    }

    fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn builds_standalone_alpine_shell_and_runs_non_interactive_command() {
    let root = temp_root("e2e");
    let output_path = root.join("alpine-shell");

    let build = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args([
            "build",
            "--image",
            IMAGE,
            "--entrypoint",
            "/bin/sh",
            "--arg",
            "-c",
            "--cpus",
            "1",
            "--memory",
            "512",
            "--output",
            output_path.to_str().unwrap(),
        ])
        .output()
        .expect("failed to execute appliance build");
    assert!(
        build.status.success(),
        "build stderr: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let built_bytes = fs::read(&output_path).expect("built executable is readable");
    assert!(built_bytes.starts_with(b"\x7fELF"));
    let mode = fs::metadata(&output_path).unwrap().permissions().mode();
    assert_ne!(mode & 0o111, 0, "built output is not executable");

    let run = Command::new(&output_path)
        .arg("printf bundled-ok")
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
        .expect("failed to execute built appliance");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8(run.stdout).unwrap(), "bundled-ok");

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn validates_declarative_definition_before_exporting() {
    let root = temp_root("definition");
    let manifest = root.join("Appliance.toml");
    let output = root.join("out");
    let valid = r#"
[appliance]
name = "demo"
version = "0.1.0"

[system]
image = "alpine:latest"

[workload]
entrypoint = "/bin/sh"

[resources]
cpus = 1
memory_mib = 512
"#;

    let invalid_manifests = [
        valid.replace("version = \"0.1.0\"", "version = \"0.1.0\"\nextra = true"),
        valid.replace("entrypoint = \"/bin/sh\"", "entrypoint = \"   \""),
        valid.replace("cpus = 1", "cpus = 0"),
        valid.replace("name = \"demo\"", "name = \"../bad\""),
        valid.replace("name = \"demo\"", ""),
    ];

    for contents in invalid_manifests {
        fs::write(&manifest, contents).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_appliance"))
            .args(["build", "-f", manifest.to_str().unwrap(), "--output"])
            .arg(&output)
            .output()
            .expect("failed to execute appliance build");
        assert!(!result.status.success());
        assert!(!output.exists());
    }

    fs::write(&manifest, valid).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args([
            "build",
            "-f",
            manifest.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--cpus",
            "0",
        ])
        .output()
        .expect("failed to execute appliance build");
    assert!(!result.status.success());
    assert!(!output.exists());

    fs::write(&output, b"keep me").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args(["build", "-f", manifest.to_str().unwrap(), "--output"])
        .arg(&output)
        .output()
        .expect("failed to execute appliance build");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("already exists"));
    assert_eq!(fs::read(&output).unwrap(), b"keep me");

    fs::remove_dir_all(&root).unwrap();
}
