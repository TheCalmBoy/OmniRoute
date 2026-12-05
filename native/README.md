# Omniroute native (Rust) hot-path acceleration

Optional napi-rs accelerators for the hot compression path. Built artifacts
live in `native/lib/*.node` (git-ignored — platform specific). If a `.node`
is missing or `OMNIROUTE_DISABLE_NATIVE=1` is set, the TypeScript
implementation is used and nothing else changes.

## Layout

```
native/
  applyLiteCompression/       fast-anything port of open-sse/services/compression/lite.ts applyLiteCompression
  estimateCompressionTokens/  fast-anything port of stats.ts estimateCompressionTokens
  encodedStringLength/        fast-anything port of utils/jsonSize.ts encodedStringLength
  build.sh                    builds each crate -> native/lib/<name>.node
  lib/                        (git-ignored) built .node files
open-sse/native/index.ts       bridge: prefer native, fall back to TS, never throw
```

## Build

```bash
cd native
./build.sh          # release (recommended)
./build.sh debug    # faster to iterate
```

Each crate is a standalone `[workspace]` + `crate-type = cdylib`, matching how
they were verified in isolation, so they are built one at a time rather than
as workspace members.

## Measurement (so the hybrid can be judged honestly)

`ab-mem.mjs` measures RAM and CPU for the two heaviest functions with a 167KB
body over 2560 calls:

| | TS | Rust |
|---|---|---|
| RSS growth during load | +30.8 MB | **0 MB** |
| Heap used | 61.5 MB | **7.0 MB** |
| CPU per call | 1519 us | 1932 us |

Interpretation: Rust trades ~27% more CPU (serde marshalling across the
napi boundary) for elimination of V8 heap churn — the direct cause of the
multi-second GC sawtooth that produces 503s under load. We keep this trade
deliberately: the goal is flat memory, not lowest latency.

Caveat recorded for honesty: the port of `applyLiteCompression` does not yet
pass `fast-anything verify` because the verifier compares `stats.timestamp`
against a statically recorded value; bodies, tokens, savingsPercent,
techniquesUsed, and mode all match. A live clock cannot equal a frozen one,
so that check needs the verifier to mask the timestamp or inject a fixed one
before the port is treated as fully validated.
