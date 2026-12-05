#!/usr/bin/env bash
# Build every native hot-path port into native/lib/<name>.node
#
# Each port under native/<name>/ is a standalone fast-anything crate
# (its own [workspace], crate-type = cdylib), so they are built one at a time
# rather than as workspace members.
#
# Usage:  ./native/build.sh            # release build of all ports
#         ./native/build.sh debug      # faster, unoptimised
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROFILE="${1:-release}"
FLAG=""
[ "$PROFILE" = "release" ] && FLAG="--release"

mkdir -p "$HERE/lib"

built=0
for dir in "$HERE"/*/; do
  name="$(basename "$dir")"
  [ -f "$dir/Cargo.toml" ] || continue
  echo "==> building $name ($PROFILE)"
  ( cd "$dir" && cargo build $FLAG )

  # napi-rs names the artifact libfa_<snake>.so; copy it to <name>.node
  so="$(find "$dir/target/$PROFILE" -maxdepth 1 -name '*.so' 2>/dev/null | head -1)"
  if [ -z "$so" ]; then
    echo "    !! no .so produced for $name" >&2
    exit 1
  fi
  cp "$so" "$HERE/lib/$name.node"
  echo "    -> native/lib/$name.node ($(du -h "$HERE/lib/$name.node" | cut -f1))"
  built=$((built + 1))
done

echo "built $built module(s) into native/lib/"
