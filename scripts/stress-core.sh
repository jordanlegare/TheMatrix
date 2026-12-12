#!/usr/bin/env bash
# Host-only generated SDK driver. One process and fresh state per transport.
set -euo pipefail
umask 077
cd "$(dirname "${BASH_SOURCE[0]}")/.."
mode=full
case "${1:-}" in
    --check) mode=check ;;
    "") ;;
    *) echo "Usage: bash scripts/stress-core.sh [--check]" >&2; exit 2 ;;
esac
[[ $# -le 1 ]] || exit 2
case "${THEMATRIX_STRESS_TRANSPORT:-both}" in
    both) transports=(tcp quic) ;;
    tcp|quic) transports=("$THEMATRIX_STRESS_TRANSPORT") ;;
    *) echo 'Expected tcp, quic or both' >&2; exit 2 ;;
esac
case "$(uname -s)" in
    Linux) library=libthematrix_ffi.so ;;
    Darwin) library=libthematrix_ffi.dylib ;;
    *) echo 'Use a Linux or macOS host' >&2; exit 2 ;;
esac

root=${THEMATRIX_STRESS_DIR:-"$PWD/target/stress-core"}
mkdir -p "$root"
out=$(mktemp -d "$root/run-XXXXXXXX")
out=$(cd "$out" && pwd -P)
echo "stress-core evidence: $out"
stage=$(mktemp -d "$out/sdk-XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
revision=$(git rev-parse HEAD)
if ! git diff --quiet HEAD --; then revision="$revision-dirty"; fi
export THEMATRIX_STRESS_CORE_REVISION="$revision"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$PWD/target}"
profile=release
flags=(--locked -p thematrix-ffi)
if [[ $mode == check ]]; then
    profile=debug
else
    flags+=(--release)
fi
cargo build "${flags[@]}" --features stress-core --lib 2>&1 | tee "$out/build.log"
cp "$CARGO_TARGET_DIR/$profile/$library" "$stage/"
cargo run --locked -p thematrix-ffi --features bindgen --bin thematrix-bindgen -- \
    generate --no-format --language python --out-dir "$stage" "$stage/$library" \
    2>&1 | tee -a "$out/build.log"

# Never share output paths, credentials or trust caches across transports.
unset THEMATRIX_STRESS_OUTPUT THEMATRIX_STRESS_REPORT THEMATRIX_STRESS_SOAK_OUTPUT THEMATRIX_STRESS_WORKER_OUTPUT
export THEMATRIX_STRESS_REUSE_STATE=1
if [[ $mode == check ]]; then
    export THEMATRIX_STRESS_LIVE_NODES=2 THEMATRIX_STRESS_FANOUT=1
    export THEMATRIX_STRESS_TRANSFER_CLIENTS=1 THEMATRIX_STRESS_RELAY_NODES=0
fi
status=0
for transport in "${transports[@]}"; do
    dir="$out/$transport"
    mkdir "$dir"
    if THEMATRIX_STRESS_DIR="$dir" THEMATRIX_STRESS_TRANSPORT="$transport" \
        python3 -I -u scripts/stress_core.py "$stage" "$mode" 2>&1 | tee "$dir/run.log"; then
        echo "$mode $transport PASS" | tee -a "$out/results.txt"
    else
        echo "$mode $transport FAIL" | tee -a "$out/results.txt"
        status=1
    fi
done
exit "$status"
