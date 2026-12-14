#!/usr/bin/env bash
# Called by compile_c_desktop.sh. Builds Windows x86-64 with a pinned MXE Qt 6 SDK.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
mode=${1:---build}
yes=${2:-0}
linkage=${3:-static}
[[ "$linkage" == static || "$linkage" == shared ]] || { echo "Invalid Windows linkage: $linkage" >&2; exit 2; }
revision=0955eb75396df84122c9fce8da0e0bf19020b09f
cross=x86_64-w64-mingw32.$linkage
rust_target=x86_64-pc-windows-gnu
cache="${XDG_CACHE_HOME:-$HOME/.cache}/thematrix"
mxe="${THEMATRIX_MXE_ROOT:-$cache/mxe-$revision-$linkage}"
mxe="$(realpath -m "$mxe")"
sysroot="$mxe/usr/$cross"
qt="$sysroot/qt6"
target="$(realpath -m "${CARGO_TARGET_DIR:-$root/target}")"
jobs="${THEMATRIX_BUILD_JOBS:-2}"
[[ "$jobs" =~ ^[1-9][0-9]*$ ]] || { echo "Invalid THEMATRIX_BUILD_JOBS" >&2; exit 1; }
[[ "$mxe" != *[[:space:]]* ]] || { echo "MXE path cannot contain whitespace: $mxe" >&2; exit 1; }
# The host and Windows SDK must match; Debian's Linux Qt cannot link Windows code.
sdk_ready() {
    [[ -x "$mxe/usr/bin/$cross-gcc" && -x "$mxe/usr/bin/$cross-g++" &&
       -x "$mxe/usr/bin/$cross-cmake" && -f "$qt/lib/cmake/Qt6/Qt6Config.cmake" &&
       -f "$qt/lib/cmake/Qt6QuickControls2/Qt6QuickControls2Config.cmake" &&
       -d "$qt/qml/QtQuick" ]] || return 1
    if [[ "$linkage" == static ]]; then
        [[ -f "$qt/plugins/platforms/libqwindows.a" && -f "$qt/lib/libQt6Core.a" ]]
    else
        [[ -f "$qt/plugins/platforms/qwindows.dll" ]]
    fi
}
rust_target_ready() {
    command -v rustc >/dev/null &&
        [[ -d "$(rustc --print target-libdir --target "$rust_target" 2>/dev/null)" ]] &&
        compgen -G "$(rustc --print target-libdir --target "$rust_target")/libstd-*.rlib" >/dev/null
}
if [[ "$mode" == --check ]]; then
    result=0
    if sdk_ready; then echo "Windows Qt/MinGW SDK ready: $qt"; else echo "Windows Qt/MinGW SDK not yet provisioned: $mxe"; result=1; fi
    if rust_target_ready; then echo "Rust Windows target ready: $rust_target"; else echo "Missing Rust target: $rust_target"; result=1; fi
    exit "$result"
fi
[[ "$mode" == --build && "$(id -u)" != 0 ]] || { echo "Run Windows build as a normal user." >&2; exit 1; }
approve() {
    ((yes)) && return 0
    [[ -t 0 ]] || { echo "Consent required: rerun with --yes." >&2; exit 1; }
    read -r -p "$1 [y/N] " answer
    [[ "$answer" == y || "$answer" == Y || "$answer" == yes ]]
}
if ! rust_target_ready; then
    command -v rustup >/dev/null || { echo "Rustup required to install $rust_target" >&2; exit 1; }
    approve "Install the official Rust standard library for $rust_target?" || exit 1
    rustup target add "$rust_target"
fi
rust_target_ready || { echo "Rust Windows standard library unavailable" >&2; exit 1; }
mkdir -p "$cache"
# Avoid concurrent writes to the cached toolchain or package.
exec 9>"$cache/windows-build.lock"
flock 9
if ! sdk_ready; then
    if [[ -n "${THEMATRIX_MXE_ROOT:-}" ]]; then
        echo "THEMATRIX_MXE_ROOT must point to an already built $linkage MXE Qt6 SDK." >&2
        exit 1
    fi
    approve "Download and build pinned MXE MinGW/Qt6 from source in $mxe? This first build requires substantial disk space and compilation." || exit 1
    if [[ ! -d "$mxe/.git" ]]; then
        mkdir -p "$mxe"
        git -C "$mxe" init
        git -C "$mxe" remote add origin https://github.com/mxe/mxe.git
    fi
    if ! git -C "$mxe" rev-parse --verify HEAD >/dev/null 2>&1; then
        git -C "$mxe" fetch --depth 1 https://github.com/mxe/mxe.git "$revision"
        git -C "$mxe" checkout --detach FETCH_HEAD
    fi
    [[ "$(git -C "$mxe" rev-parse HEAD)" == "$revision" ]] || { echo "Unexpected MXE revision; refusing to build." >&2; exit 1; }
    git -C "$mxe" diff --quiet HEAD -- || { echo "Modified MXE checkout; refusing to build." >&2; exit 1; }
    make -C "$mxe" -j1 MXE_TARGETS="$cross" JOBS="$jobs" qt6-qtdeclarative
fi
sdk_ready || { echo "Windows Qt SDK incomplete" >&2; exit 1; }
if [[ -z "${THEMATRIX_MXE_ROOT:-}" ]]; then
    [[ "$(git -C "$mxe" rev-parse HEAD)" == "$revision" ]] || { echo "Unexpected cached MXE revision" >&2; exit 1; }
fi
export PATH="$mxe/usr/bin:$PATH"
export CARGO_TARGET_DIR="$target"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="$mxe/usr/bin/$cross-gcc"
export CC_x86_64_pc_windows_gnu="$mxe/usr/bin/$cross-gcc"
export CXX_x86_64_pc_windows_gnu="$mxe/usr/bin/$cross-g++"
export AR_x86_64_pc_windows_gnu="$mxe/usr/bin/$cross-ar"
export RANLIB_x86_64_pc_windows_gnu="$mxe/usr/bin/$cross-ranlib"
# The core uses vendored OpenSSL and bundled SQLite; never resolve host .so files.
export PKG_CONFIG_x86_64_pc_windows_gnu="$mxe/usr/bin/$cross-pkg-config"
export PKG_CONFIG_ALLOW_CROSS=1
export OPENSSL_STATIC=1
host_moc="$(find "$mxe/usr" -maxdepth 5 -path '*/qt6/libexec/moc' -not -path "$sysroot/*" -print -quit)"
[[ -n "$host_moc" && -x "$host_moc" ]] || { echo "Matching native Qt host tools missing" >&2; exit 1; }
host_qt="$(dirname "$(dirname "$host_moc")")"
if [[ "$linkage" == static ]]; then
    # Separate caches prevent a dynamic native dependency from being reused.
    export CARGO_TARGET_DIR="$target/windows-static-rust"
    build="$target/desktop-qt-windows-static"
    mkdir -p "$build" "$target/dist"
    echo "Cross-compiling the Rust engine as a Windows static library"
    cargo rustc --locked --release -p thematrix-ffi --lib --target "$rust_target" \
        --jobs "$jobs" --crate-type staticlib -- --print=native-static-libs 2>&1 | tee "$build/rust-native-libs.log"
    engine="$CARGO_TARGET_DIR/$rust_target/release/libthematrix_ffi.a"
    test -f "$engine"
    native="$(python3 - "$build/rust-native-libs.log" <<'PY'
import re, sys
from pathlib import Path
lines = Path(sys.argv[1]).read_text().splitlines()
matches = [m.group(1).strip() for line in lines if (m := re.search(r"native-static-libs:\s*(.+)$", line))]
if not matches:
    raise SystemExit("Missing Rust native-static-libs link list")
flags = matches[-1].split()
if not flags or any(not flag.startswith("-l") for flag in flags):
    raise SystemExit(f"Unexpected native link flags: {flags}")
print(";".join(flags))
PY
)"
    "$cross-cmake" -S apps/desktop-qt -B "$build" -G Ninja -DCMAKE_BUILD_TYPE=Release \
        -DQt6_DIR="$qt/lib/cmake/Qt6" -DCMAKE_PREFIX_PATH="$qt" -DQT_HOST_PATH="$host_qt" \
        -DTHEMATRIX_WINDOWS_STATIC=ON -DTHEMATRIX_LIBRARY="$engine" -DTHEMATRIX_NATIVE_LIBS="$native"
    cmake --build "$build" --parallel "$jobs"
    exe="$build/thematrix-qt.exe"
    test -f "$exe"
    # Refuse to label a binary standalone if it imports any non-system DLL.
    python3 scripts/package-qt-windows.py --standalone "$exe" --objdump "$mxe/usr/bin/$cross-objdump"
    out="$target/dist/TheMatrix-Qt-Windows-x86_64.exe"
    stage="$(mktemp "$target/dist/.windows-standalone.XXXXXX")"
    trap 'rm -f "$stage"' EXIT
    install -m 0755 "$exe" "$stage"
    mv -f "$stage" "$out"
    (cd "$target/dist" && sha256sum "$(basename "$out")" > "$(basename "$out").sha256")
    printf 'TheMatrix commit: %s\nMXE revision: %s\nQt target: %s\nRust target: %s\n' \
        "$(git rev-parse HEAD)" "$(git -C "$mxe" rev-parse HEAD 2>/dev/null || echo external-sdk)" "$cross" "$rust_target" > "$out.build-info.txt"
    echo "Standalone Windows executable: $out"
    echo "No external Qt, Rust, MinGW or OpenSSL runtime DLL imports were found."
    echo "Windows system libraries are still required. Native execution remains to be tested."
    echo "Before redistribution, satisfy Qt LGPL/GPL or commercial license obligations, including relinking/source requirements."
    exit 0
fi
echo "Cross-compiling the production Rust engine for $rust_target"
cargo build --locked --release -p thematrix-ffi --lib --target "$rust_target" --jobs "$jobs"
engine="$target/$rust_target/release/thematrix_ffi.dll"
test -f "$engine"
build="$target/desktop-qt-windows"
mkdir -p "$build"
# Generate the MinGW import archive from the public C ABI; no dependency on
# rustc's version-specific name for its own import archive.
python3 - sdk/c/include/thematrix.h "$build/thematrix_ffi.def" <<'PY'
import re, sys
from pathlib import Path
symbols = sorted(set(re.findall(r"\b(tm_\w+)\s*\(", Path(sys.argv[1]).read_text())))
assert symbols, "No native SDK declarations"
Path(sys.argv[2]).write_text("LIBRARY thematrix_ffi.dll\nEXPORTS\n" + "\n".join(symbols) + "\n")
PY
"$cross-objdump" -p "$engine" > "$build/engine-pe.txt"
while IFS= read -r symbol; do
    [[ "$symbol" == tm_* ]] || continue
    grep -Eq "[[:space:]]$symbol$" "$build/engine-pe.txt" || { echo "Missing SDK DLL export: $symbol" >&2; exit 1; }
done < "$build/thematrix_ffi.def"
"$cross-dlltool" -d "$build/thematrix_ffi.def" -D thematrix_ffi.dll -l "$build/libthematrix_ffi.dll.a"

"$cross-cmake" -S apps/desktop-qt -B "$build" -G Ninja -DCMAKE_BUILD_TYPE=Release \
    -DQt6_DIR="$qt/lib/cmake/Qt6" -DCMAKE_PREFIX_PATH="$qt" -DQT_HOST_PATH="$host_qt" \
    -DTHEMATRIX_LIBRARY="$engine" -DTHEMATRIX_IMPORT_LIBRARY="$build/libthematrix_ffi.dll.a"
cmake --build "$build" --parallel "$jobs"
test -f "$build/thematrix-qt.exe"
# Stage into a fresh directory so a previous package cannot mask a missing DLL.
mkdir -p "$target/dist"
stage="$(mktemp -d "$target/dist/.windows-qt.XXXXXX")"
trap 'rm -rf "$stage"' EXIT
package="$stage/TheMatrix-Qt-Windows-x86_64"
cmake --install "$build" --prefix "$package"
mv "$package/thematrix-qt.exe" "$package/TheMatrix-Qt.exe"
python3 scripts/package-qt-windows.py --package "$package" --qt "$qt" --sysroot "$sysroot" \
    --objdump "$mxe/usr/bin/$cross-objdump" --compiler "$mxe/usr/bin/$cross-gcc"
cp LICENSE "$package/LICENSE-TheMatrix.txt"
cp docs/desktop-qt.md "$package/README.md"
actual_revision="$(git -C "$mxe" rev-parse HEAD 2>/dev/null || echo external-sdk)"
printf 'MXE revision: %s\nQt target: %s\nRust target: %s\nTheMatrix commit: %s\n' \
    "$actual_revision" "$cross" "$rust_target" "$(git rev-parse HEAD)" > "$package/BUILD-INFO.txt"
# Include Qt upstream license files from the pinned, checksummed source archives
# if provisioning used the default MXE cache. Record source locations regardless.
mkdir -p "$package/licenses"
for archive in "$mxe"/pkg/qt*-everywhere-src-*.tar.xz; do
    [[ -f "$archive" ]] || continue
    module="$(basename "$archive" .tar.xz)"
    mkdir -p "$package/licenses/$module"
    tar -xf "$archive" --wildcards --no-anchored --strip-components=1 -C "$package/licenses/$module" 'LICENSES/*' 2>/dev/null || true
done
cat > "$package/THIRD-PARTY.txt" <<'EOF'
Qt and its dependencies are dynamically linked. Qt source and license information:
https://www.qt.io/licensing/
https://download.qt.io/archive/qt/
MXE toolchain recipes and source checksums: https://github.com/mxe/mxe
GCC runtime and MinGW-w64: https://gcc.gnu.org/ and https://www.mingw-w64.org/
Before redistributing, comply with all applicable Qt LGPL/GPL, runtime and
third-party license/source obligations; this is a local build, not a published release.
EOF
(cd "$stage" && zip -q -r TheMatrix-Qt-Windows-x86_64.zip TheMatrix-Qt-Windows-x86_64)
# Keep the directory and its matching archive together; only replace after success.
out="$target/dist/TheMatrix-Qt-Windows-x86_64"
rm -rf "$out"
mv "$package" "$out"
mv -f "$stage/TheMatrix-Qt-Windows-x86_64.zip" "$out.zip"
(cd "$target/dist" && sha256sum TheMatrix-Qt-Windows-x86_64.zip > TheMatrix-Qt-Windows-x86_64.zip.sha256)
echo "Windows executable: $out/TheMatrix-Qt.exe"
echo "Windows portable archive: $out.zip"
echo "Extract the entire ZIP on Windows 10/11 x64; keep its DLLs, plugins and qml alongside the executable."
echo "PE/DLL dependency checks passed. Native Windows GUI execution still requires a Windows runtime."
