# Python slim

This appliance runs Python 3 from the upstream `python:3.13-slim` image.

```toml
[ekiben]
name = "python-slim"
version = "0.1.0"

[system]
image = "python:3.13-slim"

[workload]
entrypoint = "/usr/local/bin/python3"

[resources]
cpus = 1
memory_mib = 512
```

## OCI image

No `Containerfile` is required. The upstream `python:3.13-slim` image already
provides `/usr/local/bin/python3`; it is consumed directly from its OCI
registry reference.

## Build and run

Build the CLI from the repository root:

```bash
cargo build --release -p ekiben-cli
```

Run Python directly from the registry image:

```bash
target/release/ekiben run python:3.13-slim -- /usr/local/bin/python3 -c 'print("hello")'
```

Export the image to an offline archive and run it later:

```bash
target/release/ekiben export python:3.13-slim python-slim.msb
target/release/ekiben run --archive python-slim.msb -- /usr/local/bin/python3 -c 'print("hello")'
```

Build and run the manifest-defined appliance:

```bash
target/release/ekiben build -f examples/python-slim/Appliance.toml --output ./python-slim
./python-slim -c 'import sys; print(sys.version)'
```
