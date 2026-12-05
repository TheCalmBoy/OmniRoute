# OmniRoute Performance Investigation Report

**Prepared for:** a fresh-eyes agent (user wants a second perspective)
**Date:** 2026-12-05
**Author:** Hermes agent (previous context window) — see Caveats for what was verified vs assumed

---

## 1. The user's problem, in their words

> "my omniorute is soo laggy even when i have lots of spare resoruces it could use?
> it lags and gives 503 meanwhile i have 6gb of free ram and my cpu is not being used at all
> and when trying to open its dashboard i get Server is unreachable. Reconnecting..."

Their real usage: OmniRoute is the local router that a fleet of Hermes/Pi coding agents
calls through (up to 32 concurrent subagents), backed by many provider accounts
(OpenRouter, Codex, etc.) with per-account API keys and per-account proxies, error-tolerant
routing, and compression enabled.

Goal: keep OmniRoute fast/cheap. The user is hostile to CPU/latency overhead and cares
most about RAM and CPU, not latency.

---

## 2. The live process (verified, read-only)

| Fact | Value |
|---|---|
| PID | 902059 |
| Binary | `/usr/bin/node` running `~/.bun/install/global/node_modules/omniroute/bin/omniroute.mjs` |
| Version | reports `omniroute (v16.4.2)` |
| Runtime | Node v26.7.0, **bun-installed global package** (not a repo checkout, not a systemd unit) |
| Port | 127.0.0.1:20128 (responds; /health 404, /v1/models 401) |
| Uptime at sample time | 5h43m |
| Threads | 14 |
| FDs / sockets | 55 / 13 |
| Host | 8 cores, 11.6 GB RAM, 11.6 GB zram swap (**9.8 GB swap used**) |
| Data dir | `~/.omniroute` = **3.1 GB** |

Memory snapshot (VmHWM = peak, VmRSS = current, Anonymous = private dirty heap):

| Metric | MB |
|---|---|
| Peak RSS (VmHWM) | **2,033** |
| Current RSS | **1,192** |
| Anonymous (heap) | 1,161 |
| VmData (committed) | 3,043 |
| VmSwap | 280 |

CPU: 34.4% sustained while "idle" over the 5h43m uptime.

40 Hz x 40s RSS sample (MB):

```
811 636 636 636 636 637 637 491 491 ... 491 455 455 ... 455 447 447
```

Interpretation: RSS **falls over time** (811 → 447), not grows. The earlier "690 MB sawtooth
climbing then dropping every ~15s" was observed in an earlier sample window; in this sample the
process was draining (post-burst). Either way the headline is: **RSS oscillates hundreds of MB**
under real traffic. The dashboard 503/unreachable happens during the high-water marks.

Latency baseline when healthy: 2–3 ms; measured 2.5–4.2 s outliers during high-water windows.

---

## 3. What was tried and what the measurements showed

### 3a. napi-rs hybrid (port hot compression functions to Rust)

Ported `applyLiteCompression`, `estimateCompressionTokens`, `encodedStringLength` from TS to
Rust via fast-anything. Measured on 400 real recorded bodies (median 135 KB, p90 402 KB,
max 495 KB, 70.7 MB total), 1200 calls:

| Metric | TS | Rust | Δ |
|---|---|---|---|
| CPU per call | 4,067 µs | 6,151 µs | **+51% worse** |
| RSS growth | +0.1 MB | +1.9 MB | no benefit |
| Heap growth | +0.4 MB | +0.3 MB | tie |
| Output | identical | identical | ✅ |

The napi serde boundary walks each 135–495 KB body into a `serde_json::Value` tree and back.
At these body sizes the copy tax exceeds the string-work savings. `encodedStringLength`
(string→number) won 1.6×; body-in/body-out functions always lost. **Decision: napi path reverted**
(commit `b4319380` on branch `hybrid/native-hotpath` of repo `TheCalmBoy/OmniRoute`).

### 3b. Was the Rust port correct?

Yes — functionally. Replaying all 400 recorded calls and diffing every field:

```
matched: 77   mismatched: 323
fields that differ: stats.timestamp = 323   (only)
```

The `fast-anything verify` harness fails 401/500 because it compares `stats.timestamp` against
a value frozen at record time; a live `Date.now()` can never equal a frozen one. The verifier
needs to mask `stats.timestamp` or inject a fixed clock. Bodies, tokens, savingsPercent,
techniquesUsed, mode all match exactly. An independent side-by-side parity test on 5
representative bodies passed 5/5.

### 3c. Compression is NOT the leak

Critical finding: running the real traffic through the pipeline, compression caused only
**0.4 MB heap growth over 1200 calls**. Compression does not produce the hundreds-of-MB
oscillation. We were optimizing the wrong subsystem.

---

## 4. Strongest lead so far (NOT yet proven)

`~/.omniroute/call_logs/` contains **1.6 GB across ~10,001 files** in per-date dirs:
- `2026-12-05/` = 1.03 GB in directory entries
- `2026-12-04/` = 255 KB directory entries
- plus `db_backups/` = 1.1 GB, `storage.sqlite` = 378 MB (+12 MB WAL)

That 10,001 count is suspiciously round. Hypothesis (unverified): some retention/rotation
job caps files at 10k but they are written and re-read under load. No evidence yet that the
*app* scans this dir into memory at startup — the `call_logs` grep hits in `src/` and
`open-sse/` mostly refer to the **SQLite table**, not these JSON artifact files. `db-backups`
and `provider-stats` routes explicitly note "the full row set is never fully buffered".

The one unbounded `push()` found — `eventHistoryBacklog` in `src/server/ws/liveServer.ts:462` —
is already capped (`shift()` at line 464, `BACKLOG_MAX`).

**Conclusion: no single obvious unbounded cache identified in static reading. The heap growth
mechanism is still unknown.**

---

## 5. Open hypotheses for the memory oscillation (unranked, unproven)

1. **Streaming response accumulation** under 32 concurrent agentic requests. Not yet examined.
2. **The model-catalog / free-lane refresh** — boot log showed 9,729 rows fetched from
   `models.dev` plus an opencode free-lane directory (110 ids). If these are cached in multiple
   structures or refreshed into new objects without dropping old ones, that's hundreds of MB.
   Not yet examined.
3. **Per-request artifact buffering** — `call_logs` JSON files (10k files, 1.6 GB on disk).
   Unknown whether any of this is read into memory.
4. **Provider account/proxy pools** — many accounts x proxies; not yet examined for cache growth.
5. **V8 heap fragmentation** on a long-lived process with mixed body sizes. Would produce RSS
   oscillation without a logic bug. Cheap to test: restart with a heap cap.
6. **zram pressure** — 9.8 GB swap used on a 11.6 GB host. The whole host is memory-starved,
   not just OmniRoute. The 503s may partly be the kernel thrashing zram during GC pauses.

---

## 6. Recommended next steps (in order)

1. **Heap snapshot of the live process** (read-only). Either:
   - Attach and trigger `--inspect` heap profiling without restart, or
   - Ask the user to run with `NODE_OPTIONS='--inspect'` or add a `/heap-snapshot` admin route,
     then inspect with Chrome DevTools to see what dominates the heap by object class.
   - This is the single highest-value diagnostic and has not been done.
2. **Test hypothesis 6 first — it's free.** The host has 9.8 GB swap used. Confirm whether the
   503s correlate with zram thrash vs app logic. `vmstat 1` or reading `/proc/vmstat` during load.
3. **If a snapshot isn't possible**, add a cheap in-process diagnostic (the user said they'd
   accept code changes): an admin route reporting `process.memoryUsage()`,
   `process.getHeapStatistics()`, and the size/count of the top in-memory caches. The repo
   already has similar health routes to model from.
4. **Do NOT resume the Rust rewrite.** User's own measurements (napi +51% CPU, 0 RAM gain) and
   their own original plan ("no need for a full Rust rewrite") argue against it. A Rust rewrite
   would also lose the GC sawtooth symptom — no GC means silent growth to OOM instead of
   recoverable pauses.
5. **Cheap mitigation regardless of root cause:** cap the heap so GCs are small and frequent
   instead of multi-GB compactions. e.g. `NODE_OPTIONS='--max-old-space-size=1024
   --max-semi-space-size=64'`. Not a fix, but converts "4 s frozen pauses causing 503s" into
   "shorter pauses more often". Worth testing since a restart is needed anyway.

---

## 7. Caveats / what this report does NOT know

- The `v16.4.2` version string vs the upstream `release/v3.8.55` the user references. The user
  is running the **bun-installed global** package, not the fork under
  `~/Documents/Codex/.../omniroute-rust`. Any conclusion about "the fork's code" may not
  describe what the live process is actually running. **This should be verified first** —
  is the user's live OmniRoute the TypeScript upstream, the Rust fork, or a mix?
- The "690 MB sawtooth" claim comes from an earlier sample window; the newer sample shows a
  drain pattern. Both are consistent with GC high-water marks, but the shape is not settled.
- No heap snapshot has been taken. All memory claims are from `/proc` + smaps + external
  benchmarks, never from inside the V8 heap.
- The user's node process crashed once during this session — likely my own benchmark loops
  adding load to a host already at 9.8 GB swap. That was not OmniRoute crashing; do not treat
  it as an OmniRoute data point.
- No code changes are pending. The napi hybrid is reverted and pushed. `lite.ts` is pure TS.

---

## 8. One-line summary for the next agent

A Node-based local router under 32-concurrent-agent load on a memory-starved 8-core host
oscillates hundreds of MB of RSS and intermittently 503s the dashboard; the hot-path Rust/napi
optimization was a measured dead end (reverted), compression is exonerated (0.4 MB growth on
real traffic), and the actual heap-growth mechanism is unidentified — the next step is a V8
heap snapshot of the live process, with "is this really the TS upstream and is the host
thrashing on zram" as the two cheapest things to confirm first.
