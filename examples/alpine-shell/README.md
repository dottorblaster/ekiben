# Alpine interactive shell

This appliance starts an interactive BusyBox `/bin/sh` from the upstream
`alpine:latest` image.

```toml
[ekiben]
name = "alpine-shell"
version = "0.1.0"

[system]
image = "alpine:latest"

[workload]
entrypoint = "/bin/sh"

[resources]
cpus = 1
memory_mib = 512
```

## OCI image

No `Containerfile` is required. The upstream `alpine:latest` image already
provides `/bin/sh`; it is consumed directly from its OCI registry reference.

## Build and run

Build the CLI from the repository root:

```bash
cargo build --release -p ekiben-cli
```

Run an interactive shell directly from the registry image:

```bash
target/release/ekiben run -it alpine:latest -- /bin/sh
```

Export the image to an offline archive and run it interactively later:

```bash
target/release/ekiben export alpine:latest alpine-shell.msb
target/release/ekiben run -it --archive alpine-shell.msb -- /bin/sh
```

Build the manifest-defined appliance:

```bash
target/release/ekiben build -f examples/alpine-shell/Appliance.toml --output ./alpine-shell
./alpine-shell -c 'uname -a'
```

The built appliance is non-interactive. Use `ekiben run -it` with an image or
`ekiben run --archive` with an archive for an interactive terminal session.
