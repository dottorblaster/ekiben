use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BuildStage {
    PreparingBaseImage,
    ProvisioningSystem,
    InjectingHarnessFiles,
    InstallingHarness,
    CapturingFilesystem,
    PackagingExecutable,
}

impl BuildStage {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::PreparingBaseImage => "Preparing the base image",
            Self::ProvisioningSystem => "Provisioning the system",
            Self::InjectingHarnessFiles => "Injecting harness files",
            Self::InstallingHarness => "Installing the harness",
            Self::CapturingFilesystem => "Capturing the filesystem",
            Self::PackagingExecutable => "Packaging the executable",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BuildProgress {
    enabled: bool,
}

impl BuildProgress {
    pub(crate) fn enabled() -> Self {
        Self { enabled: true }
    }

    pub(crate) fn silent() -> Self {
        Self { enabled: false }
    }

    pub(crate) fn stage(self, stage: BuildStage) {
        if !self.enabled {
            return;
        }
        let mut stderr = io::stderr().lock();
        let _ = write_stage(&mut stderr, stage);
    }

    pub(crate) fn success(self, output: &Path, size: u64, elapsed: Duration) {
        if !self.enabled {
            return;
        }
        let mut stderr = io::stderr().lock();
        let _ = writeln!(stderr, "{}", format_success(output, size, elapsed));
        let _ = stderr.flush();
    }
}

pub(crate) fn write_stage(writer: &mut impl Write, stage: BuildStage) -> io::Result<()> {
    writeln!(writer, "==> {}", stage.label())?;
    writer.flush()
}

pub(crate) fn format_success(output: &Path, size: u64, elapsed: Duration) -> String {
    format!(
        "Built {} ({} bytes) in {:.2}s",
        output.display(),
        size,
        elapsed.as_secs_f64()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_single_stage_lines() {
        let mut buffer = Vec::new();
        write_stage(&mut buffer, BuildStage::PreparingBaseImage).unwrap();
        write_stage(&mut buffer, BuildStage::ProvisioningSystem).unwrap();
        write_stage(&mut buffer, BuildStage::InjectingHarnessFiles).unwrap();
        write_stage(&mut buffer, BuildStage::InstallingHarness).unwrap();
        write_stage(&mut buffer, BuildStage::CapturingFilesystem).unwrap();
        write_stage(&mut buffer, BuildStage::PackagingExecutable).unwrap();
        assert_eq!(
            String::from_utf8(buffer).unwrap(),
            concat!(
                "==> Preparing the base image\n",
                "==> Provisioning the system\n",
                "==> Injecting harness files\n",
                "==> Installing the harness\n",
                "==> Capturing the filesystem\n",
                "==> Packaging the executable\n",
            )
        );
    }

    #[test]
    fn formats_success_with_measurements() {
        let line = format_success(Path::new("demo"), 123_456, Duration::from_millis(1_234));
        assert_eq!(line, "Built demo (123456 bytes) in 1.23s");
    }
}
