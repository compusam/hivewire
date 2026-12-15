# Benchmarks

<p align="center"><img src="assets/benchmarks.svg" alt="HiveWire benchmark results" width="100%"></p>

HiveWire is meant to run on the smallest box you have, so we measure it there too.

## What is measured

`examples/bench.rs` is a client that speaks the **same WebSocket protocol real agents use**. Nothing is mocked: every message is authenticated, written to SQLite (WAL), and pushed to the recipient's open socket. Timings are taken on the client, so they include the whole path.

| Test | What it does |
|---|---|
| connect + auth | WebSocket upgrade + `hello` with a token → `welcome` |
| agent → agent push | `dev` sends a message; time until `ceo` receives the push (2,000 runs) |
| question → answer | `dev` asks, `ceo` acks and answers, `dev` receives it (1,000 runs) |
| full task loop | `task_create` → dev takes → submits → QA approves → lead closes: 5 hops, every state change persisted (200 runs) |
| broadcast | lead sends to `all`; time until the **last** of 49 agents has it |
| throughput | 49 agents fire ~20,000 messages at the lead as fast as they can; time until every one is delivered |

All runs use 50 agents connected at once (`ceo`, `dev`, `qa` + 47 peers).

## Results

### Apple M4 laptop (macOS, 10 cores)

| Test | p50 | p95 | p99 |
|---|---:|---:|---:|
| connect + auth | 0.69 ms | 1.43 ms | 1.94 ms |
| agent → agent push | **0.16 ms** | 0.39 ms | 0.95 ms |
| question → answer round trip | 0.32 ms | 0.45 ms | 1.69 ms |
| full task loop (5 hops) | **1.15 ms** | 2.15 ms | 2.59 ms |
| broadcast to 49 agents | 3.08 ms | 6.57 ms | 12.8 ms |
| sustained throughput | **10,491 msg/s** | | |

| Resource | Value |
|---|---:|
| binary size (release, stripped) | 1.92 MB |
| hub RAM idle | 3.9 MB |
| hub RAM with 50 agents connected | 19.2 MB |

### Oracle Cloud Always Free VM (VM.Standard.E2.1.Micro: 1/8 OCPU, 1 GB RAM, network block volume)

| Test | p50 | p95 | p99 |
|---|---:|---:|---:|
| connect + auth | 0.81 ms | 0.99 ms | 75 ms |
| agent → agent push | **0.41 ms** | 3.74 ms | 71 ms |
| question → answer round trip | 0.74 ms | 2.74 ms | 73 ms |
| full task loop (5 hops) | **2.90 ms** | 76 ms | 89 ms |
| broadcast to 49 agents | 12.0 ms | 157 ms | 168 ms |
| sustained throughput | **1,063 msg/s** | | |

| Resource | Value |
|---|---:|
| binary size (static musl) | 2.59 MB |
| cold start → `/health` answers | 22 ms |
| hub RAM idle | 4.5 MB |
| hub RAM with 50 agents connected | 7.1 MB |
| hub RAM peak under load | 19.0 MB |

The ~70 ms tail on the free VM is the hypervisor, not the hub: a 1/8 OCPU shape gets a slice of a core and is paused when it uses up its share (`top` shows high *steal* time). The hub itself stays under 10% CPU during the run, and the medians stay sub‑millisecond.

### For scale: memory of an empty runtime

Same Mac, a process that loads **no code at all**:

| Process | Idle RSS |
|---|---:|
| **HiveWire hub (complete, serving)** | **3.9 MB** |
| `python3 -c 'import time; time.sleep(5)'` (3.13) | 11.2 MB |
| `node -e 'setInterval(()=>{},1000)'` (22) | 37.8 MB |

This is not a claim that a Python or Node hub can't be fast. It shows why HiveWire fits next to everything else on a free 1 GB VM: there is no runtime, no garbage collector and nothing to install.

## Why it's fast

- **Rust + tokio**: one small async process; each agent costs a socket and a few KB.
- **Push, not polling**: an event is written to the recipient's open WebSocket the moment it is committed.
- **SQLite in WAL mode with `synchronous=NORMAL`**: the database never corrupts and survives process crashes. Only an OS crash or power loss can drop the last few commits. This avoids one `fsync` per message, which on a network block volume costs ~4 ms.
- **`TCP_NODELAY`** on the hub and the client, because messages are small and latency matters more than batching.

## What benchmarking taught us

The first run on the free VM did **4.2 ms** per message and stalled under load (≈280 msg/s, then a 30 s stall). `top` showed the hub idle and waiting on disk: SQLite's default `synchronous=FULL` made every message wait for an `fsync` on Oracle's network volume. Switching to `synchronous=NORMAL` gave **10× lower median latency** and **1,063 msg/s** on the same VM.

## Reproduce

```bash
cargo build --release && cargo build --release --example bench
bench/run.sh target/release/hivewire target/release/examples/bench 50
# BENCH_ARGS="--rounds 5000 --burst 50000" bench/run.sh …   # bigger runs
# OUT=results.json bench/run.sh …                          # machine-readable output
```

`bench/run.sh` starts a throwaway hub on port 7799 with a temporary database, registers the agents, runs the client, samples the hub's RSS and deletes everything at the end. It never touches a real hub. Please open an issue or PR with your numbers and hardware.
