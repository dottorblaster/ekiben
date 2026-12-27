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

    let store = root.join("s");
    let fresh_cache = root.join("c");
    let fresh_home = root.join("h");
    assert!(!store.exists());
    assert!(!fresh_cache.exists());
    assert!(!fresh_home.exists());

    let run = |script: &str| {
        Command::new(env!("CARGO_BIN_EXE_appliance"))
            .args([
                "run",
                "--archive",
                archive.to_str().expect("archive path is UTF-8"),
                "--",
                "/bin/sh",
                "-c",
                script,
            ])
            .env("XDG_DATA_HOME", &store)
            .env("XDG_CACHE_HOME", &fresh_cache)
            .env("HOME", &fresh_home)
            .env_remove("MSB_PATH")
            .env_remove("MSB_LIBKRUNFW_PATH")
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("ALL_PROXY", "http://127.0.0.1:1")
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .output()
            .expect("failed to execute appliance run --archive")
    };

    let executed = run("printf first > /root/appliance-state && printf archived-ok");
    assert!(
        executed.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&executed.stderr)
    );
    assert_eq!(
        String::from_utf8(executed.stdout).expect("stdout is UTF-8"),
        "archived-ok"
    );
    let store_home = store.join("appliance").join("microsandbox");
    assert!(store_home.join("bin").join("msb").is_file());
    assert!(store_home.join("cache").is_dir());
    let first_groups = snapshot_group_count(&store_home);
    assert_eq!(first_groups, 1);
    let cache_home = fresh_cache.join("appliance").join("microsandbox");
    assert_eq!(offline_image_count(&cache_home), 1);

    let reused = run("test ! -e /root/appliance-state && printf fresh-state");
    assert!(
        reused.status.success(),
        "run stderr: {}",
        String::from_utf8_lossy(&reused.stderr)
    );
    assert_eq!(
        String::from_utf8(reused.stdout).expect("stdout is UTF-8"),
        "fresh-state"
    );
    assert_eq!(snapshot_group_count(&store_home), first_groups);
    assert_eq!(offline_image_count(&cache_home), 1);

    fs::remove_dir_all(&root).expect("failed to remove test root");
}

fn snapshot_group_count(store_home: &std::path::Path) -> usize {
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

fn offline_image_count(cache_home: &std::path::Path) -> usize {
    fs::read_dir(cache_home.join("offline-images").join("sha256"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry.path().join("archive.msb").is_file()
                        && entry.path().join("metadata.json").is_file()
                })
                .count()
        })
        .unwrap_or(0)
}
