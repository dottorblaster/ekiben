This project is a Rust-based compiler for self-contained,
executable microVM ekibens.

The goal is to turn an arbitrary Linux OCI image and an
arbitrary executable workload into a single distributable
native executable.

The resulting executable must support rootless execution,
offline provisioning, and hardware-backed isolation.

Initial target: Linux x86_64 with KVM.

Use Microsandbox as the microVM runtime.

Architecture principles:

- Keep the implementation small and idiomatic.
- Prefer existing upstream functionality.
- Do not implement virtualization primitives ourselves.
- Do not introduce harness-specific logic.
- Do not require Docker or Podman at runtime.
- Do not require root privileges or privileged daemons.
- Never automatically escalate privileges.
- Follow the XDG Base Directory specification.
- Avoid speculative abstractions.
- Prefer explicit errors over silent fallbacks.
- Never assume an upstream API exists. Inspect the actual
  dependency source or official documentation first.
- Pin compatible dependency versions and commit Cargo.lock.

Use stable Rust, anyhow, clap, tokio and tracing where
appropriate. Additional dependencies must be justified.

For every task:

- Inspect the existing repository before making changes.
- Implement only the requested scope.
- Include relevant tests.
- Run cargo fmt, cargo clippy and cargo test.
- Do not claim hardware-dependent tests passed if KVM
  is unavailable.
- Report implementation decisions and unresolved issues.
- Do not implement subsequent tasks.
- Do not commit changes automatically.

## Build-time provisioning

Ekiben performs all application provisioning at build time.

The resulting executable must contain a fully provisioned
guest filesystem, including system dependencies, the
installed harness and its configuration.

The runtime must never:

- Install application dependencies.
- Execute provisioning scripts.
- Download the harness.
- Pull missing OCI images.
- Require an external container builder.

Runtime extraction and local snapshot import are allowed.

Keep build-time definitions separate from EkibenManifest,
which describes runtime execution only.

System setup and harness installation must execute inside
the temporary build microVM, never on the host.

Never expose host workspaces, credentials, persistent
volumes or inherited environment variables to build
sandboxes implicitly.

Keep Ekiben independent from specific Linux distributions,
package managers and agent harnesses.

Preserve compatibility with existing Ekiben.toml files
and executable bundles.

Inspect the pinned Microsandbox SDK source before using
its APIs. Do not invent methods or assume behavior.

Keep changes scoped to the requested task. Run formatting,
clippy and relevant tests. Explicitly report any tests
that could not run because KVM was unavailable.

Do not commit changes automatically.
