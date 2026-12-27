#!/usr/bin/env python3
import argparse
import datetime
import json
import math
import os
import platform
import shutil
import stat
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
CLI = REPO_ROOT / "target" / "release" / "ekiben"
IMAGE = "alpine:latest"
ENTRYPOINT = "/bin/sh"
ENTRYPOINT_ARGS = ["-c", "printf benchmark-ok"]
EXPECTED_STDOUT = "benchmark-ok"


def parse_args():
    parser = argparse.ArgumentParser(description="Benchmark a standalone ekiben appliance")
    parser.add_argument("--cold-iterations", type=int, default=5)
    parser.add_argument("--warm-iterations", type=int, default=20)
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--work-dir", type=Path)
    parser.add_argument("--keep-work-dir", action="store_true")
    parser.add_argument("--output", type=Path)
    return parser.parse_args()


def run_checked(command, cwd=None, env=None):
    result = subprocess.run(
        [str(part) for part in command],
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"command failed ({result.returncode}): {' '.join(map(str, command))}\n"
            f"stdout:\n{result.stdout}\nstderr:\n{result.stderr}"
        )
    return result


def create_measurement_env(parent):
    parent.mkdir(parents=True, exist_ok=True)
    bin_dir = parent / "x"
    bin_dir.mkdir()
    return {
        "HOME": str(parent / "h"),
        "XDG_DATA_HOME": str(parent / "d"),
        "XDG_CACHE_HOME": str(parent / "c"),
        "PATH": str(bin_dir),
        "HTTP_PROXY": "http://127.0.0.1:1",
        "HTTPS_PROXY": "http://127.0.0.1:1",
        "ALL_PROXY": "http://127.0.0.1:1",
    }


def build_appliance(work_dir, skip_build):
    if not skip_build:
        run_checked(["cargo", "build", "--release", "-p", "ekiben-cli", "--locked"], cwd=REPO_ROOT)
    if not CLI.is_file():
        raise RuntimeError(f"missing release CLI at {CLI}")
    app = work_dir / "app"
    build_dir = work_dir / "b"
    build_dir.mkdir(mode=0o700)
    build_env = os.environ.copy()
    build_env["HOME"] = str(build_dir / "h")
    build_env["XDG_DATA_HOME"] = str(build_dir / "d")
    build_env["XDG_CACHE_HOME"] = str(build_dir / "c")
    build_env.pop("MSB_PATH", None)
    build_env.pop("MSB_LIBKRUNFW_PATH", None)
    command = [
        CLI,
        "build",
        "--image",
        IMAGE,
        "--entrypoint",
        ENTRYPOINT,
        "--arg",
        ENTRYPOINT_ARGS[0],
        "--arg",
        ENTRYPOINT_ARGS[1],
        "--cpus",
        "1",
        "--memory",
        "512",
        "--output",
        app,
    ]
    run_checked(command, env=build_env)
    shutil.rmtree(build_dir, ignore_errors=True)
    if not app.is_file() or not os.access(app, os.X_OK):
        raise RuntimeError(f"built appliance is missing or not executable: {app}")
    return app


def run_measured(app, env, cwd, output_dir):
    stdout_path = output_dir / "stdout"
    stderr_path = output_dir / "stderr"
    started = time.perf_counter()
    with stdout_path.open("wb") as stdout_file, stderr_path.open("wb") as stderr_file:
        process = subprocess.Popen(
            [str(app)],
            cwd=cwd,
            env=env,
            stdout=stdout_file,
            stderr=stderr_file,
        )
        _, status, rusage = os.wait4(process.pid, 0)
        elapsed = time.perf_counter() - started
        process.returncode = os.waitstatus_to_exitcode(status)
    stdout = stdout_path.read_text(errors="replace")
    stderr = stderr_path.read_text(errors="replace")
    if process.returncode != 0 or stdout != EXPECTED_STDOUT:
        raise RuntimeError(
            f"appliance run failed: exit={process.returncode} stdout={stdout!r} stderr={stderr!r}"
        )
    return elapsed, rusage.ru_maxrss * 1024


def disk_usage(path):
    allocated = 0
    logical = 0
    if not path.exists():
        return allocated, logical
    pending = [path]
    while pending:
        current = pending.pop()
        metadata = os.lstat(current)
        allocated += metadata.st_blocks * 512
        logical += metadata.st_size
        if stat.S_ISDIR(metadata.st_mode):
            with os.scandir(current) as entries:
                for entry in entries:
                    pending.append(Path(entry.path))
    return allocated, logical


def summarize(values):
    ordered = sorted(values)
    rank = max(0, min(len(ordered) - 1, math.ceil(0.95 * len(ordered)) - 1))
    return {
        "n": len(ordered),
        "min": ordered[0],
        "median": statistics.median(ordered),
        "p95": ordered[rank],
        "max": ordered[-1],
    }


def cpu_model():
    try:
        for line in Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return platform.processor() or "unknown"


def memory_total_bytes():
    for line in Path("/proc/meminfo").read_text().splitlines():
        if line.startswith("MemTotal:"):
            return int(line.split()[1]) * 1024
    return 0


def rustc_version():
    try:
        result = subprocess.run(["rustc", "--version"], capture_output=True, text=True)
    except OSError:
        return "unknown"
    return result.stdout.strip() if result.returncode == 0 else "unknown"


def metadata(command_line):
    return {
        "generated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "command": command_line,
        "kernel": " ".join(os.uname()),
        "machine": platform.machine(),
        "cpu_model": cpu_model(),
        "cpu_count": os.cpu_count(),
        "memory_total_bytes": memory_total_bytes(),
        "python": platform.python_version(),
        "rustc": rustc_version(),
        "uid": os.geteuid(),
    }


def markdown_report(result):
    lines = [
        "# Appliance benchmark results",
        "",
        f"Generated: `{result['metadata']['generated_at']}`",
        "",
        f"Command: `{result['metadata']['command']}`",
        "",
        "## Environment",
        "",
        f"- Kernel: `{result['metadata']['kernel']}`",
        f"- Machine: `{result['metadata']['machine']}`",
        f"- CPU: {result['metadata']['cpu_model']} ({result['metadata']['cpu_count']} logical CPUs)",
        f"- Host memory: {result['metadata']['memory_total_bytes']} bytes",
        f"- rustc: `{result['metadata']['rustc']}`",
        f"- Python: `{result['metadata']['python']}`",
        f"- Effective uid: `{result['metadata']['uid']}`",
        "",
        "## Parameters",
        "",
        f"- Image: `{IMAGE}`",
        f"- Entrypoint: `{ENTRYPOINT} {' '.join(ENTRYPOINT_ARGS)}`",
        "- Resources: `1` vCPU, `512` MiB",
        f"- Cold iterations: `{result['measurements']['cold_start_seconds']['n']}`",
        f"- Warm iterations: `{result['measurements']['warm_start_seconds']['n']}`",
        "",
        "## Results",
        "",
        "| Metric | Value |",
        "| --- | ---: |",
        f"| Executable size | {result['measurements']['executable_size_bytes']} bytes |",
        "| Extracted disk usage (allocated) | "
        f"{result['measurements']['extracted_disk_usage_bytes']['total_allocated']} bytes |",
        "| Extracted disk usage (logical) | "
        f"{result['measurements']['extracted_disk_usage_bytes']['total_logical']} bytes |",
        f"| Cold start median | {result['measurements']['cold_start_seconds']['median']:.6f} s |",
        f"| Cold start p95 | {result['measurements']['cold_start_seconds']['p95']:.6f} s |",
        f"| Warm start median | {result['measurements']['warm_start_seconds']['median']:.6f} s |",
        f"| Warm start p95 | {result['measurements']['warm_start_seconds']['p95']:.6f} s |",
        "| Peak host memory median (cold) | "
        f"{result['measurements']['peak_host_memory_bytes']['cold']['median']} bytes |",
        "| Peak host memory p95 (cold) | "
        f"{result['measurements']['peak_host_memory_bytes']['cold']['p95']} bytes |",
        "| Peak host memory median (warm) | "
        f"{result['measurements']['peak_host_memory_bytes']['warm']['median']} bytes |",
        "| Peak host memory p95 (warm) | "
        f"{result['measurements']['peak_host_memory_bytes']['warm']['p95']} bytes |",
        "| Peak host memory maximum | "
        f"{result['measurements']['peak_host_memory_bytes']['overall_max']} bytes |",
        "",
        "Raw samples are recorded in the JSON output, including cold and warm latency and",
        "peak host memory samples. Percentiles use the nearest-rank definition.",
        "",
    ]
    return "\n".join(lines)


def main():
    if os.geteuid() == 0:
        raise SystemExit("benchmark must run as an unprivileged user, not root")
    if not Path("/dev/kvm").exists() or not os.access("/dev/kvm", os.R_OK | os.W_OK):
        raise SystemExit("/dev/kvm must be readable and writable by the invoking user")
    if arguments.cold_iterations < 1 or arguments.warm_iterations < 1:
        raise SystemExit("iteration counts must be positive")

    home = Path.home()
    if arguments.work_dir:
        work_dir = arguments.work_dir.resolve()
        if work_dir.exists():
            raise SystemExit(f"work directory already exists: {work_dir}")
        work_dir.mkdir(mode=0o700, parents=True)
    else:
        work_dir = Path(tempfile.mkdtemp(prefix="eb", dir=home))
        os.chmod(work_dir, 0o700)

    try:
        app = build_appliance(work_dir, arguments.skip_build)
        executable_size = app.stat().st_size
        cwd = work_dir / "w"
        cwd.mkdir()

        cold_latencies = []
        cold_memory = []
        warm_env = None
        data_usage = (0, 0)
        cache_usage = (0, 0)
        for index in range(arguments.cold_iterations):
            env_dir = work_dir / f"c{index}"
            env = create_measurement_env(env_dir)
            elapsed, memory = run_measured(app, env, cwd, work_dir)
            cold_latencies.append(elapsed)
            cold_memory.append(memory)
            if index == 0:
                warm_env = env
                data_usage = disk_usage(env_dir / "d")
                cache_usage = disk_usage(env_dir / "c")
            else:
                shutil.rmtree(env_dir, ignore_errors=True)

        warm_latencies = []
        warm_memory = []
        for _ in range(arguments.warm_iterations):
            elapsed, memory = run_measured(app, warm_env, cwd, work_dir)
            warm_latencies.append(elapsed)
            warm_memory.append(memory)

        result = {
            "metadata": metadata(" ".join(sys.argv)),
            "parameters": {
                "image": IMAGE,
                "entrypoint": ENTRYPOINT,
                "entrypoint_args": ENTRYPOINT_ARGS,
                "cpus": 1,
                "memory_mib": 512,
                "cold_iterations": arguments.cold_iterations,
                "warm_iterations": arguments.warm_iterations,
            },
            "measurements": {
                "executable_size_bytes": executable_size,
                "extracted_disk_usage_bytes": {
                    "data_home_allocated": data_usage[0],
                    "data_home_logical": data_usage[1],
                    "cache_home_allocated": cache_usage[0],
                    "cache_home_logical": cache_usage[1],
                    "total_allocated": data_usage[0] + cache_usage[0],
                    "total_logical": data_usage[1] + cache_usage[1],
                },
                "cold_start_seconds": summarize(cold_latencies),
                "warm_start_seconds": summarize(warm_latencies),
                "peak_host_memory_bytes": {
                    "cold": summarize(cold_memory),
                    "warm": summarize(warm_memory),
                    "overall_max": max(cold_memory + warm_memory),
                },
            },
            "samples": {
                "cold_start_seconds": cold_latencies,
                "warm_start_seconds": warm_latencies,
                "cold_peak_host_memory_bytes": cold_memory,
                "warm_peak_host_memory_bytes": warm_memory,
            },
        }
        if arguments.output:
            arguments.output.write_text(json.dumps(result, indent=2) + "\n")
        print(markdown_report(result))
    finally:
        if arguments.keep_work_dir:
            print(f"kept work directory: {work_dir}", file=sys.stderr)
        else:
            shutil.rmtree(work_dir, ignore_errors=True)


if __name__ == "__main__":
    arguments = parse_args()
    main()
