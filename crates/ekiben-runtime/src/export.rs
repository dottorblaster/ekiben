use std::path::Path;

use anyhow::{Context as _, Result, bail};
use microsandbox::context::Context as _;
use microsandbox::sandbox::PullPolicy;
use microsandbox::{NetworkPolicy, RegistryAuth};

use crate::build::execute_build_plan_on_raw;
use crate::build_plan::BuildPlan;
use crate::config::validate_resources;
use crate::progress::{BuildProgress, BuildStage};
use crate::provisioning::{default_home, provision_embedded};
use crate::runtime::unique_sandbox_id;

const EXPORT_CPUS: u8 = 1;
const EXPORT_MEMORY_MIB: u32 = 512;

pub async fn export_image(image: &str, output: impl AsRef<Path>) -> Result<()> {
    export_with_plan(
        image,
        EXPORT_CPUS,
        EXPORT_MEMORY_MIB,
        &BuildPlan::default(),
        output,
        BuildProgress::silent(),
    )
    .await
}

pub(crate) async fn export_image_with_progress(
    image: &str,
    output: impl AsRef<Path>,
    progress: BuildProgress,
) -> Result<()> {
    export_with_plan(
        image,
        EXPORT_CPUS,
        EXPORT_MEMORY_MIB,
        &BuildPlan::default(),
        output,
        progress,
    )
    .await
}

pub(crate) async fn export_with_plan(
    image: &str,
    cpus: u8,
    memory_mib: u32,
    plan: &BuildPlan,
    output: impl AsRef<Path>,
    progress: BuildProgress,
) -> Result<()> {
    let output = output.as_ref();
    validate_export(image, output)?;
    validate_resources(cpus, memory_mib)?;

    progress.stage(BuildStage::PreparingBaseImage);
    let home = default_home()?;
    let provisioned = provision_embedded(&home)
        .await
        .with_context(|| format!("failed stage {}", BuildStage::PreparingBaseImage.label()))?;
    let context = provisioned
        .local_context()
        .with_context(|| format!("failed stage {}", BuildStage::PreparingBaseImage.label()))?;

    let name = unique_sandbox_id();
    let builder = context
        .sandboxes()
        .builder(name.clone())
        .image(image)
        .cpus(cpus)
        .memory(memory_mib)
        .pull_policy(PullPolicy::IfMissing)
        .registry(|registry| registry.auth(RegistryAuth::Anonymous));
    let builder = if plan.is_empty() {
        builder.disable_network()
    } else {
        builder.network(|network| network.enabled(true).policy(NetworkPolicy::default()))
    };
    let sandbox = builder
        .create()
        .await
        .with_context(|| format!("failed to create temporary export sandbox for {image}"))
        .with_context(|| format!("failed stage {}", BuildStage::PreparingBaseImage.label()))?;

    let capture = async {
        execute_build_plan_on_raw(&sandbox, plan, progress)
            .await
            .context("failed to execute build provisioning plan")?;
        progress.stage(BuildStage::CapturingFilesystem);
        async {
            sandbox
                .stop()
                .await
                .context("failed to stop temporary export sandbox")?;
            sandbox
                .snapshot_with(&name, |options| options)
                .await
                .context("failed to capture guest filesystem snapshot")
        }
        .await
        .with_context(|| format!("failed stage {}", BuildStage::CapturingFilesystem.label()))
    }
    .await;

    let created = match capture {
        Ok(created) => created,
        Err(error) => {
            let cleanup = sandbox
                .destroy()
                .await
                .context("failed to destroy temporary export sandbox");
            return combine_results(Err(error), [cleanup]);
        }
    };

    let saved = created
        .checkpoint
        .save_with(output, |options| options.with_image())
        .await
        .with_context(|| format!("failed to export snapshot archive to {}", output.display()))
        .with_context(|| format!("failed stage {}", BuildStage::CapturingFilesystem.label()));
    let snapshot_cleaned = created
        .snapshot
        .remove()
        .await
        .map(|_| ())
        .context("failed to remove temporary export snapshot");
    let sandbox_cleaned = sandbox
        .destroy()
        .await
        .context("failed to destroy temporary export sandbox");

    combine_results(saved, [snapshot_cleaned, sandbox_cleaned])
}

fn validate_export(image: &str, output: &Path) -> Result<()> {
    if image.trim().is_empty() {
        bail!("export image reference must not be empty");
    }
    if output.as_os_str().is_empty() {
        bail!("export output path must not be empty");
    }
    if output.is_dir() {
        bail!("export output path is a directory: {}", output.display());
    }
    Ok(())
}

fn combine_results(
    primary: Result<()>,
    cleanup: impl IntoIterator<Item = Result<()>>,
) -> Result<()> {
    let mut errors = Vec::new();
    if let Err(error) = primary {
        errors.push(error);
    }
    errors.extend(cleanup.into_iter().filter_map(Result::err));
    match errors.len() {
        0 => Ok(()),
        1 => Err(errors.pop().expect("one error")),
        _ => Err(anyhow::anyhow!(
            "{}",
            errors
                .into_iter()
                .map(|error| format!("{error:#}"))
                .collect::<Vec<_>>()
                .join("; ")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_path(name: &str) -> PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!("ekiben-export-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    #[test]
    fn validates_export_inputs() {
        let output = temp_path("valid.msb");
        assert!(validate_export("alpine:latest", &output).is_ok());
        assert!(validate_export("", &output).is_err());
        assert!(validate_export("   ", &output).is_err());
        assert!(validate_export("alpine:latest", Path::new("")).is_err());

        let directory = temp_path("directory");
        std::fs::create_dir_all(&directory).unwrap();
        assert!(validate_export("alpine:latest", &directory).is_err());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn combines_primary_and_cleanup_errors() {
        let primary = Err(anyhow::anyhow!("primary failed"));
        let cleanup = [Err(anyhow::anyhow!("cleanup failed"))];
        let message = combine_results(primary, cleanup).unwrap_err().to_string();
        assert!(message.contains("primary failed"));
        assert!(message.contains("cleanup failed"));

        assert!(combine_results(Ok(()), [Ok(())]).is_ok());
        assert_eq!(
            combine_results(Ok(()), [Err(anyhow::anyhow!("cleanup failed"))])
                .unwrap_err()
                .to_string(),
            "cleanup failed"
        );
    }
}
