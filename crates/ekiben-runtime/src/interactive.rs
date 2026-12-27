use std::io::{self, IsTerminal as _};
use std::os::fd::RawFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle as ThreadHandle;

use anyhow::{Context as _, Result, bail};
use microsandbox::{ExecControl, ExecEvent, ExecHandle, Sandbox as MicrosandboxSandbox};
use tokio::io::{AsyncWrite, AsyncWriteExt as _};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

enum InputEvent {
    Data(Vec<u8>),
    Eof,
    Error(io::Error),
}

struct InputReader {
    stop: Arc<AtomicBool>,
    thread: Option<ThreadHandle<()>>,
}

impl InputReader {
    fn spawn(events: UnboundedSender<InputEvent>) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("appliance-stdin".to_string())
            .spawn(move || read_stdin(libc::STDIN_FILENO, events, thread_stop))
            .context("failed to start stdin reader thread")?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for InputReader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn read_stdin(fd: RawFd, events: UnboundedSender<InputEvent>, stop: Arc<AtomicBool>) {
    let mut buffer = [0u8; 8192];
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }

        let mut descriptor = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        let ready = unsafe { libc::poll(&mut descriptor, 1, 50) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            let _ = events.send(InputEvent::Error(error));
            return;
        }
        if ready == 0 {
            continue;
        }
        if stop.load(Ordering::Acquire) {
            return;
        }

        if descriptor.revents & libc::POLLIN != 0 {
            let count = unsafe { libc::read(fd, buffer.as_mut_ptr().cast(), buffer.len()) };
            if count > 0 {
                if events
                    .send(InputEvent::Data(buffer[..count as usize].to_vec()))
                    .is_err()
                {
                    return;
                }
            } else if count == 0 {
                let _ = events.send(InputEvent::Eof);
                return;
            } else {
                let error = io::Error::last_os_error();
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) {
                    continue;
                }
                let _ = events.send(InputEvent::Error(error));
                return;
            }
        } else if descriptor.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            let _ = events.send(InputEvent::Eof);
            return;
        }
    }
}

pub(crate) async fn exec(
    sandbox: &MicrosandboxSandbox,
    id: &str,
    program: String,
    args: Vec<String>,
    tty: bool,
) -> Result<i32> {
    let raw_mode = tty && (io::stdin().is_terminal() || io::stdout().is_terminal());
    let initial_size = if tty {
        crossterm::terminal::size()
            .ok()
            .filter(|(columns, rows)| *columns > 0 && *rows > 0)
    } else {
        None
    };

    let _raw_guard = if raw_mode {
        crossterm::terminal::enable_raw_mode().context("failed to enable terminal raw mode")?;
        Some(scopeguard::guard((), |_| {
            let _ = crossterm::terminal::disable_raw_mode();
        }))
    } else {
        None
    };

    let (input_event_tx, mut input_events) = mpsc::unbounded_channel();
    let reader = InputReader::spawn(input_event_tx)?;

    let mut handle = sandbox
        .exec_stream_with(program, |options| {
            let options = options.args(args).stdin_pipe();
            if tty { options.tty(true) } else { options }
        })
        .await
        .with_context(|| format!("failed to execute command in sandbox {id}"))?;
    let control = handle.control();
    let sink = handle
        .take_stdin()
        .context("interactive execution did not expose stdin")?;

    let (input_tx, input_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    let writer = tokio::spawn(write_stdin(sink, input_rx, tty));
    let mut writer_guard = scopeguard::guard(Some(writer), |task| {
        if let Some(task) = task {
            task.abort();
        }
    });

    let result = stream_session(
        &mut handle,
        &control,
        &mut input_events,
        Some(input_tx),
        tty,
        initial_size,
    )
    .await;

    if let Some(task) = writer_guard.take() {
        task.abort();
        let _ = task.await;
    }
    drop(reader);
    result
}

async fn write_stdin(
    sink: microsandbox::sandbox::exec::ExecSink,
    mut input_rx: UnboundedReceiver<Vec<u8>>,
    tty: bool,
) {
    while let Some(data) = input_rx.recv().await {
        if sink.write(&data).await.is_err() {
            return;
        }
    }
    if !tty {
        let _ = sink.close().await;
    }
}

async fn stream_session(
    handle: &mut ExecHandle,
    control: &ExecControl,
    input_events: &mut UnboundedReceiver<InputEvent>,
    mut input_tx: Option<UnboundedSender<Vec<u8>>>,
    tty: bool,
    initial_size: Option<(u16, u16)>,
) -> Result<i32> {
    let mut resize_signal = if tty {
        Some(
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
                .context("failed to install terminal resize handler")?,
        )
    } else {
        None
    };
    let mut last_size = initial_size;
    let mut initial_resize_pending = tty && initial_size.is_some();
    let mut input_events_open = true;
    let mut stdout = tokio::io::stdout();
    let mut stderr = tokio::io::stderr();

    loop {
        tokio::select! {
            event = handle.recv() => {
                match event {
                    Some(ExecEvent::Started { .. }) => {
                        if initial_resize_pending {
                            initial_resize_pending = false;
                            if let Some((columns, rows)) = initial_size {
                                let _ = control.resize(rows, columns).await;
                            }
                        }
                    }
                    Some(ExecEvent::Stdout(data)) => {
                        write_guest_output(&mut stdout, &data, "stdout").await?;
                    }
                    Some(ExecEvent::Stderr(data)) => {
                        write_guest_output(&mut stderr, &data, "stderr").await?;
                    }
                    Some(ExecEvent::StdinError(_)) => {
                        input_tx.take();
                    }
                    Some(ExecEvent::Exited { code }) => {
                        stdout.flush().await.context("failed to flush guest stdout")?;
                        stderr.flush().await.context("failed to flush guest stderr")?;
                        return Ok(code);
                    }
                    Some(ExecEvent::Failed(failure)) => {
                        return Err(anyhow::Error::new(
                            microsandbox::MicrosandboxError::ExecFailed(failure),
                        ))
                        .context("failed to execute command in sandbox");
                    }
                    None => {
                        bail!("interactive execution ended without an exit status");
                    }
                }
            }
            input = input_events.recv(), if input_events_open => {
                match input {
                    Some(InputEvent::Data(data)) => {
                        if let Some(sender) = &input_tx {
                            let _ = sender.send(data);
                        }
                    }
                    Some(InputEvent::Eof) => {
                        input_tx.take();
                        input_events_open = false;
                    }
                    Some(InputEvent::Error(error)) => {
                        return Err(error).context("failed to read terminal input");
                    }
                    None => {
                        input_tx.take();
                        input_events_open = false;
                    }
                }
            }
            _ = wait_for_resize(resize_signal.as_mut()) => {
                if let Ok((columns, rows)) = crossterm::terminal::size()
                    && columns > 0
                    && rows > 0
                    && Some((columns, rows)) != last_size
                {
                    last_size = Some((columns, rows));
                    let _ = control.resize(rows, columns).await;
                }
            }
        }
    }
}

async fn write_guest_output(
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

async fn wait_for_resize(signal: Option<&mut tokio::signal::unix::Signal>) {
    match signal {
        Some(signal) => {
            signal.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_stdin_bytes_and_eof() {
        let mut fds = [0; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let read_fd = fds[0];
        let write_fd = fds[1];
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let reader = std::thread::spawn(move || {
            read_stdin(read_fd, sender, thread_stop);
            unsafe { libc::close(read_fd) };
        });

        let payload = b"hello\n";
        let written = unsafe { libc::write(write_fd, payload.as_ptr().cast(), payload.len()) };
        assert_eq!(written, payload.len() as isize);
        unsafe { libc::close(write_fd) };

        reader.join().unwrap();
        let mut data = Vec::new();
        let mut saw_eof = false;
        while let Ok(event) = receiver.try_recv() {
            match event {
                InputEvent::Data(chunk) => data.extend_from_slice(&chunk),
                InputEvent::Eof => saw_eof = true,
                InputEvent::Error(error) => panic!("unexpected input error: {error}"),
            }
        }
        assert_eq!(data, payload);
        assert!(saw_eof);
    }
}
