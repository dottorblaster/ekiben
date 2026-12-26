use anyhow::{Context as _, Result, bail};
use appliance_runtime::{default_home, provision_embedded};

#[tokio::main]
async fn main() -> Result<()> {
    let home = default_home()?;
    let runtime = provision_embedded(&home).await?;
    let sandbox = runtime
        .sandboxes()?
        .builder("alpine-uname")
        .image("alpine:latest")
        .cpus(1)
        .memory(512)
        .replace()
        .create()
        .await
        .context("failed to create alpine sandbox")?;

    let execution = async {
        let output = sandbox
            .exec("/bin/uname", ["-a"])
            .await
            .context("failed to execute /bin/uname -a")?;
        if !output.status().success {
            bail!(
                "guest command exited with code {}: {}",
                output.status().code,
                output.stderr()?
            );
        }
        println!("{}", output.stdout()?.trim_end());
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
