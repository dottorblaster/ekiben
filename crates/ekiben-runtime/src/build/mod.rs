use std::future::Future;

use anyhow::{Context as _, Result, bail};
use microsandbox::sandbox::{FsSetAttrs, Sandbox as MicrosandboxSandbox, SandboxFsOps};

use crate::build_plan::BuildPlan;
use crate::harness::{
    HarnessCopyOp, HarnessFile, describe_copy_op, execute_copy_operations, harness_copy_operations,
};
use crate::runtime::Sandbox;
use crate::stream::stream_exec_output;

mod progress;
pub(crate) use self::progress::{BuildProgress, BuildStage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    SystemSetup,
    HarnessFiles,
    HarnessInstall,
}

impl Stage {
    fn as_str(self) -> &'static str {
        match self {
            Self::SystemSetup => "system setup",
            Self::HarnessFiles => "harness file injection",
            Self::HarnessInstall => "harness installation",
        }
    }

    fn progress(self) -> BuildStage {
        match self {
            Self::SystemSetup => BuildStage::ProvisioningSystem,
            Self::HarnessFiles => BuildStage::InjectingHarnessFiles,
            Self::HarnessInstall => BuildStage::InstallingHarness,
        }
    }
}

struct ScriptCommand {
    program: &'static str,
    args: [String; 3],
}

impl ScriptCommand {
    fn new(script: &str) -> Self {
        Self {
            program: "/bin/sh",
            args: ["-eu".to_string(), "-c".to_string(), script.to_string()],
        }
    }
}

pub async fn execute_build_plan(sandbox: &Sandbox, plan: &BuildPlan) -> Result<()> {
    let raw = sandbox.raw()?;
    execute_build_plan_on_raw(raw, plan, BuildProgress::enabled()).await
}

pub(crate) async fn execute_build_plan_on_raw(
    sandbox: &MicrosandboxSandbox,
    plan: &BuildPlan,
    progress: BuildProgress,
) -> Result<()> {
    execute_steps(
        plan,
        progress,
        |command| async move {
            let mut handle = sandbox
                .exec_stream(command.program, command.args)
                .await
                .context("failed to execute command in build sandbox")?;
            stream_exec_output(&mut handle).await
        },
        |files| async move { inject_harness_files(sandbox, &files).await },
    )
    .await
}

async fn inject_harness_files(sandbox: &MicrosandboxSandbox, files: &[HarnessFile]) -> Result<()> {
    let operations = harness_copy_operations(files)?;
    if operations.is_empty() {
        return Ok(());
    }
    let fs = sandbox.fs();
    execute_copy_operations(operations, |operation| {
        let fs = fs.clone();
        async move { apply_harness_copy_operation(&fs, operation).await }
    })
    .await
}

async fn apply_harness_copy_operation(fs: &SandboxFsOps, operation: HarnessCopyOp) -> Result<()> {
    let description = describe_copy_op(&operation);
    match operation {
        HarnessCopyOp::EnsureDir { path } => ensure_guest_dir(fs, &path)
            .await
            .with_context(|| format!("failed to {description}")),
        HarnessCopyOp::CopyFile { source, target } => fs
            .copy_from_host(&source, &target)
            .await
            .with_context(|| format!("failed to {description}")),
        HarnessCopyOp::SetMode { path, mode } => fs
            .set_stat(
                &path,
                true,
                FsSetAttrs {
                    mode: Some(mode),
                    ..Default::default()
                },
            )
            .await
            .with_context(|| format!("failed to {description}")),
    }
}

async fn ensure_guest_dir(fs: &SandboxFsOps, path: &str) -> Result<()> {
    let mut current = String::new();
    for component in path.split('/').filter(|component| !component.is_empty()) {
        current.push('/');
        current.push_str(component);
        if !fs
            .exists(&current)
            .await
            .with_context(|| format!("failed to inspect guest directory {current}"))?
        {
            fs.mkdir(&current)
                .await
                .with_context(|| format!("failed to create guest directory {current}"))?;
        }
    }
    Ok(())
}

async fn execute_steps<E, H, FutE, FutH>(
    plan: &BuildPlan,
    progress: BuildProgress,
    mut execute_script: E,
    mut execute_harness: H,
) -> Result<()>
where
    E: FnMut(ScriptCommand) -> FutE,
    FutE: Future<Output = Result<i32>>,
    H: FnMut(Vec<HarnessFile>) -> FutH,
    FutH: Future<Output = Result<()>>,
{
    if plan.is_empty() {
        return Ok(());
    }

    if let Some(script) = plan.system_setup.as_deref() {
        execute_script_stage(Stage::SystemSetup, script, progress, &mut execute_script).await?;
    }

    if !plan.harness_files.is_empty() {
        progress.stage(Stage::HarnessFiles.progress());
        execute_harness(plan.harness_files.clone())
            .await
            .with_context(|| {
                format!(
                    "failed stage {} ({})",
                    Stage::HarnessFiles.progress().label(),
                    Stage::HarnessFiles.as_str()
                )
            })?;
    }

    if let Some(script) = plan.harness_install.as_deref() {
        execute_script_stage(Stage::HarnessInstall, script, progress, &mut execute_script).await?;
    }
    Ok(())
}

async fn execute_script_stage<E, Fut>(
    stage: Stage,
    script: &str,
    progress: BuildProgress,
    execute: &mut E,
) -> Result<()>
where
    E: FnMut(ScriptCommand) -> Fut,
    Fut: Future<Output = Result<i32>>,
{
    progress.stage(stage.progress());
    let exit_code = execute(ScriptCommand::new(script))
        .await
        .with_context(|| format!("failed to execute {} in build sandbox", stage.as_str()))?;
    if exit_code != 0 {
        bail!(
            "failed stage {} ({}): exit status {}",
            stage.progress().label(),
            stage.as_str(),
            exit_code
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    async fn no_harness(_: Vec<HarnessFile>) -> Result<()> {
        Ok(())
    }

    #[tokio::test]
    async fn executes_system_setup_then_harness_files_then_harness_install() {
        let plan = BuildPlan {
            system_setup: Some("setup --flag 'quoted value'".into()),
            harness_files: vec![HarnessFile {
                source: "/tmp/harness".into(),
                target: "/opt/harness".into(),
            }],
            harness_install: Some("install harness".into()),
        };
        let calls = RefCell::new(Vec::new());

        execute_steps(
            &plan,
            BuildProgress::silent(),
            |command| {
                calls
                    .borrow_mut()
                    .push(format!("script:{}", command.args[2]));
                async { Ok(0) }
            },
            |files| {
                calls.borrow_mut().push(format!("files:{}", files.len()));
                async { Ok(()) }
            },
        )
        .await
        .unwrap();

        let calls = calls.into_inner();
        assert_eq!(
            calls,
            [
                "script:setup --flag 'quoted value'",
                "files:1",
                "script:install harness",
            ]
        );
    }

    #[tokio::test]
    async fn passes_script_command_arguments() {
        let plan = BuildPlan {
            system_setup: Some("setup".into()),
            ..BuildPlan::default()
        };
        let commands = RefCell::new(Vec::new());

        execute_steps(
            &plan,
            BuildProgress::silent(),
            |command| {
                commands.borrow_mut().push(command);
                async { Ok(0) }
            },
            no_harness,
        )
        .await
        .unwrap();

        let commands = commands.into_inner();
        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].program, "/bin/sh");
        assert_eq!(commands[0].args, ["-eu", "-c", "setup"]);
    }

    #[tokio::test]
    async fn skips_missing_steps() {
        let plan = BuildPlan {
            harness_install: Some("install harness".into()),
            ..BuildPlan::default()
        };
        let calls = RefCell::new(Vec::new());

        execute_steps(
            &plan,
            BuildProgress::silent(),
            |command| {
                calls.borrow_mut().push(command);
                async { Ok(0) }
            },
            no_harness,
        )
        .await
        .unwrap();

        let calls = calls.into_inner();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].args[2], "install harness");
    }

    #[tokio::test]
    async fn empty_plan_returns_without_execution() {
        let called = std::cell::Cell::new(false);

        execute_steps(
            &BuildPlan::default(),
            BuildProgress::silent(),
            |_| {
                called.set(true);
                async { Ok(0) }
            },
            |_| {
                called.set(true);
                async { Ok(()) }
            },
        )
        .await
        .unwrap();

        assert!(!called.get());
    }

    #[tokio::test]
    async fn stops_and_reports_failed_system_setup() {
        let plan = BuildPlan {
            system_setup: Some("exit 7".into()),
            harness_files: vec![HarnessFile {
                source: "/tmp/harness".into(),
                target: "/opt/harness".into(),
            }],
            harness_install: Some("should not run".into()),
        };
        let calls = RefCell::new(Vec::new());

        let error = execute_steps(
            &plan,
            BuildProgress::silent(),
            |command| {
                calls.borrow_mut().push(command.args[2].clone());
                async { Ok(7) }
            },
            |_| {
                calls.borrow_mut().push("files".into());
                async { Ok(()) }
            },
        )
        .await
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("Provisioning the system"));
        assert!(message.contains("system setup"));
        assert!(message.contains("7"));
        assert_eq!(calls.into_inner(), ["exit 7"]);
    }

    #[tokio::test]
    async fn stops_and_reports_failed_harness_file_injection() {
        let plan = BuildPlan {
            system_setup: Some("setup".into()),
            harness_files: vec![HarnessFile {
                source: "/tmp/harness".into(),
                target: "/opt/harness".into(),
            }],
            harness_install: Some("should not run".into()),
        };
        let calls = RefCell::new(Vec::new());

        let error = execute_steps(
            &plan,
            BuildProgress::silent(),
            |command| {
                calls.borrow_mut().push(command.args[2].clone());
                async { Ok(0) }
            },
            |_| {
                calls.borrow_mut().push("files".into());
                async { bail!("copy failed") }
            },
        )
        .await
        .unwrap_err();

        let message = format!("{error:#}");
        assert!(message.contains("Injecting harness files"));
        assert!(message.contains("harness file injection"));
        assert!(message.contains("copy failed"));
        assert_eq!(calls.into_inner(), ["setup", "files"]);
    }

    #[tokio::test]
    async fn reports_failed_harness_install_after_system_setup() {
        let plan = BuildPlan {
            system_setup: Some("setup".into()),
            harness_install: Some("exit 9".into()),
            ..BuildPlan::default()
        };
        let calls = RefCell::new(Vec::new());

        let error = execute_steps(
            &plan,
            BuildProgress::silent(),
            |command| {
                let exit_code = if command.args[2] == "setup" { 0 } else { 9 };
                calls.borrow_mut().push(command.args[2].clone());
                async move { Ok(exit_code) }
            },
            no_harness,
        )
        .await
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("Installing the harness"));
        assert!(message.contains("harness installation"));
        assert!(message.contains("9"));
        assert_eq!(calls.into_inner().len(), 2);
    }
}
