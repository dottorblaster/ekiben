use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn temp_archive(name: &str) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!(
        "appliance-export-{}-{name}.msb",
        std::process::id()
    ));
    let _ = fs::remove_file(&path);
    path
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn exports_self_contained_alpine_archive() {
    let archive = temp_archive("alpine");
    let output = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args([
            "export",
            "alpine:latest",
            archive.to_str().expect("archive path is UTF-8"),
        ])
        .output()
        .expect("failed to execute appliance");

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bytes = fs::read(&archive).expect("exported archive is readable");
    assert!(bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]));
    assert!(bytes.len() > 1024);

    fs::remove_file(&archive).expect("failed to remove test archive");
}
