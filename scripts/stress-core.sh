#!/usr/bin/env bash
# Same population and workload as stress-60000.sh, driven through UniFFI.
set -euo pipefail
umask 077
cd "$(dirname "$0")/.."
ulimit -Sn 65535
export THEMATRIX_STRESS_USERS="${THEMATRIX_STRESS_USERS:-60000}"
export RUST_BACKTRACE=1
mkdir -p thematrix-stress-run
out=$(mktemp -d "$PWD/thematrix-stress-run/core-XXXXXXXX")
printf 'Stress-core evidence: %s\n' "$out"
git rev-parse HEAD > "$out/commit.txt"
git tag --points-at HEAD --list 'v[0-9]*' > "$out/tags.txt"
if [[ -s "$out/tags.txt" ]]; then
    export THEMATRIX_STRESS_CORE_TAG="${THEMATRIX_STRESS_CORE_TAG:-$(head -n 1 "$out/tags.txt")}"
    grep -Fxq -- "$THEMATRIX_STRESS_CORE_TAG" "$out/tags.txt" || {
        echo "Requested core tag does not point at HEAD" >&2
        exit 1
    }
fi
flags=(--locked --release --no-default-features -p thematrix-ffi --features stress-core --bin stress-core)
cargo build "${flags[@]}" 2>&1 | tee "$out/build.log"
status=0
if cargo test "${flags[@]}" -- --include-ignored --test-threads=1 2>&1 | tee "$out/focused-tests.log"; then
    echo "focused PASS" | tee -a "$out/results.txt"
else
    echo "focused FAIL" | tee -a "$out/results.txt"
    status=1
fi
unset THEMATRIX_STRESS_OUTPUT THEMATRIX_STRESS_REPORT THEMATRIX_STRESS_SOAK_OUTPUT THEMATRIX_STRESS_WORKER_OUTPUT
for transport in tcp quic; do
    dir="$out/$transport"
    mkdir "$dir"
    users=0
    if [[ $transport == tcp ]]; then users=$THEMATRIX_STRESS_USERS; fi
    if THEMATRIX_STRESS_DIR="$dir" THEMATRIX_STRESS_TRANSPORT="$transport" \
       THEMATRIX_STRESS_USERS="$users" THEMATRIX_STRESS_LIVE_NODES=256 \
       THEMATRIX_STRESS_FANOUT=8 THEMATRIX_STRESS_TRANSFER_CLIENTS=8 \
       THEMATRIX_STRESS_RELAY_NODES=16 THEMATRIX_STRESS_FILE_MIB=15 \
       THEMATRIX_STRESS_TRANSFER_CYCLES=32 THEMATRIX_STRESS_ACTIVITY_INTERVAL_SECS=900 \
       THEMATRIX_STRESS_HOURS=8 THEMATRIX_STRESS_SAMPLE_SECS=30 \
       THEMATRIX_STRESS_RESTART_EVERY_SECS=7200 \
       cargo run "${flags[@]}" 2>&1 | tee "$dir/run.log"; then
        echo "$transport PASS" | tee -a "$out/results.txt"
    else
        echo "$transport FAIL" | tee -a "$out/results.txt"
        status=1
    fi
done
exit "$status"
