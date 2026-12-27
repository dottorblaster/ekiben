use anyhow::{Context as _, Result, bail};
use microsandbox::{ExecEvent, ExecHandle};
use tokio::io::{AsyncWrite, AsyncWriteExt as _};

pub(crate) async fn stream_exec_output(handle: &mut ExecHandle) -> Result<i32> {
    let mut stdout = tokio::io::stdout();
    let mut stderr = tokio::io::stderr();

    loop {
        match handle.recv().await {
            Some(ExecEvent::Started { .. }) => {}
            Some(ExecEvent::Stdout(data)) => {
                write_guest_output(&mut stdout, &data, "stdout").await?;
            }
            Some(ExecEvent::Stderr(data)) => {
                write_guest_output(&mut stderr, &data, "stderr").await?;
            }
            Some(ExecEvent::StdinError(_)) => {}
            Some(ExecEvent::Exited { code }) => {
                stdout
                    .flush()
                    .await
                    .context("failed to flush guest stdout")?;
                stderr
                    .flush()
                    .await
                    .context("failed to flush guest stderr")?;
                return Ok(code);
            }
            Some(ExecEvent::Failed(failure)) => {
                return Err(anyhow::Error::new(
                    microsandbox::MicrosandboxError::ExecFailed(failure),
                ))
                .context("failed to execute command in sandbox");
            }
            None => bail!("command execution ended without an exit status"),
        }
    }
}

pub(crate) async fn write_guest_output(
    output: &mut (impl AsyncWrite + Unpin),
    data: &[u8],
    stream: &str,
) -> Result<()> {
    output
        .write_all(data)
        .await
        .with_context(|| format!("failed to write guest {stream}"))?;
    output
        .flush()
        .await
        .with_context(|| format!("failed to flush guest {stream}"))
}
