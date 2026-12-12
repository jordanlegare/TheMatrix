#!/usr/bin/env bash
# Test launcher sequencing without building Rust or running a live swarm.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/scripts" "$tmp/bin"
cp "$root/scripts/stress-core.sh" "$tmp/scripts/"
cat > "$tmp/bin/git" <<'MOCK'
#!/usr/bin/env bash
case "$1" in
    rev-parse) echo mock-commit ;;
    tag) ;;
    *) exit 99 ;;
esac
MOCK
cat > "$tmp/bin/cargo" <<'MOCK'
#!/usr/bin/env bash
suite=$1
if [[ $suite == run ]]; then suite=$THEMATRIX_STRESS_TRANSPORT; fi
echo "$suite" >> "$CALLS"
if [[ $suite == "$FAIL_SUITE" ]]; then
    echo "mock $suite error"
    exit 17
fi
echo "mock $suite success"
MOCK
chmod +x "$tmp/bin/git" "$tmp/bin/cargo"
export PATH="$tmp/bin:$PATH" NO_COLOR=1
# Socket-limit configuration is unrelated to this mocked sequencing test.
ulimit() { :; }
export -f ulimit
for fail in build focused tcp quic none; do
    export CALLS="$tmp/calls" FAIL_SUITE="$fail"
    : > "$CALLS"
    # cargo test is the focused suite.
    if [[ $fail == focused ]]; then FAIL_SUITE=test; fi
    rm -rf "$tmp/thematrix-stress-run"
    status=0
    bash "$tmp/scripts/stress-core.sh" > "$tmp/output" 2>&1 || status=$?
    case "$fail" in
        build) expected="build" ;;
        focused) expected=$'build\ntest' ;;
        tcp) expected=$'build\ntest\ntcp' ;;
        quic|none) expected=$'build\ntest\ntcp\nquic' ;;
    esac
    [[ $(cat "$CALLS") == "$expected" ]]
    results=$(find "$tmp/thematrix-stress-run" -name results.txt)
    if [[ $fail == none ]]; then
        [[ $status == 0 ]]
        grep -q 'PASS    suite=quic' "$results"
    else
        [[ $status == 17 ]]
        grep -q "FAILED  suite=$fail" "$results"
        grep -q "mock $FAIL_SUITE error" "$tmp/output"
        grep -q "Stopped after $fail failed (exit 17)" "$tmp/output"
    fi
    if grep -q $'\033' "$results"; then exit 1; fi
done
echo "stress-core launcher sequencing: PASS"
