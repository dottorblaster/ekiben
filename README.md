# ekiben

`ekiben` compiles an arbitrary Linux OCI image and an executable workload into a single native executable. The resulting ekiben runs rootless, provisions offline, and uses hardware-backed isolation.

## Current status

Initial support targets Linux x86_64 with KVM. MicroVM lifecycle management is provided by the `ekiben-runtime` library; the `ekiben-cli` crate builds the `ekiben` binary.

`ekiben doctor` checks the host platform and verifies that `/dev/kvm` can be opened and used to create an empty VM.

`ekiben run IMAGE -- COMMAND ARG...` boots a MicroVM from the OCI image and executes the command inside the guest. `--cpus` defaults to `1` and `--memory` (in MiB) defaults to `512`. Arguments are forwarded without shell construction, guest stdout and stderr are written to the corresponding host streams, and the guest exit code is propagated.

`ekiben run --archive ARCHIVE -- COMMAND ARG...` is mutually exclusive with `IMAGE`. It imports the self-contained `.msb` archive into the private runtime store, creates a fresh disposable sandbox by restoring the captured filesystem disk, and executes the command inside it. Restoration pins `PullPolicy::Never`, so the archive's bundled OCI image cache is used and a missing image fails explicitly instead of being pulled from a registry. This path provisions the embedded Microsandbox runtime, works from a fresh runtime store with no existing OCI cache, and runs without host network access. Imported offline images and provisioning metadata are cached by SHA-256 digest, so repeated launches reuse the previously imported immutable snapshot while each execution still receives independent writable guest state.

`-i/--interactive` forwards host stdin and streams guest output instead of buffering it. `-t/--tty` allocates a guest pseudo-terminal through the Microsandbox exec PTY facilities; on a host terminal this enables raw mode, terminal resize propagation, and guest-side Ctrl+C handling, and both interactive flags use a scope guard to restore the terminal on exit or error. Host termination signals clean up the sandbox before exiting. The non-interactive execution path installs the same termination signal handlers, destroys the sandbox before exiting with `128 + signal`, and preserves the buffered behavior for normal command completion. Use `-it` for a full interactive terminal session.

`ekiben export IMAGE OUTPUT` writes a self-contained Microsandbox `.msb` snapshot archive for the image to `OUTPUT`. The export creates a fresh temporary sandbox from the image alone, stops it, captures a disk-only file snapshot, and saves it with `SaveOpts::with_image()`, the SDK equivalent of `msb snapshot export --with-image`. No guest RAM, host credentials, host mounts, secrets, environment overrides, or existing sandbox state are captured. The temporary sandbox and snapshot group are removed after export, and the resulting archive restores without contacting an OCI registry.

`ekiben build --image IMAGE --entrypoint EXECUTABLE --arg ARG ... --output PATH` exports the image, combines the current unbundled `ekiben` executable with the exported archive and a JSON manifest in the versioned bundle format, and writes a runnable self-contained ELF executable. `--cpus` defaults to `1` and `--memory` (in MiB) defaults to `512`. `--arg` may be repeated to bake default arguments into the manifest; arguments passed to the built executable are appended to the baked arguments. Output files are published atomically with executable permissions, existing outputs are refused unless `--force` is given, and temporary build files are removed on failure. Running the built executable restores the bundled guest image offline and executes the configured entrypoint.

`ekiben build -f Ekiben.toml` reads a declarative TOML ekiben definition instead of requiring all build inputs on the command line. Definitions use `[ekiben]` (`name`, `version`), `[system]` (`image`), `[workload]` (`entrypoint`), and `[resources]` (`cpus`, `memory_mib`) sections; unknown fields and missing required values are rejected. The ekiben `name` is used as the default output executable name when `--output` is omitted, and CLI flags override the corresponding definition values. The TOML schema is separate from the JSON manifest embedded in the built bundle. See `examples/Ekiben.toml` and `examples/alpine-uname/Ekiben.toml` for minimal definitions, and the reference appliance examples under `examples/alpine-shell`, `examples/python-slim`, `examples/opensuse-tumbleweed-dev`, and `examples/pi-coding-agent`, each with its own `Appliance.toml` and `README.md`.

An optional `[workspace]` section shares a host directory into the guest using the Microsandbox native bind-mount facility:

```toml
[workspace]
source = "cwd"
target = "/workspace"
mode = "rw"
```

`source` must be `cwd`. The host directory is resolved from the current working directory when the built ekiben executes, never when it is built. `target` must be an absolute, non-root guest path without `..`, and `mode` must be `ro` or `rw`. When configured, `target` also becomes the guest workload working directory. Without a `[workspace]` section, no host directory is shared; only the explicitly selected working directory is exposed, never the host home directory, SSH credentials, container sockets, or host files outside that directory.

Named persistent volumes can be declared with repeated `[[volumes]]` entries:

```toml
[[volumes]]
name = "data"
target = "/var/lib/app"
```

Volume names must start with an ASCII letter or digit and contain only ASCII letters, digits, dots, hyphens, and underscores. Each `target` must be an absolute, non-root guest path without `..`, and volume targets must be unique and must not collide with the workspace target. Volumes use Microsandbox's native named-volume support with ensure-exists semantics, so their backing state lives under the private Microsandbox home's volume store, separate from disposable per-sandbox root filesystems and from the immutable image caches. Native volume names are namespaced by the ekiben `name` (not its `version`), so replacing a volume-free guest or upgrading the same appliance to a new version preserves volume contents while unrelated appliance names remain isolated.

Build-time provisioning can also embed local harness files with repeated `[[harness.files]]` entries:

```toml
[system]
image = "alpine:latest"
setup = "apk add --no-cache nodejs"

[harness]
install = "/opt/harness/install.sh"

[[harness.files]]
source = "harness/bin/tool"
target = "/usr/local/bin/tool"

[[harness.files]]
source = "harness/data"
target = "/opt/harness/data"
```

Relative `source` paths resolve against the directory containing the definition file. Regular files are copied individually and directories are copied recursively while skipping `.git`; symbolic links, special files, non-absolute targets, and target paths containing `..` are rejected. Copying uses Microsandbox guest filesystem operations rather than host mounts, preserves file permissions, and runs after system setup and before harness installation so the injected files are captured in the exported snapshot and require no host files at runtime. A harness may provide files, an installation script, or both, but not an empty definition.

`ekiben-runtime` exposes a small lifecycle API for local microVM execution. `RuntimeConfig` specifies the OCI image reference, vCPU count, and memory size in MiB. `Runtime` provisions the embedded Microsandbox runtime and creates sandboxes with unique identifiers. `Runtime::from_archive` binds a runtime to an exported archive so sandbox creation imports it into the private runtime store, restores a fresh sandbox with `PullPolicy::Never`, and executes without registry access. `Sandbox` supports command execution, graceful shutdown, and destruction; dropped sandboxes clean up asynchronously.

The lifecycle example is:

```bash
cargo run -p ekiben-runtime --example alpine_uname
```

The example provisions the embedded runtime, creates a sandbox from `alpine:latest`, runs `/bin/uname -a` inside the guest, prints stdout, and destroys the sandbox.

## Microsandbox integration

### SDK version and Cargo features

The latest stable published SDK is `microsandbox` `0.8.7` (`0.9.0-rc.2` is the newer prerelease). `ekiben-runtime` depends on the exact stable version `=0.8.7` with default features disabled:

```toml
microsandbox = { version = "=0.8.7", default-features = false, features = ["local", "net", "embed-binaries"] }
```

The selected features are:

- `local`: local runtime lifecycle, SQLite catalog, OCI image cache, volumes, snapshots, logs, and setup APIs.
- `net`: network configuration surface used by the local SDK.
- `embed-binaries`: embeds a compressed `msb` + `libkrunfw` runtime archive into the compiled library/binary. It implies `local`.

The default features `cloud`, `keyring`, and `download-binaries` are disabled. Disabling `download-binaries` prevents the SDK build script from downloading a runtime during a Cargo build, and disabling `cloud` avoids unnecessary cloud/authentication dependencies. The secret store is explicitly set to the private file backend, and metrics sampling is disabled.

Direct workspace dependency versions resolved in `Cargo.lock`:

- `microsandbox` `0.8.7` (and all matching Microsandbox component crates `0.8.7`)
- `microsandbox-runtime` `0.8.7`
- `microsandbox-utils` `0.8.7`
- `tokio` `1.55.0`
- `anyhow` `1.0.105`
- `kvm-ioctls` `0.25.1`
- `clap` `4.6.10`
- Embedded runtime pair: `msb` `0.8.7`, `libkrunfw` `5.6.1` (`libkrunfw.so.5.6.1`, ABI `5`)

### `embed-binaries` and `MSB_EMBED_RUNTIME_BUNDLE_PATH`

In Microsandbox `0.8.7`, `build.rs` handles `embed-binaries` as follows:

1. If `MSB_EMBED_RUNTIME_BUNDLE_PATH` is set, the build script requires that path to be an existing file and copies it to `$OUT_DIR/runtime-bundle.tar.gz`.
2. Otherwise it can build the archive from `MSB_EMBED_ARTIFACTS_DIR` containing `msb` and `libkrunfw.so.5.6.1`.
3. Otherwise, only if `download-binaries` is also enabled, it downloads the official release archive. With this workspace's feature set, that fallback is not compiled, so a missing artifact is a hard build error.

The resulting `$OUT_DIR/runtime-bundle.tar.gz` is compiled into the library with `include_bytes!`. `MSB_EMBED_RUNTIME_BUNDLE_PATH` is therefore a build-time input only; it is not read during execution.

The official bundle for version `0.8.7` is stored at:

```text
vendor/runtime/microsandbox-linux-x86_64-v0.8.7.tar.gz
```

Source URL:

```text
https://github.com/superradcompany/microsandbox/releases/download/v0.8.7/microsandbox-linux-x86_64.tar.gz
```

SHA-256:

```text
7a7b6914f58bc0806585b128ce99b26088b2572a42be87531ef4424281b42572
```

The archive contains `msb` and `libkrunfw.so.5.6.1`. `.cargo/config.toml` sets `MSB_EMBED_RUNTIME_BUNDLE_PATH` to the archive path relative to the workspace root, so ordinary Cargo commands in this workspace use it automatically. If the file is absent, fetch it into that path and verify the SHA-256 before building.

### Runtime provisioning and artifact locations

At runtime, provisioning calls `microsandbox::setup::install_runtime` with `InstallSource::EmbeddedArchive` and verifies the archive SHA-256 before extraction. It never selects `InstallSource::ReleaseDownload`. The extracted files are published into the Microsandbox home layout:

- `<home>/bin/msb`
- `<home>/lib/libkrunfw.so.5.6.1`
- `<home>/lib/libkrunfw.so.5` symlink to `libkrunfw.so.5.6.1`
- `<home>/lib/libkrunfw.so` symlink to `libkrunfw.so.5`

The default private home follows the XDG Base Directory specification:

- `$XDG_DATA_HOME/ekiben/microsandbox` when `XDG_DATA_HOME` is set; it must be absolute.
- `$HOME/.local/share/ekiben/microsandbox` otherwise; `HOME` must be absolute.

The directory is created/validated as a real directory (symlinks and non-directories are rejected) with mode `0700`. All sandbox state stays under this private home, including:

- `<home>/db/msb.db` and SQLite sidecar files
- `<home>/cache/` for pulled OCI layers, manifests, and derived rootfs artifacts
- `<home>/sandboxes/` for per-sandbox runtime state
- `<home>/run/` for sockets and locks
- `<home>/logs/`
- `<home>/config.json` is the explicit config path used by the integration; it does not exist by default and system/user config profiles are not loaded.

The SDK resolves `msb` and `libkrunfw` as a matched pair, spawns the resolved `msb` executable directly, and passes the matched firmware path with `--libkrunfw-path`. The integration verifies that runtime resolution still points at the provisioned pair and fails if `MSB_PATH` or `MSB_LIBKRUNFW_PATH` redirects execution to an external runtime or firmware. It does not use a preinstalled `msb` executable or a system-wide `libkrunfw` installation. The provisioned `msb` version is also checked against the embedded runtime version `0.8.7`, and a mismatch fails explicitly instead of using an incompatible runtime.

### Content-addressed offline cache

Offline guest images and provisioning metadata are cached under the XDG cache directory:

- `$XDG_CACHE_HOME/ekiben/microsandbox` when `XDG_CACHE_HOME` is set; it must be absolute.
- `$HOME/.cache/ekiben/microsandbox` otherwise; `HOME` must be absolute.

Cache directories are created and enforced as real directories with mode `0700`, and cache files use mode `0600`. The layout is content-addressed by lowercase SHA-256 digests:

- `offline-images/sha256/<archive_sha256>/archive.msb`: immutable copy of the exported archive bytes, published via a private temporary file, `fsync`, and atomic rename after the digest is verified.
- `offline-images/sha256/<archive_sha256>/metadata.json`: completed-import record containing the archive digest, runtime archive SHA-256 and version, and the imported Microsandbox snapshot ID, descriptor digest, and artifact path. It is written atomically only after Microsandbox snapshot import succeeds.
- `provisioning/sha256/<runtime_archive_sha256>/metadata.json`: provisioning metadata binding the embedded runtime archive SHA-256 to the active runtime version.
- `locks/`: per-digest lock files used to serialize concurrent initialization across processes and threads.

Cache hits require matching archive and runtime metadata, a snapshot artifact inside the current runtime store's snapshots directory, and a matching immutable snapshot descriptor digest. A cache entry with a missing snapshot in a fresh runtime store is treated as an incomplete hit and re-imported from the cached archive blob. Incomplete imports never publish `metadata.json`, stale temporary files are not treated as complete, and a changed archive at the same path hashes to a new digest and imports under a separate cache entry. Runtime version mismatches in cache metadata return an explicit error instead of silently reusing an incompatible image.

Imports and restores still use Microsandbox's own snapshot descriptors and bundled OCI image/layer cache. The cache avoids repeating successful imports, while Microsandbox performs the immutable snapshot storage, image deduplication, and per-sandbox copy-on-write root-disk materialization that gives every execution independent writable guest state.

### Offline image export

`export_image` in `ekiben-runtime` uses the pinned SDK to create a temporary sandbox with a unique name, `cpus=1`, `memory=512` MiB, `PullPolicy::IfMissing`, explicit `RegistryAuth::Anonymous` so host registry credentials are not loaded, networking disabled inside the guest, and no volume mounts, environment overrides, scripts, patches, or secrets. The temporary sandbox uses the default managed ext4 root disk. After the sandbox boots and becomes ready, it is stopped and captured with `Sandbox::snapshot_with` using the default disk-only (file) scope. The captured checkpoint is exported with `Checkpoint::save_with` and `SaveOpts::with_image()`. The temporary snapshot group and sandbox are removed whether export succeeds or fails.

The archive contains no guest memory, process state, device checkpoint, host bind mounts, named/owned volumes, or saved sandbox configuration. Its `images/manifests/*.json` entry is generated from `CachedImageMetadata` without registry authentication provenance. The source lineage recorded in the snapshot descriptor is only the generated temporary sandbox name.

#### Archive format

The output is a zstd-compressed tar archive (`.msb`, beginning with the zstd frame magic `28 b5 2f fd`) using the Microsandbox current archive dialect:

- `archive.json`: inventory with schema `microsandbox.snapshot-archive/1`, completeness `boot-complete`, the head snapshot ID, member/descriptor digests, per-entry sizes and sparse ranges, SHA-256 content digests, and `msb-archive-member-blake3-v1` transport integrity digests. It requires the `microsandbox.member-names` extension and `msb-archive-member-blake3-v1`.
- `snapshots/<snapshot_id>/snapshot.json`: canonical `microsandbox.snapshot/1` descriptor with `scope`/`kind` `file`, `root_disk.layout` `managed`, filesystem `ext4`, and the pinned OCI image reference and manifest digest.
- `layers/<layer_id>.raw`: old-GNU sparse tar entry for the writable ext4 upper layer (4 GiB logical size, only allocated extents stored).
- `images/manifests/<hash>.json`: cached OCI image metadata without `pull_auth`.
- `images/fsmeta/<image_digest>.erofs`: layered rootfs metadata.
- `images/vmdk/<image_digest>.vmdk`: stitched layered-root VMDK descriptor.
- `images/layers/<diff_id>.erofs`: materialized OCI layer images.

Together these entries are sufficient to import the archive and cold-boot the guest filesystem offline. For example, using the provisioned `msb` 0.8.7 runtime with a fresh home:

```bash
msb restore --name restored ./image.msb
```

The archive is compatible with the pinned Microsandbox `0.8.7` runtime and archive schema `microsandbox.snapshot-archive/1` (current dialect; the legacy `0.7.8` compatibility target is not used). Restore requires a compatible Microsandbox runtime that understands the required archive extensions, a Linux x86_64 host with `/dev/kvm`, and an image whose OCI platform is `linux/amd64`. It restores the captured disk as a cold boot; there is no RAM or live-process continuation. Export only needs registry access when the image is not already present in the local cache.

`ekiben run --archive ARCHIVE -- COMMAND ARG...` performs the offline restore path using the bundled image cache in the archive and the content-addressed cache:

```bash
ekiben run --archive ./image.msb -- /bin/echo offline-ok
```

#### VM boot during export

With the pinned Microsandbox `0.8.7` SDK and runtime, VM boot is required during export. Disk snapshot capture is only supported from an existing sandbox, and local sandbox creation always boots the VM to materialize the rootfs and start the guest agent. The export does not capture that VM's RAM: it stops the temporary sandbox first and captures a disk-only file snapshot. The archive itself also boots a VM when restored.

### Build requirements

- Linux x86_64 with Rust 2024 edition support; tested with `rustc 1.98.1` and `cargo 1.98.1`.
- A native C toolchain (`cc`, `make`) for bundled native dependencies used by the SDK, and network access to crates.io if the Cargo cache is empty.
- The runtime bundle at `vendor/runtime/microsandbox-linux-x86_64-v0.8.7.tar.gz` (or `MSB_EMBED_RUNTIME_BUNDLE_PATH` pointing to the matching verified bundle) before compiling.
- No system `msb`, no system `libkrunfw`, no Docker or Podman daemon, and no root privileges are required.

### Remaining external dependencies

- Linux x86_64 with hardware virtualization and `/dev/kvm` accessible read-write by the invoking user.
- Network access to the OCI registry for the first pull of `alpine:latest` when running or exporting directly from an image. The pulled layers are cached under `<home>/cache` for later runs. `ekiben run --archive` instead imports the archive's bundled OCI image cache and never pulls a missing image.
- Standard glibc/runtime libraries required by the dynamically linked `msb` artifact (`libc`, `libm`, `libdl`, `librt`, `libpthread`, `libgcc_s`) and `libkrunfw` (`libc`). No additional shared libraries such as a system `libkrunfw` are required.
- An initial source download of the official Microsandbox `0.8.7` release bundle is needed if the vendor path is absent.

### Validation and benchmark

KVM-dependent end-to-end validation is kept separate from ordinary unit tests in `crates/ekiben-cli/tests/e2e_validation.rs` and is run with `--ignored`. The lightweight benchmark harness is `scripts/benchmark.py`. See `docs/validation.md` for the clean-workstation procedure and `docs/benchmark-results.md` for the recorded measurements from this workstation.

### Tests

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo test -p ekiben-runtime --test kvm_hardware -- --ignored
cargo test -p ekiben-runtime --test lifecycle_alpine -- --ignored --test-threads=1
cargo test -p ekiben-cli --test run -- --ignored --test-threads=1
cargo test -p ekiben-cli --test export -- --ignored --test-threads=1
cargo test -p ekiben-cli --test archive -- --ignored --test-threads=1
cargo test -p ekiben-cli --test workspace -- --ignored --test-threads=1
cargo test -p ekiben-cli --test volumes -- --ignored --test-threads=1
cargo test -p ekiben-cli --test e2e_validation --locked -- --ignored --test-threads=1
cargo run -p ekiben-runtime --example alpine_uname
```

The non-ignored tests cover endpoint/runtime path resolution, private directory enforcement, embedded runtime provisioning and verification, incompatible runtime version rejection, runtime configuration validation, unique sandbox identifiers, export input validation and cleanup error combination, export CLI parsing, archive CLI parsing and input exclusivity, interactive flag parsing, guest and signal exit-code mapping, stdin reader behavior, existing KVM diagnostics, and the content-addressed offline cache. Cache tests cover XDG path resolution, cache hits, concurrent initialization importing once, interrupted imports never publishing complete metadata, changed archive contents using a new digest, missing snapshot artifacts triggering re-import, incompatible cached runtime versions failing explicitly, provisioning metadata versioning, and private directory/file permissions. The ignored hardware tests and the example require `/dev/kvm`; the Alpine lifecycle tests, interactive run tests, export test, archive test, and the example also require OCI registry access on the first run of an uncached image. The archive integration test exports `alpine:latest`, switches to completely fresh `XDG_DATA_HOME`, `XDG_CACHE_HOME`, and `HOME` locations, imports the archive, provisions the embedded Microsandbox runtime, executes a guest command with invalid proxy settings, then runs a second sandbox from the same archive to verify cache reuse and independent writable guest state. The export integration test was exercised on this host with `/dev/kvm`; an exported Alpine archive was also restored in a fresh Microsandbox home with an invalid proxy to verify offline restore. Workspace integration tests build declarative ekibens with `[workspace]` read-only and read-write modes, confirm the runtime working directory is mounted as the guest workdir and changes persist only in read-write mode, and verify isolation from sibling host files and the absence of a default share. Volume integration tests build declarative ekibens with repeated named volumes, confirm volume contents survive guest destruction, fresh guests, and same-name appliance version upgrades while ordinary guest filesystem changes do not, and verify that different appliance names do not share volume state.

### Validating the archive test with networking disabled

The export phase needs the `alpine:latest` image cache on its first run. Warm the default ekiben store's cache once with networking available:

```bash
cargo test -p ekiben-cli --test archive -- --ignored --test-threads=1
```

Then disable host networking for the test process and run the same test again. The export uses the warmed cache, while the import phase always points `XDG_DATA_HOME`, `XDG_CACHE_HOME`, and `HOME` at new temporary locations with no existing OCI cache, offline-image cache, or sandbox state. For example, using a network namespace with no interfaces while preserving the invoking user and its `HOME`:

```bash
sudo unshare -n -- runuser -u "$USER" -- env HOME="$HOME" \
  cargo test -p ekiben-cli --test archive -- --ignored --test-threads=1
```

Use the same `HOME` and, if set, the same `XDG_DATA_HOME` as the warm run. Any equivalent isolation that disables outbound networking while preserving `/dev/kvm` access works as well. The test also passes unreachable proxy variables to the archive import/run process so any accidental registry request fails instead of silently pulling.

### Manual interactive terminal check

Run an interactive Alpine shell from a real terminal:

```bash
cargo run -p ekiben-cli -- run -it alpine:latest -- /bin/sh
```

1. Confirm the shell prompt renders and type `echo hello`; verify local echo and command output work.
2. Run `stty size`, resize the host terminal, run `stty size` again, and verify the reported rows and columns track the resize.
3. Run `sleep 600`, press Ctrl+C, and verify the guest shell returns to a prompt without the host terminal or ekiben exiting. Then run `exit 42` and verify the host command exits with status `42` and normal terminal echo/cursor behavior is restored.
4. Start a full-screen TUI with `top` (BusyBox `top` is included in Alpine) or `vi /tmp/test`, exercise arrow keys and screen redraws while resizing the terminal, and quit back to the shell.
5. Start the shell again, then from another terminal send `SIGTERM` to the `ekiben` process. Verify the command exits with status `143`, the host terminal is restored, and no sandbox process remains running.
6. Trigger an error path with an invalid guest command under `-it`, then verify the host terminal is still restored to normal echo and line discipline.
