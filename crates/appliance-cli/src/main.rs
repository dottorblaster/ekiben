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

fn main() {
    let cli = Cli::parse();

    match cli.command {
        Some(Command::Doctor) => {
            let _runtime = appliance_runtime::Runtime::new();
            println!("doctor is not implemented yet");
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
