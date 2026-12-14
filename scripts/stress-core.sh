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
# Keep ANSI sequences out of the saved logs. Color only the terminal
# copy after tee; the Rust executable itself sees a non-terminal pipe.
render_results() {
    if [[ -t 1 && -z ${NO_COLOR:-} && ${TERM:-} != dumb ]]; then
        local green=$'\033[32m' red=$'\033[31m' reset=$'\033[0m'
        sed -u -e "s/^\(\[stress-core\] \)\(PASS  \)/\1${green}\2${reset}/" \
               -e "s/^\(\[stress-core\] \)\(FAILED\)/\1${red}\2${reset}/"
    else
        cat
    fi
}

record_result() {
    printf '[stress-core] %-6s  suite=%s\n' "$1" "$2" | tee -a "$out/results.txt" | render_results
}

stop_on_failure() {
    local status=$1 suite=$2 log=$3
    record_result FAILED "$suite"
    printf 'Stopped after %s failed (exit %s). Evidence: %s\n' "$suite" "$status" "$log" >&2
    exit "$status"
}

flags=(--locked --release --no-default-features -p thematrix-ffi --features stress-core --bin stress-core)
case "${THEMATRIX_STRESS_HEAP:-0}" in
    0) ;;
    1) flags+=(--features stress-heap) ;;
    *) echo "THEMATRIX_STRESS_HEAP must be 0 or 1" >&2; exit 2 ;;
esac
if cargo build "${flags[@]}" 2>&1 | tee "$out/build.log"; then
    record_result PASS build
else
    stop_on_failure "$?" build "$out/build.log"
fi
if cargo test "${flags[@]}" -- --include-ignored --test-threads=1 2>&1 | tee "$out/focused-tests.log"; then
    record_result PASS focused
else
    stop_on_failure "$?" focused "$out/focused-tests.log"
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
       cargo run "${flags[@]}" 2>&1 | tee "$dir/run.log" | render_results; then
        record_result PASS "$transport"
    else
        stop_on_failure "$?" "$transport" "$dir/run.log"
    fi
done
