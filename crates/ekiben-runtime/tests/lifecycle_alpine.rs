use anyhow::Result;
use appliance_runtime::{Runtime, RuntimeConfig};

fn alpine_config() -> RuntimeConfig {
    RuntimeConfig::new("alpine:latest", 1, 512)
}

#[tokio::test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
async fn creates_executes_shuts_down_and_destroys_sandbox() -> Result<()> {
    let runtime = Runtime::new(alpine_config()).await?;
    let sandbox = runtime.create_sandbox().await?;

    assert!(sandbox.id().starts_with("appliance-"));
    let output = sandbox.exec("/bin/echo", ["lifecycle-ok"]).await?;
    assert!(output.success());
    assert_eq!(output.stdout.trim(), "lifecycle-ok");
    assert!(output.stderr.is_empty());

    sandbox.shutdown().await?;
    sandbox.destroy().await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
async fn unique_identifiers_and_cleanup_after_errors() -> Result<()> {
    let runtime = Runtime::new(alpine_config()).await?;
    let first = runtime.create_sandbox().await?;
    let second = runtime.create_sandbox().await?;
    assert_ne!(first.id(), second.id());

    let failed = first
        .exec("/nonexistent-command", std::iter::empty::<&str>())
        .await;
    assert!(failed.is_err());

    let output = first
        .exec("/bin/sh", ["-c", "printf err >&2; exit 7"])
        .await?;
    assert!(!output.success());
    assert_eq!(output.exit_code, 7);
    assert_eq!(output.stderr, "err");

    first.destroy().await?;
    second.destroy().await?;
    Ok(())
}
