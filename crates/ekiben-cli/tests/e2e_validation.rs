use std::ffi::CString;
use std::fs;
use std::io::{self, Read as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot {
    path: PathBuf,
}

impl TestRoot {
    fn new() -> Self {
        let home = std::env::var_os("HOME").expect("HOME must be set for e2e validation");
        let sequence = NEXT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(home).join(format!("e{}-{sequence}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("failed to create test root");
        Self { path }
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct LaunchEnv {
    data: PathBuf,
    cache: PathBuf,
    home: PathBuf,
    bin: PathBuf,
}

impl LaunchEnv {
    fn new(root: &Path, name: &str) -> Self {
        let path = root.join(name);
        fs::create_dir_all(&path).expect("failed to create launch env");
        let bin = path.join("bin");
        fs::create_dir_all(&bin).expect("failed to create empty PATH directory");
        Self {
            data: path.join("data"),
            cache: path.join("cache"),
            home: path.join("home"),
            bin,
        }
    }

    fn configure(&self, command: &mut Command) {
        command
            .env_clear()
            .env("HOME", &self.home)
            .env("XDG_DATA_HOME", &self.data)
            .env("XDG_CACHE_HOME", &self.cache)
            .env("PATH", &self.bin)
            .env("HTTP_PROXY", "http://127.0.0.1:1")
            .env("HTTPS_PROXY", "http://127.0.0.1:1")
            .env("ALL_PROXY", "http://127.0.0.1:1");
    }

    fn store_home(&self) -> PathBuf {
        self.data.join("ekiben").join("microsandbox")
    }

    fn cache_home(&self) -> PathBuf {
        self.cache.join("ekiben").join("microsandbox")
    }
}

const MANIFEST: &str = r#"[ekiben]
name = "validation-app"
version = "0.1.0"

[system]
image = "alpine:latest"

[workload]
entrypoint = "/bin/sh"

[resources]
cpus = 1
memory_mib = 512

[workspace]
source = "cwd"
target = "/workspace"
mode = "rw"

[[volumes]]
name = "state"
target = "/state"
"#;

fn effective_uid() -> u32 {
    let status = fs::read_to_string("/proc/self/status").expect("failed to read /proc/self/status");
    let line = status
        .lines()
        .find(|line| line.starts_with("Uid:"))
        .expect("missing Uid line");
    line.split_whitespace()
        .nth(2)
        .expect("missing effective uid")
        .parse()
        .expect("invalid effective uid")
}

fn build_appliance(root: &Path) -> PathBuf {
    let manifest = root.join("app.toml");
    fs::write(&manifest, MANIFEST).expect("failed to write manifest");
    let output = root.join("app");
    let result = Command::new(env!("CARGO_BIN_EXE_ekiben"))
        .args(["build", "-f"])
        .arg(&manifest)
        .arg("--output")
        .arg(&output)
        .env("HOME", root.join("bh"))
        .env("XDG_DATA_HOME", root.join("bd"))
        .env("XDG_CACHE_HOME", root.join("bc"))
        .env_remove("MSB_PATH")
        .env_remove("MSB_LIBKRUNFW_PATH")
        .output()
        .expect("failed to execute ekiben build");
    assert!(
        result.status.success(),
        "build stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    for name in ["bh", "bd", "bc"] {
        let _ = fs::remove_dir_all(root.join(name));
    }
    let bytes = fs::read(&output).expect("built appliance is readable");
    assert!(bytes.starts_with(b"\x7fELF"));
    let mode = fs::metadata(&output)
        .expect("built appliance metadata")
        .permissions()
        .mode();
    assert_ne!(mode & 0o111, 0, "built appliance is not executable");
    output
}

fn app_command(app: &Path, env: &LaunchEnv, cwd: &Path, script: &str) -> Command {
    let mut command = Command::new(app);
    command.args(["-c", script]).current_dir(cwd);
    env.configure(&mut command);
    command
}

fn run_app(app: &Path, env: &LaunchEnv, cwd: &Path, script: &str) -> Output {
    app_command(app, env, cwd, script)
        .output()
        .expect("failed to execute built appliance")
}

fn spawn_app(app: &Path, env: &LaunchEnv, cwd: &Path, script: &str) -> Child {
    app_command(app, env, cwd, script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to spawn built appliance")
}

fn assert_success(output: &Output, label: &str) {
    assert!(
        output.status.success(),
        "{label} stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_sandbox_clean(env: &LaunchEnv) {
    let sandboxes = env.store_home().join("sandboxes");
    let count = fs::read_dir(&sandboxes)
        .map(|entries| entries.filter_map(Result::ok).count())
        .unwrap_or(0);
    assert_eq!(
        count,
        0,
        "sandboxes were not cleaned up in {}",
        sandboxes.display()
    );

    loop {
        let processes = processes_referencing(&env.data);
        if processes.is_empty() {
            break;
        }
        for pid in processes {
            wait_for_process_exit(pid);
        }
    }
}

fn open_pidfd(pid: u32) -> Option<OwnedFd> {
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::c_long, 0) };
    if fd < 0 {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ESRCH) {
            return None;
        }
        panic!("failed to open pidfd for process {pid}: {error}");
    }
    Some(unsafe { OwnedFd::from_raw_fd(fd as libc::c_int) })
}

fn wait_for_process_exit(pid: u32) {
    let Some(pidfd) = open_pidfd(pid) else {
        return;
    };
    let mut descriptor = libc::pollfd {
        fd: pidfd.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    loop {
        let ready = unsafe { libc::poll(&mut descriptor, 1, 10_000) };
        if ready > 0 {
            return;
        }
        if ready == 0 {
            panic!("sandbox process {pid} did not exit");
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        panic!("failed to wait for sandbox process {pid}: {error}");
    }
}

struct FileWatcher {
    fd: OwnedFd,
    directory: PathBuf,
    target: String,
}

impl FileWatcher {
    fn new(directory: &Path, target: &str) -> Self {
        let c_directory = CString::new(directory.as_os_str().as_encoded_bytes())
            .expect("watch directory contains NUL");
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        assert!(
            fd >= 0,
            "failed to create inotify descriptor: {}",
            io::Error::last_os_error()
        );
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mask = libc::IN_CREATE | libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO;
        let watch = unsafe { libc::inotify_add_watch(fd.as_raw_fd(), c_directory.as_ptr(), mask) };
        assert!(
            watch >= 0,
            "failed to watch {}: {}",
            directory.display(),
            io::Error::last_os_error()
        );
        Self {
            fd,
            directory: directory.to_path_buf(),
            target: target.to_string(),
        }
    }

    fn wait_for_file_or_child_exit(&self, child: &mut Child) {
        let ready_path = self.directory.join(&self.target);
        if ready_path.is_file() {
            return;
        }
        let Some(pidfd) = open_pidfd(child.id()) else {
            let status = child
                .wait()
                .expect("failed to wait for interrupted appliance");
            panic!("interrupted appliance exited early with {status}");
        };
        let mut descriptors = [
            libc::pollfd {
                fd: self.fd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: pidfd.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        loop {
            let ready = unsafe {
                libc::poll(
                    descriptors.as_mut_ptr(),
                    descriptors.len() as libc::nfds_t,
                    -1,
                )
            };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                panic!("failed to wait for ready file: {error}");
            }
            if descriptors[1].revents != 0 {
                let status = child
                    .wait()
                    .expect("failed to wait for interrupted appliance");
                panic!("interrupted appliance exited early with {status}");
            }
            if descriptors[0].revents & libc::POLLIN != 0 {
                let mut buffer = [0u8; 4096];
                let count = unsafe {
                    libc::read(
                        self.fd.as_raw_fd(),
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                    )
                };
                if count < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    panic!("failed to read inotify event: {error}");
                }
                if ready_path.is_file() {
                    return;
                }
            }
            for descriptor in &mut descriptors {
                descriptor.revents = 0;
            }
        }
    }
}

fn processes_referencing(path: &Path) -> Vec<u32> {
    let needle = path.to_string_lossy();
    let mut processes = Vec::new();
    let Ok(entries) = fs::read_dir("/proc") else {
        return processes;
    };
    for entry in entries.filter_map(Result::ok) {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(mut file) = fs::File::open(entry.path().join("cmdline")) else {
            continue;
        };
        let mut bytes = Vec::new();
        if file.read_to_end(&mut bytes).is_err() {
            continue;
        }
        if String::from_utf8_lossy(&bytes).contains(needle.as_ref()) {
            processes.push(pid);
        }
    }
    processes
}

fn snapshot_group_count(store_home: &Path) -> usize {
    fs::read_dir(store_home.join("snapshots"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| !name.starts_with('.'))
                })
                .count()
        })
        .unwrap_or(0)
}

fn offline_image_count(cache_home: &Path) -> usize {
    fs::read_dir(cache_home.join("offline-images").join("sha256"))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry.path().join("archive.msb").is_file()
                        && entry.path().join("metadata.json").is_file()
                })
                .count()
        })
        .unwrap_or(0)
}

#[test]
#[ignore = "requires /dev/kvm and access to the alpine:latest OCI image"]
fn validates_standalone_appliance_end_to_end() {
    assert_ne!(
        effective_uid(),
        0,
        "rootless validation must run as an unprivileged user"
    );

    let root = TestRoot::new();
    let app = build_appliance(&root.path);
    assert!(fs::metadata(&app).unwrap().len() > 0);

    let env = LaunchEnv::new(&root.path, "l");
    assert_eq!(fs::read_dir(&env.bin).unwrap().count(), 0);

    let cold_cwd = root.path.join("cw");
    fs::create_dir_all(&cold_cwd).unwrap();
    fs::write(cold_cwd.join("input.txt"), "host-input").unwrap();
    let cold_script = r#"set -eu
test "$(pwd)" = "/workspace"
test "$(cat input.txt)" = "host-input"
test ! -e /state/marker
printf transient > /root/transient
printf first > /state/marker
printf guest-output > output.txt
printf cold-ok
printf cold-err >&2
exit 37"#;
    let cold = run_app(&app, &env, &cold_cwd, cold_script);
    assert_eq!(cold.status.code(), Some(37));
    assert_eq!(String::from_utf8_lossy(&cold.stdout), "cold-ok");
    assert_eq!(String::from_utf8_lossy(&cold.stderr), "cold-err");
    assert_eq!(
        fs::read_to_string(cold_cwd.join("output.txt")).unwrap(),
        "guest-output"
    );
    assert!(env.store_home().join("bin").join("msb").is_file());
    assert!(
        env.store_home()
            .join("lib")
            .join("libkrunfw.so.5.6.1")
            .is_file()
    );
    assert_eq!(offline_image_count(&env.cache_home()), 1);
    assert_eq!(snapshot_group_count(&env.store_home()), 1);
    assert_sandbox_clean(&env);

    let warm_script = r#"set -eu
test "$(cat /state/marker)" = "first"
test ! -e /root/transient
printf second > /state/marker
printf warm-ok"#;
    let warm = run_app(&app, &env, &cold_cwd, warm_script);
    assert_success(&warm, "warm start");
    assert_eq!(String::from_utf8_lossy(&warm.stdout), "warm-ok");
    assert_eq!(offline_image_count(&env.cache_home()), 1);
    assert_eq!(snapshot_group_count(&env.store_home()), 1);
    assert_sandbox_clean(&env);

    let concurrent_count = 3;
    let mut children = Vec::new();
    let mut work_dirs = Vec::new();
    for index in 1..=concurrent_count {
        let work = root.path.join(format!("c{index}"));
        fs::create_dir_all(&work).unwrap();
        fs::write(work.join("input.txt"), format!("input-{index}")).unwrap();
        let script = format!(
            r#"set -eu
test "$(cat input.txt)" = "input-{index}"
printf "{index}" > /root/root-state
printf "{index}" > /workspace/concurrent.txt
sleep 2
test "$(cat /root/root-state)" = "{index}"
test "$(cat /workspace/concurrent.txt)" = "{index}"
printf "concurrent-{index}""#
        );
        children.push(spawn_app(&app, &env, &work, &script));
        work_dirs.push(work);
    }
    for (index, (child, work)) in children.into_iter().zip(work_dirs).enumerate() {
        let output = child
            .wait_with_output()
            .expect("failed to wait for concurrent appliance");
        let number = index + 1;
        assert_success(&output, &format!("concurrent execution {number}"));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("concurrent-{number}")
        );
        assert_eq!(
            fs::read_to_string(work.join("concurrent.txt")).unwrap(),
            number.to_string()
        );
    }
    assert_sandbox_clean(&env);

    let interrupt_cwd = root.path.join("iw");
    fs::create_dir_all(&interrupt_cwd).unwrap();
    let watcher = FileWatcher::new(&interrupt_cwd, "ready.txt");
    let mut child = app_command(
        &app,
        &env,
        &interrupt_cwd,
        "printf ready > ready.txt; sleep 60",
    )
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .spawn()
    .expect("failed to spawn interrupted appliance");
    watcher.wait_for_file_or_child_exit(&mut child);
    let result = unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    assert_eq!(
        result,
        0,
        "failed to send SIGTERM: {}",
        io::Error::last_os_error()
    );
    let interrupted = child
        .wait()
        .expect("failed to wait for interrupted appliance");
    assert_eq!(interrupted.code(), Some(143));
    assert_sandbox_clean(&env);
}
