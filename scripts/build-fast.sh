#!/bin/sh
# Speed-tuned build (the `perf` profile: opt-level=3 + LTO), some 10% faster at
# loading a file than the size-tuned release build.  Output: target/perf/nano
#
#   ./scripts/build-fast.sh            # portable
#   ./scripts/build-fast.sh --native   # tuned for THIS CPU (non-portable)
set -e

RF=""
if [ "$1" = "--native" ]; then
    RF="-Ctarget-cpu=native"
    shift
fi

RUSTFLAGS="${RF}${RUSTFLAGS:+ $RUSTFLAGS}" cargo build --profile perf "$@"
echo "Built: target/perf/nano  ($(stat -c%s target/perf/nano 2>/dev/null || echo '?') bytes)"
