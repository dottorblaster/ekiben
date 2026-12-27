#![recursion_limit = "256"]

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use ekiben_runtime::{
    BuildConfig, BuildOverrides, BundledEkiben, CommandOutput, DoctorReport, EkibenDefinition,
    Runtime, RuntimeConfig, Sandbox, build_ekiben, export_image, resolve_build_config, run_doctor,
};

#[derive(Debug, Parser)]
#[command(name = "ekiben", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    Build(BuildArgs),
    Doctor,
    Export(ExportArgs),
    Run(RunArgs),
}

#[derive(Debug, Args)]
struct BuildArgs {
    #[arg(short = 'f', long = "file", value_name = "PATH")]
    file: Option<PathBuf>,
    #[arg(long, required_unless_present = "file")]
    image: Option<String>,
    #[arg(long, required_unless_present = "file")]
    entrypoint: Option<String>,
    #[arg(long = "arg", value_name = "ARG", allow_hyphen_values = true)]
    args: Vec<String>,
    #[arg(long, required_unless_present = "file")]
    output: Option<PathBuf>,
    #[arg(long)]
    cpus: Option<u8>,
    #[arg(long, value_name = "MIB")]
    memory: Option<u32>,
    #[arg(long)]
    force: bool,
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
    if let Some(exit_code) = bundled_main().await {
        return exit_code;
    }

    let cli = Cli::parse();

    match cli.command {
        Some(Command::Build(args)) => build_command(args).await,
        Some(Command::Doctor) => doctor_command(),
        Some(Command::Export(args)) => export_command(args).await,
        Some(Command::Run(args)) => run_command(args).await,
        None => ExitCode::SUCCESS,
    }
}

async fn bundled_main() -> Option<ExitCode> {
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            eprintln!("error: failed to resolve current executable: {error}");
            return Some(ExitCode::FAILURE);
        }
    };
    let bundled = match BundledEkiben::open(&executable) {
        Ok(Some(bundled)) => bundled,
        Ok(None) => return None,
        Err(error) => {
            eprintln!("error: {error:#}");
            return Some(ExitCode::FAILURE);
        }
    };
    let manifest = bundled.manifest().clone();
    let extra_args = match collect_executable_args() {
        Ok(args) => args,
        Err(error) => {
            eprintln!("error: {error:#}");
            return Some(ExitCode::FAILURE);
        }
    };
    let runtime = match bundled.into_runtime().await {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: {error:#}");
            return Some(ExitCode::FAILURE);
        }
    };
    let mut command_args = manifest.args;
    command_args.extend(extra_args);
    Some(execute_command(runtime, manifest.entrypoint, command_args, false, false).await)
}

fn collect_executable_args() -> anyhow::Result<Vec<String>> {
    let mut args = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(value) => args.push(value),
            Err(_) => anyhow::bail!("guest arguments must be valid UTF-8"),
        }
    }
    Ok(args)
}

async fn build_command(args: BuildArgs) -> ExitCode {
    let config = match resolve_build_args(&args) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("error: {error:#}");
            return ExitCode::FAILURE;
        }
    };
    match build_ekiben(config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}

fn resolve_build_args(args: &BuildArgs) -> anyhow::Result<BuildConfig> {
    let definition = match &args.file {
        Some(path) => Some(EkibenDefinition::from_path(path)?),
        None => None,
    };
    resolve_build_config(
        definition.as_ref(),
        BuildOverrides {
            image: args.image.clone(),
            entrypoint: args.entrypoint.clone(),
            args: args.args.clone(),
            output: args.output.clone(),
            cpus: args.cpus,
            memory_mib: args.memory,
            force: args.force,
        },
    )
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

    let mut command = args.command.into_iter();
    let program = command
        .next()
        .expect("clap requires at least one command argument");
    let command_args: Vec<String> = command.collect();

    execute_command(runtime, program, command_args, interactive, tty).await
}

async fn execute_command(
    runtime: Runtime,
    program: String,
    command_args: Vec<String>,
    interactive: bool,
    tty: bool,
) -> ExitCode {
    let sandbox = match runtime.create_sandbox().await {
        Ok(sandbox) => sandbox,
        Err(error) => {
            eprintln!("error: {error:#}");
            return ExitCode::FAILURE;
        }
    };

    if interactive {
        return run_interactive(sandbox, program, command_args, tty).await;
    }

    run_noninteractive(sandbox, program, command_args).await
}

async fn run_noninteractive(
    sandbox: Sandbox,
    program: String,
    command_args: Vec<String>,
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
        Finished(anyhow::Result<CommandOutput>),
        Signal(i32),
    }

    let outcome = tokio::select! {
        result = sandbox.exec(program, command_args) => Outcome::Finished(result),
        signal = signals.recv() => Outcome::Signal(signal),
    };

    match outcome {
        Outcome::Finished(execution) => {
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
    use ekiben_runtime::{DoctorError, HostPlatform, KvmInfo};
    use std::path::PathBuf;

    #[test]
    fn parses_doctor() {
        let cli = Cli::try_parse_from(["ekiben", "doctor"]).unwrap();
        assert!(matches!(cli.command, Some(Command::Doctor)));
    }

    #[test]
    fn parses_export() {
        let cli = Cli::try_parse_from(["ekiben", "export", "alpine:latest", "alpine.msb"]).unwrap();
        let Some(Command::Export(args)) = cli.command else {
            panic!("expected export command");
        };
        assert_eq!(args.image, "alpine:latest");
        assert_eq!(args.output, PathBuf::from("alpine.msb"));
    }

    #[test]
    fn requires_export_image_and_output() {
        let missing_output =
            Cli::try_parse_from(["ekiben", "export", "alpine:latest"]).unwrap_err();
        assert_eq!(
            missing_output.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        let missing_image = Cli::try_parse_from(["ekiben", "export"]).unwrap_err();
        assert_eq!(
            missing_image.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn parses_build_options_and_repeated_args() {
        let cli = Cli::try_parse_from([
            "ekiben",
            "build",
            "--image",
            "alpine:latest",
            "--entrypoint",
            "/bin/sh",
            "--arg",
            "-c",
            "--arg",
            "printf ok",
            "--output",
            "shell",
            "--cpus",
            "2",
            "--memory",
            "1024",
            "--force",
        ])
        .unwrap();
        let Some(Command::Build(args)) = cli.command else {
            panic!("expected build command");
        };
        assert_eq!(args.file, None);
        assert_eq!(args.image.as_deref(), Some("alpine:latest"));
        assert_eq!(args.entrypoint.as_deref(), Some("/bin/sh"));
        assert_eq!(args.args, ["-c", "printf ok"]);
        assert_eq!(args.output, Some(PathBuf::from("shell")));
        assert_eq!(args.cpus, Some(2));
        assert_eq!(args.memory, Some(1024));
        assert!(args.force);
    }

    #[test]
    fn parses_build_defaults() {
        let cli = Cli::try_parse_from([
            "ekiben",
            "build",
            "--image",
            "alpine:latest",
            "--entrypoint",
            "/bin/sh",
            "--output",
            "shell",
        ])
        .unwrap();
        let Some(Command::Build(args)) = cli.command else {
            panic!("expected build command");
        };
        assert!(args.args.is_empty());
        assert_eq!(args.cpus, None);
        assert_eq!(args.memory, None);
        assert!(!args.force);
    }

    #[test]
    fn parses_build_file_with_overrides() {
        let cli = Cli::try_parse_from([
            "ekiben",
            "build",
            "-f",
            "Ekiben.toml",
            "--image",
            "busybox:latest",
            "--entrypoint",
            "/bin/sh",
            "--arg",
            "-c",
            "--output",
            "custom",
            "--cpus",
            "2",
            "--memory",
            "1024",
            "--force",
        ])
        .unwrap();
        let Some(Command::Build(args)) = cli.command else {
            panic!("expected build command");
        };
        assert_eq!(args.file, Some(PathBuf::from("Ekiben.toml")));
        assert_eq!(args.image.as_deref(), Some("busybox:latest"));
        assert_eq!(args.entrypoint.as_deref(), Some("/bin/sh"));
        assert_eq!(args.args, ["-c"]);
        assert_eq!(args.output, Some(PathBuf::from("custom")));
        assert_eq!(args.cpus, Some(2));
        assert_eq!(args.memory, Some(1024));
        assert!(args.force);
    }

    #[test]
    fn parses_build_file_without_cli_inputs() {
        let cli = Cli::try_parse_from(["ekiben", "build", "-f", "Ekiben.toml"]).unwrap();
        let Some(Command::Build(args)) = cli.command else {
            panic!("expected build command");
        };
        assert_eq!(args.file, Some(PathBuf::from("Ekiben.toml")));
        assert_eq!(args.image, None);
        assert_eq!(args.entrypoint, None);
        assert_eq!(args.output, None);
        assert_eq!(args.cpus, None);
        assert_eq!(args.memory, None);
    }

    #[test]
    fn requires_build_inputs_and_output() {
        for missing in [
            &[
                "ekiben",
                "build",
                "--entrypoint",
                "/bin/sh",
                "--output",
                "shell",
            ][..],
            &[
                "ekiben",
                "build",
                "--image",
                "alpine:latest",
                "--output",
                "shell",
            ][..],
            &[
                "ekiben",
                "build",
                "--image",
                "alpine:latest",
                "--entrypoint",
                "/bin/sh",
            ][..],
        ] {
            let error = Cli::try_parse_from(missing).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::MissingRequiredArgument
            );
        }
    }

    #[test]
    fn parses_run_with_defaults_and_command_boundaries() {
        let cli = Cli::try_parse_from([
            "ekiben",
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
            "ekiben",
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
            "ekiben",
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
            "ekiben",
            "run",
            "alpine:latest",
            "--archive",
            "alpine.msb",
            "--",
            "/bin/echo",
        ])
        .unwrap_err();
        assert_eq!(conflict.kind(), clap::error::ErrorKind::ArgumentConflict);

        let missing = Cli::try_parse_from(["ekiben", "run", "--", "/bin/echo"]).unwrap_err();
        assert_eq!(
            missing.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn requires_command_after_separator() {
        let error = Cli::try_parse_from(["ekiben", "run", "alpine:latest"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
    }

    #[test]
    fn parses_interactive_and_tty_flags() {
        for (args, interactive, tty) in [
            (
                &["ekiben", "run", "-i", "alpine:latest", "--", "/bin/sh"][..],
                true,
                false,
            ),
            (
                &[
                    "ekiben",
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
                &["ekiben", "run", "-t", "alpine:latest", "--", "/bin/sh"][..],
                false,
                true,
            ),
            (
                &["ekiben", "run", "--tty", "alpine:latest", "--", "/bin/sh"][..],
                false,
                true,
            ),
            (
                &["ekiben", "run", "-it", "alpine:latest", "--", "/bin/sh"][..],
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
        let cli = Cli::try_parse_from(["ekiben", "run", "alpine:latest", "--", "/bin/sh"]).unwrap();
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
        let error = Cli::try_parse_from(["ekiben", "--version"]).unwrap_err();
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
