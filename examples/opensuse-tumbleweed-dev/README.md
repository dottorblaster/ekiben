# openSUSE Tumbleweed development shell

This appliance provides a Bash development shell on openSUSE Tumbleweed with a
C/C++ toolchain, `make`, `pkg-config`, `git`, and CA certificates installed.

The upstream `opensuse/tumbleweed:latest` image does not include that
development tooling, so the adjacent `Containerfile` adds it.

## Build the OCI image

Build and publish the image to an OCI registry that ekiben can pull from. The
manifest expects `localhost:5000/ekiben/opensuse-dev:latest`; update
`[system].image` in `Appliance.toml` if you use a different registry. The
export path uses anonymous registry authentication, so the registry must allow
anonymous pulls.

```bash
podman build --platform linux/amd64 \
  -t localhost:5000/ekiben/opensuse-dev:latest \
  examples/opensuse-tumbleweed-dev
podman push localhost:5000/ekiben/opensuse-dev:latest
```

Any OCI image builder that produces a `linux/amd64` image and pushes it to an
accessible registry works; Docker or Podman is not required at ekiben runtime.

## Run the image and manifest appliance

Build the CLI from the repository root:

```bash
cargo build --release -p ekiben-cli
```

Start an interactive development shell directly from the published image:

```bash
target/release/ekiben run -it localhost:5000/ekiben/opensuse-dev:latest -- /bin/bash
```

Export the image to an offline archive and run it later:

```bash
target/release/ekiben export localhost:5000/ekiben/opensuse-dev:latest opensuse-dev.msb
target/release/ekiben run -it --archive opensuse-dev.msb -- /bin/bash
```

Build the manifest-defined appliance:

```bash
target/release/ekiben build -f examples/opensuse-tumbleweed-dev/Appliance.toml --output ./opensuse-dev
./opensuse-dev -c 'gcc --version'
```

The built appliance is non-interactive. Use `ekiben run -it` with the image or
`ekiben run --archive` with the archive for an interactive development shell.
