This project is a Rust-based compiler for self-contained,
executable microVM appliances.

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
