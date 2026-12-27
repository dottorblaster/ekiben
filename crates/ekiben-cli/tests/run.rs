use std::io::Write as _;
use std::process::{Command, Output, Stdio};

const IMAGE: &str = "alpine:latest";

fn appliance(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args(args)
        .output()
        .expect("failed to execute appliance")
}

fn appliance_with_stdin(args: &[&str], stdin: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to execute appliance");
    child
        .stdin
        .take()
        .expect("stdin pipe was not created")
        .write_all(stdin)
        .expect("failed to write stdin");
    child
        .wait_with_output()
        .expect("failed to wait for appliance")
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

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn forwards_stdin_and_propagates_exit_code_when_interactive() {
    let output = appliance_with_stdin(
        &[
            "run",
            "-i",
            IMAGE,
            "--",
            "/bin/sh",
            "-c",
            "read line; printf 'got:%s\\n' \"$line\"; exit 7",
        ],
        b"hello\n",
    );

    assert_eq!(output.status.code(), Some(7));
    assert_eq!(String::from_utf8(output.stdout).unwrap(), "got:hello\n");
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn allocates_pty_when_tty_requested() {
    let output = Command::new(env!("CARGO_BIN_EXE_appliance"))
        .args([
            "run",
            "-t",
            IMAGE,
            "--",
            "/bin/sh",
            "-c",
            "test -t 0 && printf tty; exit 9",
        ])
        .stdin(Stdio::null())
        .output()
        .expect("failed to execute appliance");

    assert_eq!(output.status.code(), Some(9));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("tty"),
        "stdout: {:?}, stderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
