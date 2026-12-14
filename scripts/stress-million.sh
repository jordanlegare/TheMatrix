#!/usr/bin/env bash
# Run from any directory within a checkout of TheMatrix.
set -euo pipefail

# Default simulated population. Edit the number here to resize the run.
export THEMATRIX_STRESS_USERS="${THEMATRIX_STRESS_USERS:-1000000}"

cd "$(dirname "$0")/.."
mkdir -p thematrix-stress-run
out=$(mktemp -d "$PWD/thematrix-stress-run/million-XXXXXXXX")
printf 'Stress evidence: %s\n' "$out"
export RUST_BACKTRACE=1
flags=(--release --no-default-features --features swarm-stress)
case "${THEMATRIX_STRESS_HEAP:-0}" in
    0) ;;
    1) flags+=(--features stress-heap) ;;
    *) echo "THEMATRIX_STRESS_HEAP must be 0 or 1" >&2; exit 2 ;;
esac
cargo build "${flags[@]}" 2>&1 | tee "$out/build.log"
# The first build creates or refreshes Cargo.lock. Pin all later stages to it.
flags+=(--locked)
status=0
if cargo test "${flags[@]}" --lib stress::tests:: -- --include-ignored --test-threads=1 \
    2>&1 | tee "$out/focused-tests.log"; then
    echo "focused PASS" | tee -a "$out/results.txt"
else
    echo "focused FAIL" | tee -a "$out/results.txt"
    status=1
fi
for transport in tcp quic; do
    dir="$out/$transport"
    mkdir -p "$dir"
    # The directory milestone is transport independent. Run it once.
    users=0
    if [[ $transport == tcp ]]; then users=$THEMATRIX_STRESS_USERS; fi
    if THEMATRIX_STRESS_DIR="$dir" THEMATRIX_STRESS_TRANSPORT="$transport" \
       THEMATRIX_STRESS_USERS="$users" THEMATRIX_STRESS_LIVE_NODES=256 \
       THEMATRIX_STRESS_FANOUT=8 THEMATRIX_STRESS_TRANSFER_CLIENTS=8 \
       THEMATRIX_STRESS_RELAY_NODES=16 THEMATRIX_STRESS_FILE_MIB=15 \
       THEMATRIX_STRESS_TRANSFER_CYCLES=32 THEMATRIX_STRESS_ACTIVITY_INTERVAL_SECS=900 \
       THEMATRIX_STRESS_HOURS=8 THEMATRIX_STRESS_SAMPLE_SECS=30 \
       THEMATRIX_STRESS_RESTART_EVERY_SECS=7200 \
       cargo run "${flags[@]}" -- --swarm-stress 2>&1 | tee "$dir/run.log"; then
        echo "$transport PASS" | tee -a "$out/results.txt"
    else
        echo "$transport FAIL" | tee -a "$out/results.txt"
        status=1
    fi
done
exit "$status"
