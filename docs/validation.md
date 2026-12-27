# Validation and benchmark procedure

This document describes how to run the end-to-end appliance validation suite
and the lightweight benchmark harness on a clean Linux workstation, and records
the measurements from the reference run in `docs/benchmark-results.md` and
`docs/benchmark-results.json`.

## Prerequisites

- Linux x86_64 with hardware virtualization.
- A non-root user with read/write access to `/dev/kvm`:
  ```bash
  test -r /dev/kvm && test -w /dev/kvm
  ```
- Rust stable with the 2024 edition, `cc`, `make`, and network access to
  crates.io and an OCI registry for the first `alpine:latest` pull.
- The vendored runtime archive at
  `vendor/runtime/microsandbox-linux-x86_64-v0.8.7.tar.gz`.
- Python 3 for the benchmark harness.
- No system `msb`, `libkrunfw`, Docker daemon, or Podman daemon is required.
  The validation launch environment clears `PATH` and uses a fresh private
  `XDG_DATA_HOME`, `XDG_CACHE_HOME`, and `HOME`, so preinstalled runtimes or
  container runtimes cannot satisfy the launch.
- Keep the temporary storage directories short. Microsandbox derives Unix
  domain socket paths from the runtime home, and Linux limits socket paths to
  fewer than 108 bytes. The validation and benchmark scripts create short
  directories directly under `$HOME` and remove them after use.

## Ordinary unit tests

These tests do not require `/dev/kvm` or registry access:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

KVM-dependent tests are kept separate as ignored Rust integration tests. They
are not run by the ordinary `cargo test --workspace` invocation.

## KVM-dependent end-to-end validation

Run the standalone appliance validation suite from the repository root:

```bash
cargo test -p ekiben-cli --test e2e_validation --locked -- --ignored --test-threads=1
```

The suite builds a standalone executable appliance from a manifest containing a
read-write workspace and named persistent volume, then verifies:

- standalone executable construction and executable permissions
- rootless execution by an unprivileged effective uid
- launch without a preinstalled Microsandbox runtime using an empty `PATH`
- launch with no Docker or Podman available in the launch environment
- cold start with empty `XDG_DATA_HOME`, `XDG_CACHE_HOME`, and `HOME`
- warm start with the provisioned runtime and offline image cache reused
- offline guest provisioning from the embedded image archive with unreachable
  proxy settings
- independent concurrent guest executions and isolated writable guest state
- guest exit code propagation
- read-write workspace sharing and guest workdir selection
- persistence of the named volume across fresh guest root filesystems
- sandbox cleanup after normal runs and after `SIGTERM` during execution

The existing hardware and integration tests can also be run on the same machine:

```bash
cargo test --workspace --locked -- --ignored --test-threads=1
```

## Benchmark harness

Build the release CLI and run the benchmark with repeated cold and warm
measurements:

```bash
python3 scripts/benchmark.py \
  --cold-iterations 5 \
  --warm-iterations 20 \
  --output docs/benchmark-results.json \
  > docs/benchmark-results.md
```

The build phase requires registry access for the first `alpine:latest` pull.
Cold and warm executions use the standalone appliance built with the embedded
offline image archive; their launch environments have fresh or reused private
XDG directories and unreachable proxy settings.

The harness measures:

- executable size: byte size of the standalone appliance
- extracted disk usage: recursive allocated block usage and logical size of the
  private runtime and cache directories after the first cold start
- cold start latency: wall time for the first run with empty XDG directories,
  including embedded runtime provisioning and offline archive import
- warm start latency: wall time for repeated runs using the existing runtime
  and cache
- peak host memory usage: `ru_maxrss` from `wait4` for each appliance process
  tree

The harness reports the median and nearest-rank p95 for cold latency, warm
latency, and peak host memory, plus minimum and maximum values. Raw samples are
written to the JSON output. Use `--skip-build` to reuse an already built release
CLI, `--work-dir PATH` to choose a short temporary directory, or
`--keep-work-dir` to preserve the generated appliance and stores for inspection.

## Recorded results

`docs/benchmark-results.md` and `docs/benchmark-results.json` contain the actual
output from running the harness on this workstation on 2026-12-27 with the
command shown above. They are reference measurements, not synthetic targets.
Rerun the same commands on the workstation under test for local results.
