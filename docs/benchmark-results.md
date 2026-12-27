# Appliance benchmark results

Generated: `2026-12-27T17:26:45.179349+00:00`

Command: `scripts/benchmark.py --output docs/benchmark-results.json`

## Environment

- Kernel: `Linux gandalf 7.3.8-1-default #1 SMP PREEMPT_DYNAMIC Mon Dec  7 07:50:55 UTC 2026 (896cf5f) x86_64`
- Machine: `x86_64`
- CPU: Intel(R) Core(TM) i7-6700K CPU @ 4.00GHz (8 logical CPUs)
- Host memory: 50371989504 bytes
- rustc: `rustc 1.98.1 (48a229cea 2026-09-01)`
- Python: `3.13.18`
- Effective uid: `1000`

## Parameters

- Image: `alpine:latest`
- Entrypoint: `/bin/sh -c printf benchmark-ok`
- Resources: `1` vCPU, `512` MiB
- Cold iterations: `5`
- Warm iterations: `20`

## Results

| Metric | Value |
| --- | ---: |
| Executable size | 312543120 bytes |
| Extracted disk usage (allocated) | 104124416 bytes |
| Extracted disk usage (logical) | 4397541103 bytes |
| Cold start median | 3.038693 s |
| Cold start p95 | 3.303404 s |
| Warm start median | 2.405728 s |
| Warm start p95 | 2.538771 s |
| Peak host memory median (cold) | 106885120 bytes |
| Peak host memory p95 (cold) | 106975232 bytes |
| Peak host memory median (warm) | 100114432.0 bytes |
| Peak host memory p95 (warm) | 100941824 bytes |
| Peak host memory maximum | 106975232 bytes |

Raw samples are recorded in the JSON output, including cold and warm latency and
peak host memory samples. Percentiles use the nearest-rank definition.

