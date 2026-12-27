#![recursion_limit = "256"]

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use appliance_runtime::{
    CommandOutput, DoctorReport, Runtime, RuntimeConfig, Sandbox, export_image, run_doctor,
};
use clap::{Args, Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "appliance", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    Doctor,
    Export(ExportArgs),
    Run(RunArgs),
}

#[derive(Debug, Args)]
struct ExportArgs {
    image: String,
    output: PathBuf,
}

#[derive(Debug, Args)]
struct RunArgs {
    #[arg(required_unless_present = "archive", conflicts_with = "archive")]
    image: Option<String>,
    #[arg(
        long,
        value_name = "PATH",
        required_unless_present = "image",
        conflicts_with = "image"
    )]
    archive: Option<PathBuf>,
    #[arg(short, long)]
    interactive: bool,
    #[arg(short, long)]
    tty: bool,
    #[arg(long, default_value_t = 1)]
    cpus: u8,
    #[arg(long, default_value_t = 512, value_name = "MIB")]
    memory: u32,
    #[arg(last = true, required = true, num_args = 1.., value_name = "COMMAND")]
    command: Vec<String>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Doctor) => doctor_command(),
        Some(Command::Export(args)) => export_command(args).await,
        Some(Command::Run(args)) => run_command(args).await,
        None => ExitCode::SUCCESS,
    }
}

fn doctor_command() -> ExitCode {
    let report = run_doctor();
    if report.kvm.is_ok() {
        print!("{}", format_report(&report));
        ExitCode::SUCCESS
    } else {
        eprint!("{}", format_report(&report));
        ExitCode::FAILURE
    }
}

async fn export_command(args: ExportArgs) -> ExitCode {
    match export_image(&args.image, &args.output).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run_command(args: RunArgs) -> ExitCode {
    let interactive = args.interactive || args.tty;
    let tty = args.tty;
    let runtime = match (args.image, args.archive) {
        (Some(image), None) => {
            Runtime::new(RuntimeConfig::new(image, args.cpus, args.memory)).await
        }
        (None, Some(archive)) => Runtime::from_archive(archive, args.cpus, args.memory).await,
        _ => {
            eprintln!("error: exactly one of IMAGE or --archive must be provided");
            return ExitCode::FAILURE;
        }
    };
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: {error:#}");
            return ExitCode::FAILURE;
        }
    };

    let sandbox = match runtime.create_sandbox().await {
        Ok(sandbox) => sandbox,
        Err(error) => {
            eprintln!("error: {error:#}");
            return ExitCode::FAILURE;
        }
    };

    let mut command = args.command.into_iter();
    let program = command
        .next()
        .expect("clap requires at least one command argument");
    let command_args: Vec<String> = command.collect();

    if interactive {
        return run_interactive(sandbox, program, command_args, tty).await;
    }

    let execution = sandbox.exec(program, command_args).await;
    let destroyed = sandbox.destroy().await;

    let output = match execution {
        Ok(output) => output,
        Err(error) => {
            eprintln!("error: {error:#}");
            if let Err(destroy_error) = destroyed {
                eprintln!("error: {destroy_error:#}");
            }
            return ExitCode::FAILURE;
        }
    };

    let mut exit_code = guest_exit_code(output.exit_code);
    if let Err(error) = forward_output(&output) {
        eprintln!("error: {error}");
        exit_code = ExitCode::FAILURE;
    }
    if let Err(error) = destroyed {
        eprintln!("error: {error:#}");
        if exit_code == ExitCode::SUCCESS {
            exit_code = ExitCode::FAILURE;
        }
    }

    exit_code
}

async fn run_interactive(
    sandbox: Sandbox,
    program: String,
    command_args: Vec<String>,
    tty: bool,
) -> ExitCode {
    let mut signals = match TerminationSignals::new() {
        Ok(signals) => signals,
        Err(error) => {
            eprintln!("error: failed to install termination signal handlers: {error}");
            if let Err(destroy_error) = sandbox.destroy().await {
                eprintln!("error: {destroy_error:#}");
            }
            return ExitCode::FAILURE;
        }
    };

    enum Outcome {
        Finished(anyhow::Result<i32>),
        Signal(i32),
    }

    let outcome = tokio::select! {
        result = sandbox.exec_interactive(program, command_args, tty) => Outcome::Finished(result),
        signal = signals.recv() => Outcome::Signal(signal),
    };

    match outcome {
        Outcome::Finished(execution) => {
            let destroyed = sandbox.destroy().await;
            let mut exit_code = match execution {
                Ok(code) => guest_exit_code(code),
                Err(error) => {
                    eprintln!("error: {error:#}");
                    ExitCode::FAILURE
                }
            };
            if let Err(error) = destroyed {
                eprintln!("error: {error:#}");
                if exit_code == ExitCode::SUCCESS {
                    exit_code = ExitCode::FAILURE;
                }
            }
            exit_code
        }
        Outcome::Signal(signal) => {
            let destroyed = sandbox.destroy().await;
            if let Err(error) = destroyed {
                eprintln!("error: {error:#}");
                return ExitCode::FAILURE;
            }
            termination_exit_code(signal)
        }
    }
}

struct TerminationSignals {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
    hangup: tokio::signal::unix::Signal,
}

impl TerminationSignals {
    fn new() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};

        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
            hangup: signal(SignalKind::hangup())?,
        })
    }

    async fn recv(&mut self) -> i32 {
        const SIGHUP: i32 = 1;
        const SIGINT: i32 = 2;
        const SIGTERM: i32 = 15;

        tokio::select! {
            _ = self.hangup.recv() => SIGHUP,
            _ = self.interrupt.recv() => SIGINT,
            _ = self.terminate.recv() => SIGTERM,
        }
    }
}

fn termination_exit_code(signal: i32) -> ExitCode {
    guest_exit_code(128 + signal)
}

fn forward_output(output: &CommandOutput) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(output.stdout.as_bytes())?;
    stdout.flush()?;

    let mut stderr = io::stderr().lock();
    stderr.write_all(output.stderr.as_bytes())?;
    stderr.flush()
}

fn guest_exit_code(code: i32) -> ExitCode {
    u8::try_from(code)
        .map(ExitCode::from)
        .unwrap_or(ExitCode::FAILURE)
}

fn format_report(report: &DoctorReport) -> String {
    let mut output = format!(
        "platform: {} {}\n",
        report.platform.os, report.platform.arch
    );

    match &report.kvm {
        Ok(info) => {
            output.push_str(&format!(
                "[ok] kvm device: {} opened read-write\n",
                info.device.display()
            ));
            output.push_str(&format!("[ok] kvm api: version {}\n", info.api_version));
            output.push_str("[ok] virtualization: empty VM created and dropped\n");
        }
        Err(error) => {
            output.push_str(&format!("[error] {error}\n"));
        }
    }

    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use appliance_runtime::{DoctorError, HostPlatform, KvmInfo};
    use std::path::PathBuf;

    #[test]
    fn parses_doctor() {
        let cli = Cli::try_parse_from(["appliance", "doctor"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Doctor)));
    }

    #[test]
    fn parses_export() {
        let cli =
            Cli::try_parse_from(["appliance", "export", "alpine:latest", "alpine.msb"]).unwrap();
        let Some(Command::Export(args)) = cli.command else {
            panic!("expected export command");
        };
        assert_eq!(args.image, "alpine:latest");
        assert_eq!(args.output, PathBuf::from("alpine.msb"));
    }

    #[test]
    fn requires_export_image_and_output() {
        let missing_output =
            Cli::try_parse_from(["appliance", "export", "alpine:latest"]).unwrap_err();
        assert_eq!(
            missing_output.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        let missing_image = Cli::try_parse_from(["appliance", "export"]).unwrap_err();
        assert_eq!(
            missing_image.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn parses_run_with_defaults_and_command_boundaries() {
        let cli = Cli::try_parse_from([
            "appliance",
            "run",
            "alpine:latest",
            "--",
            "/bin/echo",
            "hello world",
            "a;b",
            "",
            "--flag",
        ])
        .unwrap();
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert_eq!(args.image.as_deref(), Some("alpine:latest"));
        assert!(args.archive.is_none());
        assert_eq!(args.cpus, 1);
        assert_eq!(args.memory, 512);
        assert_eq!(
            args.command,
            ["/bin/echo", "hello world", "a;b", "", "--flag"]
        );
    }

    #[test]
    fn parses_run_resource_flags() {
        let cli = Cli::try_parse_from([
            "appliance",
            "run",
            "--cpus",
            "2",
            "--memory",
            "1024",
            "alpine:latest",
            "--",
            "/bin/uname",
            "-a",
        ])
        .unwrap();
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert_eq!(args.cpus, 2);
        assert_eq!(args.memory, 1024);
        assert_eq!(args.command, ["/bin/uname", "-a"]);
    }

    #[test]
    fn parses_run_archive_input() {
        let cli = Cli::try_parse_from([
            "appliance",
            "run",
            "--archive",
            "alpine.msb",
            "--cpus",
            "2",
            "-it",
            "--",
            "/bin/echo",
            "offline",
        ])
        .unwrap();
        let Some(Command::Run(args)) = cli.command else {
            panic!("expected run command");
        };
        assert!(args.image.is_none());
        assert_eq!(args.archive, Some(PathBuf::from("alpine.msb")));
        assert_eq!(args.cpus, 2);
        assert_eq!(args.memory, 512);
        assert!(args.interactive);
        assert!(args.tty);
        assert_eq!(args.command, ["/bin/echo", "offline"]);
    }

    #[test]
    fn rejects_conflicting_or_missing_run_inputs() {
        let conflict = Cli::try_parse_from([
            "appliance",
            "run",
            "alpine:latest",
            "--archive",
            "alpine.msb",
            "--",
            "/bin/echo",
        ])
        .unwrap_err();
        assert_eq!(conflict.kind(), clap::error::ErrorKind::ArgumentConflict);

        let missing = Cli::try_parse_from(["appliance", "run", "--", "/bin/echo"]).unwrap_err();
        assert_eq!(
            missing.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn requires_command_after_separator() {
        let error = Cli::try_parse_from(["appliance", "run", "alpine:latest"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn parses_interactive_and_tty_flags() {
        for (args, interactive, tty) in [
            (
                &["appliance", "run", "-i", "alpine:latest", "--", "/bin/sh"][..],
                true,
                false,
            ),
            (
                &[
                    "appliance",
                    "run",
                    "--interactive",
                    "alpine:latest",
                    "--",
                    "/bin/sh",
                ][..],
                true,
                false,
            ),
            (
                &["appliance", "run", "-t", "alpine:latest", "--", "/bin/sh"][..],
                false,
                true,
            ),
            (
                &[
                    "appliance",
                    "run",
                    "--tty",
                    "alpine:latest",
                    "--",
                    "/bin/sh",
                ][..],
                false,
                true,
            ),
            (
                &["appliance", "run", "-it", "alpine:latest", "--", "/bin/sh"][..],
                true,
                true,
            ),
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            let Some(Command::Run(parsed)) = cli.command else {
                panic!("expected run command");
            };
            assert_eq!(parsed.interactive, interactive, "args: {args:?}");
            assert_eq!(parsed.tty, tty, "args: {args:?}");
        }
    }

    #[test]
    fn interactive_flags_default_to_false() {
        let cli =
            Cli::try_parse_from(["appliance", "run", "alpine:latest", "--", "/bin/sh"]).unwrap();
        let Some(Command::Run(parsed)) = cli.command else {
            panic!("expected run command");
        };
        assert!(!parsed.interactive);
        assert!(!parsed.tty);
    }

    #[test]
    fn maps_termination_signals_to_exit_codes() {
        assert_eq!(termination_exit_code(1), ExitCode::from(129));
        assert_eq!(termination_exit_code(2), ExitCode::from(130));
        assert_eq!(termination_exit_code(15), ExitCode::from(143));
    }

    #[test]
    fn maps_guest_exit_codes() {
        assert_eq!(guest_exit_code(0), ExitCode::SUCCESS);
        assert_eq!(guest_exit_code(42), ExitCode::from(42));
        assert_eq!(guest_exit_code(-1), ExitCode::FAILURE);
        assert_eq!(guest_exit_code(256), ExitCode::FAILURE);
    }

    #[test]
    fn parses_version_flag() {
        let error = Cli::try_parse_from(["appliance", "--version"]).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::DisplayVersion);
    }

    #[test]
    fn formats_successful_report() {
        let report = DoctorReport {
            platform: HostPlatform {
                os: "linux",
                arch: "x86_64",
            },
            kvm: Ok(KvmInfo {
                device: PathBuf::from("/dev/kvm"),
                api_version: 12,
            }),
        };

        let output = format_report(&report);
        assert!(output.contains("platform: linux x86_64"));
        assert!(output.contains("[ok] kvm device: /dev/kvm opened read-write"));
        assert!(output.contains("[ok] kvm api: version 12"));
        assert!(output.contains("[ok] virtualization: empty VM created and dropped"));
    }

    #[test]
    fn formats_failed_report() {
        let report = DoctorReport {
            platform: HostPlatform {
                os: "linux",
                arch: "aarch64",
            },
            kvm: Err(DoctorError::UnsupportedPlatform {
                os: "linux",
                arch: "aarch64",
            }),
        };

        let output = format_report(&report);
        assert!(output.contains("platform: linux aarch64"));
        assert!(output.contains("[error]"));
        assert!(output.contains("requires linux/x86_64"));
    }
}
