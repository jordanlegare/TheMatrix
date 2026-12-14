#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
bash -n scripts/compile_c_desktop.sh
bash -n script/compile_c_desktop.sh
bash -n scripts/compile_qt_windows.sh
bash scripts/compile_c_desktop.sh --help
if bash scripts/compile_c_desktop.sh --linux-only --windows-only; then
    echo "Conflicting build platform flags unexpectedly succeeded" >&2; exit 1
fi
python3 scripts/test-package-qt-windows.py
python3 scripts/test-qt-sdk-coverage.py
lib="$(realpath "${CARGO_TARGET_DIR:-target}/debug/libthematrix_ffi.so")"
build="$(dirname "$lib")/qt-desktop-test"
cmake -S apps/desktop-qt -B "$build" -G Ninja -DCMAKE_BUILD_TYPE=Debug -DTHEMATRIX_LIBRARY="$lib"
cmake --build "$build" --parallel 2
QT_QPA_PLATFORM=offscreen QT_QUICK_BACKEND=software timeout 30s "$build/thematrix-qt" --smoke-ui
