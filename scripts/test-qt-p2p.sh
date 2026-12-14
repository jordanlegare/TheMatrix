#!/usr/bin/env bash
# Real C++ desktop workers; local loopback bootstrap, production desktop NAT setup.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ "${1:-}" != "--no-build" ]]; then
    cargo build --locked -p thematrix-ffi --lib
fi
libdir="$(realpath "${CARGO_TARGET_DIR:-target}/debug")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
"${CXX:-c++}" -std=c++20 -Wall -Wextra -Werror -pthread -I sdk/c/include \
    scripts/test-qt-p2p.cpp -L"$libdir" -lthematrix_ffi -Wl,-rpath,"$libdir" -o "$work/test"
for transport in tcp quic; do
    mkdir -p "$work/$transport"/{a,b}/{state,downloads}
    read -r a b <<< "$(python3 - <<'PY'
import socket
from contextlib import ExitStack
with ExitStack() as stack:
    ports = []
    while len(ports) < 2:
        tcp = stack.enter_context(socket.socket())
        tcp.bind(("0.0.0.0", 0))
        port = tcp.getsockname()[1]
        udp = stack.enter_context(socket.socket(type=socket.SOCK_DGRAM))
        try:
            udp.bind(("0.0.0.0", port))
        except OSError:
            continue
        ports.append(port)
    print(*ports)
PY
)"
    timeout --signal=TERM --kill-after=10s 240s "$work/test" "$work/$transport" "$a" "$b" "$transport"
done
