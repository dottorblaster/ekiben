use std::future::Future;

use anyhow::{Context as _, Result, bail};

use crate::build_plan::BuildPlan;
use crate::runtime::{CommandOutput, Sandbox};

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
    execute_steps(plan, |command| async move {
        sandbox.exec(command.program, command.args).await
    })
    .await
}

pub(crate) async fn execute_build_plan_on_raw(
    sandbox: &microsandbox::Sandbox,
    plan: &BuildPlan,
) -> Result<()> {
    execute_steps(plan, |command| async move {
        let output = sandbox
            .exec(command.program, command.args)
            .await
            .context("failed to execute command in build sandbox")?;
        let stdout = output
            .stdout()
            .context("guest command stdout is not valid UTF-8")?;
        let stderr = output
            .stderr()
            .context("guest command stderr is not valid UTF-8")?;
        Ok(CommandOutput {
            exit_code: output.status().code,
            stdout,
            stderr,
        })
    })
    .await
}

async fn execute_steps<F, Fut>(plan: &BuildPlan, mut execute: F) -> Result<()>
where
    F: FnMut(ScriptCommand) -> Fut,
    Fut: Future<Output = Result<CommandOutput>>,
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
        let output = execute(ScriptCommand::new(script))
            .await
            .with_context(|| format!("failed to execute {} in build sandbox", stage.as_str()))?;
        if !output.success() {
            if output.stderr.is_empty() {
                bail!(
                    "{} failed with exit status {}",
                    stage.as_str(),
                    output.exit_code
                );
            }
            bail!(
                "{} failed with exit status {}: {}",
                stage.as_str(),
                output.exit_code,
                output.stderr
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn success() -> CommandOutput {
        CommandOutput {
            exit_code: 0,
            stdout: String::new(),
            stderr: String::new(),
        }
    }

    fn failure(exit_code: i32) -> CommandOutput {
        CommandOutput {
            exit_code,
            stdout: String::new(),
            stderr: format!("failed with {exit_code}"),
        }
    }

    #[tokio::test]
    async fn executes_system_setup_then_harness_install() {
        let plan = BuildPlan {
            system_setup: Some("setup --flag 'quoted value'".into()),
            harness_install: Some("install harness".into()),
        };
        let calls = RefCell::new(Vec::new());

        execute_steps(&plan, |command| {
            calls.borrow_mut().push(command);
            async { Ok(success()) }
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

        execute_steps(&plan, |command| {
            calls.borrow_mut().push(command);
            async { Ok(success()) }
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

        execute_steps(&BuildPlan::default(), |_| {
            called = true;
            async { Ok(success()) }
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

        let error = execute_steps(&plan, |command| {
            calls.borrow_mut().push(command);
            async { Ok(failure(7)) }
        })
        .await
        .unwrap_err();

        let message = error.to_string();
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

        let error = execute_steps(&plan, |command| {
            let exit_code = if command.args[2] == "setup" { 0 } else { 9 };
            calls.borrow_mut().push(command);
            async move {
                if exit_code == 0 {
                    Ok(success())
                } else {
                    Ok(failure(exit_code))
                }
            }
        })
        .await
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("harness installation"));
        assert!(message.contains("9"));
        assert_eq!(calls.into_inner().len(), 2);
    }
}
