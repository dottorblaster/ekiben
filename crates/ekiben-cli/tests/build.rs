use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

const IMAGE: &str = "alpine:latest";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

fn temp_root(_name: &str) -> PathBuf {
    let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
    let home = std::env::var_os("HOME").expect("HOME must be set for build test");
    let mut path = PathBuf::from(home);
    path.push(format!(".eb{}-{sequence}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    fs::create_dir_all(&path).unwrap();
    path
}

fn isolated_build(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ekiben"));
    command
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("HOME", root.join("home"))
        .env_remove("MSB_PATH")
        .env_remove("MSB_LIBKRUNFW_PATH");
    command
}

fn runtime_store(root: &Path) -> PathBuf {
    root.join("data").join("ekiben").join("microsandbox")
}

fn snapshot_group_count(store_home: &Path) -> usize {
    fs::read_dir(store_home.join("snapshots"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| !name.starts_with('.'))
                })
                .count()
        })
        .unwrap_or(0)
}

fn sandbox_count(store_home: &Path) -> usize {
    fs::read_dir(store_home.join("sandboxes"))
        .map(|entries| entries.filter_map(Result::ok).count())
        .unwrap_or(0)
}

#[test]
fn refuses_existing_output_without_force() {
    let root = temp_root("existing");
    let output = root.join("existing");
    fs::write(&output, b"keep me").unwrap();

    let result = Command::new(env!("CARGO_BIN_EXE_ekiben"))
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
        .expect("failed to execute ekiben build");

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
        let mut command = Command::new(env!("CARGO_BIN_EXE_ekiben"));
        command
            .arg("build")
            .args(&args)
            .arg("--output")
            .arg(&output);
        let result = command.output().expect("failed to execute ekiben build");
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

    let build = Command::new(env!("CARGO_BIN_EXE_ekiben"))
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
        .expect("failed to execute ekiben build");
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
        .expect("failed to execute built ekiben");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8(run.stdout).unwrap(), "bundled-ok");

    fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn builds_with_system_and_harness_provisioning() {
    let root = temp_root("provision");
    let manifest = root.join("Ekiben.toml");
    let output = root.join("provisioned");
    fs::write(
        &manifest,
        r#"[ekiben]
name = "provisioned"
version = "0.1.0"

[system]
image = "alpine:latest"
setup = """
#!/bin/sh
mkdir -p /opt/ekiben
printf setup > /opt/ekiben/setup
"""

[harness]
install = """
#!/bin/sh
[ "$(cat /opt/ekiben/setup)" = "setup" ]
printf harness > /opt/ekiben/harness
"""

[workload]
entrypoint = "/bin/sh"

[resources]
cpus = 2
memory_mib = 1024
"#,
    )
    .unwrap();

    let build = isolated_build(&root)
        .args(["build", "-f"])
        .arg(&manifest)
        .arg("--output")
        .arg(&output)
        .output()
        .expect("failed to execute ekiben build");
    assert!(
        build.status.success(),
        "build stderr: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let mode = fs::metadata(&output).unwrap().permissions().mode();
    assert_ne!(mode & 0o111, 0, "built output is not executable");
    let store = runtime_store(&root);
    assert_eq!(sandbox_count(&store), 0);
    assert_eq!(snapshot_group_count(&store), 0);

    let run = Command::new(&output)
        .args([
            "-c",
            "printf '%s:%s' \"$(cat /opt/ekiben/setup)\" \"$(cat /opt/ekiben/harness)\"",
        ])
        .env("XDG_DATA_HOME", root.join("run-data"))
        .env("XDG_CACHE_HOME", root.join("run-cache"))
        .env("HOME", root.join("run-home"))
        .env_remove("MSB_PATH")
        .env_remove("MSB_LIBKRUNFW_PATH")
        .output()
        .expect("failed to execute built ekiben");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8(run.stdout).unwrap(), "setup:harness");

    fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn builds_with_harness_files_and_restores_offline() {
    let root = temp_root("harness-files");
    let app = root.join("app");
    let manifest = app.join("Ekiben.toml");
    let output = root.join("harness-app");
    fs::create_dir_all(app.join("harness").join("bin")).unwrap();
    fs::create_dir_all(app.join("harness").join("data").join("nested")).unwrap();
    fs::create_dir_all(app.join("harness").join("data").join(".git")).unwrap();
    let tool = app.join("harness").join("bin").join("tool");
    fs::write(&tool, "#!/bin/sh\nprintf embedded-tool\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let message = app
        .join("harness")
        .join("data")
        .join("nested")
        .join("message.txt");
    fs::write(&message, b"embedded-data").unwrap();
    fs::set_permissions(&message, fs::Permissions::from_mode(0o640)).unwrap();
    fs::write(
        app.join("harness").join("data").join(".git").join("config"),
        b"secret",
    )
    .unwrap();
    fs::write(app.join("harness").join("unrelated.txt"), b"unrelated").unwrap();
    fs::write(
        &manifest,
        r#"[ekiben]
name = "harness-app"
version = "0.1.0"

[system]
image = "alpine:latest"
setup = """
#!/bin/sh
mkdir -p /opt/ekiben
printf setup > /opt/ekiben/setup
"""

[workload]
entrypoint = "/bin/sh"

[resources]
cpus = 1
memory_mib = 512

[harness]
install = """
#!/bin/sh
[ "$(cat /opt/ekiben/setup)" = "setup" ]
[ -x /usr/local/bin/harness-tool ]
[ "$(cat /opt/harness-data/nested/message.txt)" = "embedded-data" ]
[ ! -e /opt/harness-data/.git ]
[ ! -e /opt/harness-data/unrelated.txt ]
/usr/local/bin/harness-tool > /opt/ekiben/tool-output
"""

[[harness.files]]
source = "harness/bin/tool"
target = "/usr/local/bin/harness-tool"

[[harness.files]]
source = "harness/data"
target = "/opt/harness-data"
"#,
    )
    .unwrap();

    let build = isolated_build(&root)
        .args(["build", "-f"])
        .arg(&manifest)
        .arg("--output")
        .arg(&output)
        .output()
        .expect("failed to execute ekiben build");
    assert!(
        build.status.success(),
        "build stderr: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let store = runtime_store(&root);
    assert_eq!(sandbox_count(&store), 0);
    assert_eq!(snapshot_group_count(&store), 0);

    fs::remove_dir_all(&app).unwrap();

    let run = Command::new(&output)
        .args([
            "-c",
            "printf '%s:%s:%s:%s:%s' \"$(cat /opt/ekiben/setup)\" \"$(cat /opt/harness-data/nested/message.txt)\" \"$(cat /opt/ekiben/tool-output)\" \"$(stat -c %a /usr/local/bin/harness-tool)\" \"$(stat -c %a /opt/harness-data/nested/message.txt)\"",
        ])
        .env("XDG_DATA_HOME", root.join("run-data"))
        .env("XDG_CACHE_HOME", root.join("run-cache"))
        .env("HOME", root.join("run-home"))
        .env_remove("MSB_PATH")
        .env_remove("MSB_LIBKRUNFW_PATH")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .expect("failed to execute built ekiben");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8(run.stdout).unwrap(),
        "setup:embedded-data:embedded-tool:755:640"
    );

    fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn failed_provisioning_does_not_publish_and_cleans_up() {
    let root = temp_root("provision-fail");
    let manifest = root.join("Ekiben.toml");
    let output = root.join("output");
    fs::write(
        &manifest,
        r#"[ekiben]
name = "failed-provisioning"
version = "0.1.0"

[system]
image = "alpine:latest"
setup = """
#!/bin/sh
printf boom >&2
exit 42
"""

[workload]
entrypoint = "/bin/sh"

[resources]
cpus = 1
memory_mib = 512
"#,
    )
    .unwrap();

    let build = isolated_build(&root)
        .args(["build", "-f"])
        .arg(&manifest)
        .arg("--output")
        .arg(&output)
        .output()
        .expect("failed to execute ekiben build");
    assert!(!build.status.success());
    let stderr = String::from_utf8_lossy(&build.stderr);
    assert!(stderr.contains("system setup"), "stderr: {stderr}");
    assert!(stderr.contains("42"), "stderr: {stderr}");
    assert!(!output.exists());
    let store = runtime_store(&root);
    assert_eq!(sandbox_count(&store), 0);
    assert_eq!(snapshot_group_count(&store), 0);

    fs::write(&output, b"keep me").unwrap();
    let forced = isolated_build(&root)
        .args(["build", "-f"])
        .arg(&manifest)
        .arg("--output")
        .arg(&output)
        .arg("--force")
        .output()
        .expect("failed to execute ekiben build");
    assert!(!forced.status.success());
    assert_eq!(fs::read(&output).unwrap(), b"keep me");
    assert_eq!(sandbox_count(&store), 0);
    assert_eq!(snapshot_group_count(&store), 0);

    fs::remove_dir_all(&root).unwrap();
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn builds_definition_without_provisioning() {
    let root = temp_root("plain");
    let manifest = root.join("Ekiben.toml");
    let output = root.join("plain");
    fs::write(
        &manifest,
        r#"[ekiben]
name = "plain"
version = "0.1.0"

[system]
image = "alpine:latest"

[workload]
entrypoint = "/bin/sh"

[resources]
cpus = 1
memory_mib = 512
"#,
    )
    .unwrap();

    let build = isolated_build(&root)
        .args(["build", "-f"])
        .arg(&manifest)
        .arg("--output")
        .arg(&output)
        .output()
        .expect("failed to execute ekiben build");
    assert!(
        build.status.success(),
        "build stderr: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let store = runtime_store(&root);
    assert_eq!(sandbox_count(&store), 0);
    assert_eq!(snapshot_group_count(&store), 0);

    let run = Command::new(&output)
        .args(["-c", "printf plain-ok"])
        .env("XDG_DATA_HOME", root.join("run-data"))
        .env("XDG_CACHE_HOME", root.join("run-cache"))
        .env("HOME", root.join("run-home"))
        .env_remove("MSB_PATH")
        .env_remove("MSB_LIBKRUNFW_PATH")
        .output()
        .expect("failed to execute built ekiben");
    assert!(
        run.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8(run.stdout).unwrap(), "plain-ok");

    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn validates_declarative_definition_before_exporting() {
    let root = temp_root("definition");
    let manifest = root.join("Ekiben.toml");
    let output = root.join("out");
    let valid = r#"
[ekiben]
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
        format!("{valid}\n[harness]\n"),
        format!("{valid}\n[[harness.files]]\nsource = \"harness/tool\"\ntarget = \"opt/tool\"\n"),
        format!(
            "{valid}\n[[harness.files]]\nsource = \"harness/tool\"\ntarget = \"/opt/../tool\"\n"
        ),
    ];

    for contents in invalid_manifests {
        fs::write(&manifest, contents).unwrap();
        let result = Command::new(env!("CARGO_BIN_EXE_ekiben"))
            .args(["build", "-f", manifest.to_str().unwrap(), "--output"])
            .arg(&output)
            .output()
            .expect("failed to execute ekiben build");
        assert!(!result.status.success());
        assert!(!output.exists());
    }

    fs::write(&manifest, valid).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_ekiben"))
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
        .expect("failed to execute ekiben build");
    assert!(!result.status.success());
    assert!(!output.exists());

    fs::write(&output, b"keep me").unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_ekiben"))
        .args(["build", "-f", manifest.to_str().unwrap(), "--output"])
        .arg(&output)
        .output()
        .expect("failed to execute ekiben build");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("already exists"));
    assert_eq!(fs::read(&output).unwrap(), b"keep me");

    fs::remove_dir_all(&root).unwrap();
}
