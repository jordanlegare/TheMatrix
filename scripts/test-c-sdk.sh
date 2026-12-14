#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "${1:-}" != "--no-build" ]]; then
    cargo build --locked -p thematrix-ffi --lib
fi
libdir="$(realpath "${CARGO_TARGET_DIR:-target}/debug")"
test -f "$libdir/libthematrix_ffi.so"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
inc="$PWD/sdk/c/include"
"${CC:-cc}" -std=c11 -Wall -Wextra -Werror -I"$inc" scripts/c-sdk-smoke.c -L"$libdir" -lthematrix_ffi -Wl,-rpath,"$libdir" -o "$work/c-smoke"
"${CXX:-c++}" -std=c++17 -Wall -Wextra -Werror -I"$inc" scripts/c-sdk-smoke.cpp -L"$libdir" -lthematrix_ffi -Wl,-rpath,"$libdir" -o "$work/cpp-smoke"
# Check that every declared ABI symbol exists in the actual production library.
python3 - "$inc/thematrix.h" "$libdir/libthematrix_ffi.so" <<'PY'
import re, subprocess, sys
from pathlib import Path
expected = set(re.findall(r"\b(tm_\w+)\s*\(", Path(sys.argv[1]).read_text()))
symbols = {line.split()[-1] for line in subprocess.check_output(
    ["nm", "-D", "--defined-only", sys.argv[2]], text=True).splitlines() if line.split()}
assert expected <= symbols, sorted(expected - symbols)
print(f"PASS {len(expected)} native symbols")
PY
for name in c cpp; do
    mkdir -p "$work/$name"
    port="$(python3 - <<'PY'
import socket
for _ in range(100):
    with socket.socket() as tcp, socket.socket(type=socket.SOCK_DGRAM) as udp:
        tcp.bind(("0.0.0.0", 0))
        port = tcp.getsockname()[1]
        try:
            udp.bind(("0.0.0.0", port))
        except OSError:
            continue
        print(port)
        break
else:
    raise RuntimeError("No free TCP/UDP port")
PY
)"
    timeout --signal=TERM --kill-after=10s 120s "$work/$name-smoke" "$work/$name/state" "$work/$name/downloads" "$port"
done
