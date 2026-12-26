use std::process::{Command, Output};

const IMAGE: &str = "alpine:latest";

fn appliance(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args(args)
        .output()
        .expect("failed to execute appliance")
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn forwards_arguments_without_shell_reinterpretation() {
    let output = appliance(&[
        "run",
        "--cpus",
        "1",
        "--memory",
        "512",
        IMAGE,
        "--",
        "/bin/sh",
        "-c",
        "for arg in \"$@\"; do printf '%s\\n' \"$arg\"; done",
        "sh",
        "hello world",
        "semi;colon",
        "$HOME",
        "quote\"here",
        "back\\slash",
        "",
    ]);

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "hello world\nsemi;colon\n$HOME\nquote\"here\nback\\slash\n\n"
    );
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn propagates_non_zero_guest_exit_code() {
    let output = appliance(&["run", IMAGE, "--", "/bin/sh", "-c", "exit 42"]);

    assert_eq!(output.status.code(), Some(42));
    assert!(output.stdout.is_empty());
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn forwards_stdout_and_stderr_separately() {
    let output = appliance(&[
        "run",
        IMAGE,
        "--",
        "/bin/sh",
        "-c",
        "printf stdout-only; printf stderr-only >&2",
    ]);

    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "stdout-only");
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "stderr-only");
}

#[test]
fn runtime_diagnostics_go_to_stderr_not_stdout() {
    let output = appliance(&["run", " ", "--", "/bin/echo", "hello"]);

    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(!output.stderr.is_empty());
}
