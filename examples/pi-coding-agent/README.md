# Pi coding agent

This appliance runs the Pi coding agent from a Debian-based Node.js image. It
mounts the current working directory at `/workspace` and persists Pi's agent
directory at `/root/.pi/agent` in a named volume so sessions survive fresh
guest boots.

```toml
[ekiben]
name = "pi-coding-agent"
version = "0.1.0"

[system]
image = "localhost:5000/ekiben/pi-coding-agent:latest"

[workload]
entrypoint = "/usr/local/bin/pi"

[resources]
cpus = 2
memory_mib = 2048

[workspace]
source = "cwd"
target = "/workspace"
mode = "rw"

[[volumes]]
name = "sessions"
target = "/root/.pi/agent"
```

No credentials, API keys, personal agent configuration, or host home directory
mounts are embedded in the image or manifest. The session volume is created
empty on first use; authenticate and configure Pi inside the guest at runtime.

## OCI image

Pi's current official installation instructions publish a managed installer at
`curl -fsSL https://pi.dev/install.sh | sh` and document direct npm
installation as an alternative. The installer tracks the current release, so
the adjacent `Containerfile` uses the official npm method with an explicit
compatible pin, `@earendil-works/pi-coding-agent@1.12.0`, on
`node:24-bookworm-slim`. Pi 1.12.0 requires Node.js 22.19.0 or newer.

Build and publish the image to an OCI registry that ekiben can pull from. The
manifest expects `localhost:5000/ekiben/pi-coding-agent:latest`; update
`[system].image` in `Appliance.toml` if you use a different registry. The
export path uses anonymous registry authentication, so the registry must allow
anonymous pulls.

```bash
podman build --platform linux/amd64 \
  -t localhost:5000/ekiben/pi-coding-agent:latest \
  examples/pi-coding-agent
podman push localhost:5000/ekiben/pi-coding-agent:latest
```

Any OCI image builder that produces a `linux/amd64` image and pushes it to an
accessible registry works; Docker or Podman is not required at ekiben runtime.

## Run the image and manifest appliance

Build the CLI from the repository root:

```bash
cargo build --release -p ekiben-cli
```

Build the manifest-defined appliance. The resulting executable embeds the
image, mounts its runtime working directory into `/workspace`, and keeps the
named session volume across runs:

```bash
target/release/ekiben build -f examples/pi-coding-agent/Appliance.toml --output ./pi-coding-agent
cd /path/to/project
/path/to/pi-coding-agent -p 'summarize this repository'
```

The built appliance is non-interactive and forwards its arguments to `pi`. Use
`-p` for print mode or otherwise supply non-interactive Pi arguments.

Run Pi directly from the published image with an interactive terminal:

```bash
target/release/ekiben run -it localhost:5000/ekiben/pi-coding-agent:latest -- /usr/local/bin/pi
```

Export the image to an offline archive and run it later:

```bash
target/release/ekiben export localhost:5000/ekiben/pi-coding-agent:latest pi-coding-agent.msb
target/release/ekiben run -it --archive pi-coding-agent.msb -- /usr/local/bin/pi
```

`ekiben run` with an image or `--archive` does not load `Appliance.toml`, so
its workspace mount and persistent session volume apply only to the built
appliance. Also, the current built-executable launch path is non-interactive;
interactive TUI use requires a TTY-capable bundled launch or the direct
`ekiben run -it` image/archive path.
