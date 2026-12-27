use anyhow::{Context as _, Result, bail};
use appliance_runtime::{Runtime, RuntimeConfig};

#[tokio::main]
async fn main() -> Result<()> {
    let runtime = Runtime::new(RuntimeConfig::new("alpine:latest", 1, 512)).await?;
    let sandbox = runtime.create_sandbox().await?;

    let execution = async {
        let output = sandbox
            .exec("/bin/uname", ["-a"])
            .await
            .context("failed to execute /bin/uname -a")?;
        if !output.success() {
            bail!(
                "guest command exited with code {}: {}",
                output.exit_code,
                output.stderr
            );
        }
        println!("{}", output.stdout.trim_end());
        Ok::<(), anyhow::Error>(())
    }
    .await;

    let destroyed = sandbox
        .destroy()
        .await
        .context("failed to destroy alpine sandbox");
    execution?;
    destroyed?;
    Ok(())
}
