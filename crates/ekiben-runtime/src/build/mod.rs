use std::future::Future;

use anyhow::{Context as _, Result, bail};

use crate::build_plan::BuildPlan;
use crate::runtime::Sandbox;
use crate::stream::stream_exec_output;

mod progress;
pub(crate) use self::progress::{BuildProgress, BuildStage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    SystemSetup,
    HarnessInstall,
}

impl Stage {
    fn as_str(self) -> &'static str {
        match self {
            Self::SystemSetup => "system setup",
            Self::HarnessInstall => "harness installation",
        }
    }

    fn progress(self) -> BuildStage {
        match self {
            Self::SystemSetup => BuildStage::ProvisioningSystem,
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
    execute_steps(plan, BuildProgress::enabled(), |command| async move {
        let mut handle = sandbox.exec_stream(command.program, command.args).await?;
        stream_exec_output(&mut handle).await
    })
    .await
}

pub(crate) async fn execute_build_plan_on_raw(
    sandbox: &microsandbox::Sandbox,
    plan: &BuildPlan,
    progress: BuildProgress,
) -> Result<()> {
    execute_steps(plan, progress, |command| async move {
        let mut handle = sandbox
            .exec_stream(command.program, command.args)
            .await
            .context("failed to execute command in build sandbox")?;
        stream_exec_output(&mut handle).await
    })
    .await
}

async fn execute_steps<F, Fut>(
    plan: &BuildPlan,
    progress: BuildProgress,
    mut execute: F,
) -> Result<()>
where
    F: FnMut(ScriptCommand) -> Fut,
    Fut: Future<Output = Result<i32>>,
{
    if plan.is_empty() {
        return Ok(());
    }

    for (stage, script) in [
        (Stage::SystemSetup, plan.system_setup.as_deref()),
        (Stage::HarnessInstall, plan.harness_install.as_deref()),
    ] {
        let Some(script) = script else {
            continue;
        };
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
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    #[tokio::test]
    async fn executes_system_setup_then_harness_install() {
        let plan = BuildPlan {
            system_setup: Some("setup --flag 'quoted value'".into()),
            harness_install: Some("install harness".into()),
        };
        let calls = RefCell::new(Vec::new());

        execute_steps(&plan, BuildProgress::silent(), |command| {
            calls.borrow_mut().push(command);
            async { Ok(0) }
        })
        .await
        .unwrap();

        let calls = calls.into_inner();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].program, "/bin/sh");
        assert_eq!(calls[0].args, ["-eu", "-c", "setup --flag 'quoted value'"]);
        assert_eq!(calls[1].program, "/bin/sh");
        assert_eq!(calls[1].args, ["-eu", "-c", "install harness"]);
    }

    #[tokio::test]
    async fn skips_missing_steps() {
        let plan = BuildPlan {
            system_setup: None,
            harness_install: Some("install harness".into()),
        };
        let calls = RefCell::new(Vec::new());

        execute_steps(&plan, BuildProgress::silent(), |command| {
            calls.borrow_mut().push(command);
            async { Ok(0) }
        })
        .await
        .unwrap();

        let calls = calls.into_inner();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].args[2], "install harness");
    }

    #[tokio::test]
    async fn empty_plan_returns_without_execution() {
        let mut called = false;

        execute_steps(&BuildPlan::default(), BuildProgress::silent(), |_| {
            called = true;
            async { Ok(0) }
        })
        .await
        .unwrap();

        assert!(!called);
    }

    #[tokio::test]
    async fn stops_and_reports_failed_system_setup() {
        let plan = BuildPlan {
            system_setup: Some("exit 7".into()),
            harness_install: Some("should not run".into()),
        };
        let calls = RefCell::new(Vec::new());

        let error = execute_steps(&plan, BuildProgress::silent(), |command| {
            calls.borrow_mut().push(command);
            async { Ok(7) }
        })
        .await
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("Provisioning the system"));
        assert!(message.contains("system setup"));
        assert!(message.contains("7"));
        let calls = calls.into_inner();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].args[2], "exit 7");
    }

    #[tokio::test]
    async fn reports_failed_harness_install_after_system_setup() {
        let plan = BuildPlan {
            system_setup: Some("setup".into()),
            harness_install: Some("exit 9".into()),
        };
        let calls = RefCell::new(Vec::new());

        let error = execute_steps(&plan, BuildProgress::silent(), |command| {
            let exit_code = if command.args[2] == "setup" { 0 } else { 9 };
            calls.borrow_mut().push(command);
            async move { Ok(exit_code) }
        })
        .await
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("Installing the harness"));
        assert!(message.contains("harness installation"));
        assert!(message.contains("9"));
        assert_eq!(calls.into_inner().len(), 2);
    }
}
