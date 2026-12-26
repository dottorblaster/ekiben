use std::process::ExitCode;

use appliance_runtime::{DoctorReport, run_doctor};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "appliance", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    Doctor,
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Doctor) => doctor_command(),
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
