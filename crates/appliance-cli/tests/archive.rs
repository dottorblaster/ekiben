use std::fs;
use std::path::PathBuf;
use std::process::Command;

const IMAGE: &str = "alpine:latest";

fn temp_root() -> PathBuf {
    let home = std::env::var_os("HOME").expect("HOME must be set for archive test");
    let mut path = PathBuf::from(home);
    path.push(".cache");
    path.push(format!("ap{}", std::process::id()));
    let _ = fs::remove_dir_all(&path);
    path
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn imports_and_runs_exported_archive_from_fresh_runtime_store() {
    let root = temp_root();
    fs::create_dir_all(&root).expect("failed to create test root");
    let archive = root.join("a.msb");

    let exported = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args([
            "export",
            IMAGE,
            archive.to_str().expect("archive path is UTF-8"),
        ])
        .output()
        .expect("failed to execute appliance export");
    assert!(
        exported.status.success(),
        "export stderr: {}",
        String::from_utf8_lossy(&exported.stderr)
    );

    let store = &root;
    let fresh_home = root.join("h");
    assert!(!store.join("appliance").exists());
    assert!(!fresh_home.exists());

    let executed = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args([
            "run",
            "--archive",
            archive.to_str().expect("archive path is UTF-8"),
            "--",
            "/bin/sh",
            "-c",
            "printf archived-ok",
        ])
        .env("XDG_DATA_HOME", store)
        .env("HOME", &fresh_home)
        .env_remove("MSB_PATH")
        .env_remove("MSB_LIBKRUNFW_PATH")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("ALL_PROXY", "http://127.0.0.1:1")
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .expect("failed to execute appliance run --archive");
    assert!(
        executed.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&executed.stderr)
    );
    assert_eq!(
        String::from_utf8(executed.stdout).expect("stdout is UTF-8"),
        "archived-ok"
    );
    assert!(
        store
            .join("appliance")
            .join("microsandbox")
            .join("bin")
            .join("msb")
            .is_file()
    );
    assert!(
        store
            .join("appliance")
            .join("microsandbox")
            .join("cache")
            .is_dir()
    );

    fs::remove_dir_all(&root).expect("failed to remove test root");
}
