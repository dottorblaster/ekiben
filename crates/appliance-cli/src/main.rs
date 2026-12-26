use std::io::{self, Write};
use std::process::ExitCode;

use appliance_runtime::{CommandOutput, DoctorReport, Runtime, RuntimeConfig, run_doctor};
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
    Run(RunArgs),
}

#[derive(Debug, Args)]
struct RunArgs {
    image: String,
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

async fn run_command(args: RunArgs) -> ExitCode {
    let config = RuntimeConfig::new(args.image, args.cpus, args.memory);
    let runtime = match Runtime::new(config).await {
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
        assert_eq!(args.image, "alpine:latest");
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
    fn requires_command_after_separator() {
        let error = Cli::try_parse_from(["appliance", "run", "alpine:latest"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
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
