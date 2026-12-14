#!/usr/bin/env bash
# Debian 13 (trixie) native Linux and Windows cross-build; per-user Linux install.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
mode=install
yes=0
linux=1
windows=1
windows_link=static
for arg in "$@"; do
    case "$arg" in
        --check) mode=check ;;
        --build-only) mode=build ;;
        --yes|-y) yes=1 ;;
        --windows-shared) windows_link=shared ;;
        --linux-only) [[ "$linux" == 1 ]] || { echo "Conflicting platform options" >&2; exit 2; }; windows=0 ;;
        --windows-only) [[ "$windows" == 1 ]] || { echo "Conflicting platform options" >&2; exit 2; }; linux=0 ;;
        --help|-h)
            echo "Usage: bash scripts/compile_c_desktop.sh [--check|--build-only] [--linux-only|--windows-only] [--windows-shared] [--yes]"
            echo "Default: compile Linux and Windows x64, install Linux to ~/.local/opt/thematrix-qt, and create a standalone Windows EXE in target/dist. Use --windows-shared for the optional DLL/ZIP build."
            exit 0 ;;
        *) echo "Unknown argument: $arg" >&2; exit 2 ;;
    esac
done
if [[ "$(id -u)" == 0 && "$mode" != check ]]; then
    echo "Run as your normal desktop user, not root. Only dependency installation uses sudo." >&2
    exit 1
fi
source /etc/os-release
if [[ "$ID" != debian || "${VERSION_ID:-}" != 13 ]]; then
    echo "This automated dependency installer targets Debian 13. See docs/desktop-qt.md for manual builds." >&2
    exit 1
fi
packages=(build-essential cmake ninja-build pkg-config curl ca-certificates git
    clang libclang-dev perl make libssl-dev libsqlite3-dev)
if ((linux)); then
    packages+=(qt6-base-dev qt6-declarative-dev qt6-wayland
    qml6-module-qtquick qml6-module-qtquick-controls qml6-module-qtquick-layouts
    qml6-module-qtquick-dialogs qml6-module-qtquick-templates qml6-module-qtquick-window
    qml6-module-qtqml-workerscript qml6-module-qtqml-models qml6-module-qt-labs-folderlistmodel libsecret-1-dev gnome-keyring dbus-user-session)
fi
if ((windows)); then
    [[ "$(uname -m)" == x86_64 ]] || { echo "Automated Windows SDK bootstrap requires an x86-64 Linux host; use --linux-only." >&2; exit 1; }
    packages+=(autoconf automake autopoint bison bzip2 flex g++-multilib gettext gperf intltool libc6-dev-i386
        libgdk-pixbuf-2.0-dev libltdl-dev libgl-dev libpcre2-dev libtool-bin libxml-parser-perl llvm-dev lzip
        openssl p7zip-full patch python3 python3-mako python3-yaml python3-packaging python3-setuptools python-is-python3
        ruby sqlite3 unzip wget xz-utils zip zlib1g-dev util-linux)
fi
missing=()
for package in "${packages[@]}"; do
    if [[ "$(dpkg-query -W -f='${Status}' "$package" 2>/dev/null || true)" != "install ok installed" ]]; then
        missing+=("$package")
    fi
done
rust_min="$(sed -n 's/^rust-version = "\([^"]*\)".*/\1/p' Cargo.toml | head -n1)"
[[ -n "$rust_min" ]] || { echo "Cannot determine minimum Rust version" >&2; exit 1; }
export PATH="$HOME/.cargo/bin:$PATH"
rust_ok() {
    command -v cargo >/dev/null && command -v rustc >/dev/null &&
        dpkg --compare-versions "$(rustc --version | awk '{print $2}')" ge "$rust_min"
}
if [[ "$mode" == check ]]; then
    if (("${#missing[@]}")); then printf 'Missing APT package: %s\n' "${missing[@]}"; else echo "APT prerequisites installed."; fi
    if rust_ok; then echo "Rust toolchain ready ($(rustc --version))."; else echo "Rust >= $rust_min and Cargo required."; fi
    result=0
    if (("${#missing[@]}")) || ! rust_ok; then result=1; fi
    if ((windows)); then bash scripts/compile_qt_windows.sh --check "$yes" "$windows_link" || result=1; fi
    exit "$result"
fi
approve() {
    if ((yes)); then return 0; fi
    if [[ ! -t 0 ]]; then echo "Interactive consent required; rerun with --yes if desired." >&2; exit 1; fi
    read -r -p "$1 [y/N] " answer
    [[ "$answer" == y || "$answer" == Y || "$answer" == yes ]]
}
if (("${#missing[@]}")); then
    printf 'Missing dependency: %s\n' "${missing[@]}"
    approve "Install these Debian packages using sudo?" || exit 1
    command -v sudo >/dev/null || { echo "Install sudo or have an administrator install the listed packages." >&2; exit 1; }
    sudo apt-get update
    sudo apt-get install -y "${missing[@]}"
fi
if ! rust_ok; then
    approve "Install/update the official Rust toolchain for this user (Rust $rust_min)?" || exit 1
    if ! command -v rustup >/dev/null; then
        tmp="$(mktemp)"
        trap 'rm -f "$tmp"' EXIT
        curl --proto '=https' --tlsv1.2 -fsSL https://sh.rustup.rs -o "$tmp"
        sh "$tmp" -y --profile minimal --default-toolchain none --no-modify-path
        rm -f "$tmp"
        trap - EXIT
    fi
    "$HOME/.cargo/bin/rustup" toolchain install "$rust_min" --profile minimal
    export RUSTUP_TOOLCHAIN="$rust_min"
fi
rust_ok || { echo "Rust version check failed" >&2; exit 1; }
if ((linux)); then pkg-config --exists 'Qt6Core >= 6.4' libsecret-1; fi
target="$(realpath -m "${CARGO_TARGET_DIR:-$root/target}")"
export CARGO_TARGET_DIR="$target"
jobs="${THEMATRIX_BUILD_JOBS:-2}"
[[ "$jobs" =~ ^[1-9][0-9]*$ ]] || { echo "Invalid THEMATRIX_BUILD_JOBS" >&2; exit 1; }
if ((linux)); then
echo "Building shared Rust engine (jobs=$jobs)"
cargo build --locked --release -p thematrix-ffi --lib --jobs "$jobs"
build="$target/desktop-qt"
cmake -S apps/desktop-qt -B "$build" -G Ninja -DCMAKE_BUILD_TYPE=Release \
    -DTHEMATRIX_LIBRARY="$target/release/libthematrix_ffi.so"
cmake --build "$build" --parallel "$jobs"
QT_QPA_PLATFORM=offscreen QT_QUICK_BACKEND=software timeout 30s "$build/thematrix-qt" --smoke-ui
if [[ "$mode" == build ]]; then
    echo "Built: $build/thematrix-qt"
else
prefix="$HOME/.local/opt/thematrix-qt"
cmake --install "$build" --prefix "$prefix"
mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications"
ln -sfn "$prefix/bin/thematrix-qt" "$HOME/.local/bin/thematrix-qt"
if [[ "$HOME" =~ ^/[a-zA-Z0-9_./\ -]+$ ]]; then
    cat > "$HOME/.local/share/applications/thematrix-qt.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=TheMatrix Qt
Comment=Encrypted Matrix and libp2p client
Exec="$prefix/bin/thematrix-qt"
Terminal=false
Categories=Network;InstantMessaging;
Icon=applications-internet
EOF
else
    echo "Installed binary, but HOME contains desktop-entry reserved characters; create launcher manually."
fi
echo "Installed: $prefix/bin/thematrix-qt"
echo "Launch from your application menu or ~/.local/bin/thematrix-qt."
echo "A running, unlocked Secret Service keyring is required for profile access."
fi
fi
if ((windows)); then
    bash scripts/compile_qt_windows.sh --build "$yes" "$windows_link"
fi
