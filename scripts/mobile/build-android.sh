#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

fail() { echo "$*" >&2; exit 1; }

# The validator calls this script once per ABI. Only the top-level invocation
# should start an emulator, run validation and install the resulting app.
build_app() {
    local avd=thematrix-m3 update=0 apk_only=0 envfile serial devices state log deadline pid=''
    while (($#)); do
        case "$1" in
            --update) update=1 ;;
            --apk-only) apk_only=1 ;;
            --avd)
                [[ ${2:-} =~ ^[A-Za-z0-9_.-]+$ ]] || fail 'Supply an AVD name after --avd.'
                avd=$2
                shift ;;
            -h|--help)
                echo 'Usage: bash scripts/mobile/build-android.sh [--update] [--apk-only | --avd NAME]'
                echo 'Build, test, export and launch a debug APK on a disposable x86_64 emulator.'
                echo 'Use --apk-only to assemble and export without device tests, installation or launch.'
                echo 'Use --update to fast-forward a clean main checkout before building.'
                return ;;
            *) fail "Unknown argument: $1. See --help." ;;
        esac
        shift
    done
    (( EUID != 0 )) || fail 'Run as your regular user without sudo.'
    if (( update )); then
        [[ $(git branch --show-current) == main && -z $(git status --porcelain) ]] ||
            fail 'Use --update only on a clean main branch.'
        git pull --ff-only origin main
        if (( apk_only )); then exec bash scripts/mobile/build-android.sh --apk-only; fi
        exec bash scripts/mobile/build-android.sh --avd "$avd"
    fi
    envfile="${XDG_CONFIG_HOME:-$HOME/.config}/thematrix/android-env.sh"
    if [[ -f $envfile ]]; then source "$envfile"; fi
    if [[ -n ${GRADLE_HOME:-} ]]; then export PATH="$GRADLE_HOME/bin:$PATH"; fi
    if (( apk_only )); then
        bash scripts/prerequisite-install.sh --check-apk
    else
        bash scripts/prerequisite-install.sh --check
    fi
    : "${ANDROID_HOME:?Load your Android environment or rerun scripts/prerequisite-install.sh and save it.}"
    export PATH="$ANDROID_HOME/platform-tools:$ANDROID_HOME/emulator:$PATH"
    if (( apk_only )); then
        bash scripts/mobile/validate-android-app.sh --apk-only
        return
    fi
    echo "Using disposable emulator $avd. Connected tests install and remove apps."
    deadline=$((SECONDS + 300))
    while :; do
        devices=$(adb devices | awk 'NR > 1 && NF {print $1, $2}')
        if [[ -n $devices ]]; then
            [[ $devices != *$'\n'* && $devices =~ ^emulator-[0-9]+[[:space:]] ]] ||
                fail 'Disconnect phones and other emulators. Only one disposable emulator may be connected.'
            read -r serial state <<< "$devices"
            if [[ $state == device ]] && emulator_ready "$serial" "$avd"; then
                export ANDROID_SERIAL="$serial"
                break
            fi
        elif [[ -z $pid ]]; then
            emulator -list-avds | grep -Fx -- "$avd" >/dev/null ||
                fail "No AVD named $avd. Run emulator -list-avds and pass --avd NAME."
            log=$(mktemp "${TMPDIR:-/tmp}/thematrix-emulator.XXXXXXXX")
            echo "Starting $avd. Emulator log: $log"
            nohup emulator -avd "$avd" >"$log" 2>&1 </dev/null &
            pid=$!
        fi
        if [[ -n $pid ]] && ! kill -0 "$pid" 2>/dev/null; then fail "Emulator exited. See $log"; fi
        (( SECONDS < deadline )) || fail "Timed out waiting for $avd to boot."
        sleep 2
    done
    bash scripts/mobile/validate-android-app.sh --export-apk
    emulator_ready "$serial" "$avd" || fail 'APK exported. Emulator unavailable for install.'
    adb -s "$serial" install -r "$HOME/Downloads/TheMatrix/APK/TheMatrix-debug.apk"
    adb -s "$serial" shell am start -W -n org.thematrix.app/.MainActivity
}

emulator_ready() {
    local name
    name=$(adb -s "$1" emu avd name | tr -d '\r' | sed -n '1p') || return 1
    [[ -n $name ]] || return 1
    [[ $name == "$2" ]] || fail "Expected $2, found $name. Select a disposable emulator with --avd NAME."
    [[ $(adb -s "$1" shell getprop sys.boot_completed | tr -d '\r') == 1 ]] || return 1
    [[ $(adb -s "$1" shell getprop ro.kernel.qemu | tr -d '\r') == 1 &&
       $(adb -s "$1" shell getprop ro.product.cpu.abi | tr -d '\r') == x86_64 ]] ||
        fail 'A disposable x86_64 emulator is required.'
}

case ${1:-} in
    aarch64-linux-android|x86_64-linux-android) target=$1 ;;
    *) build_app "$@"; exit 0 ;;
esac
case "$target" in
    aarch64-linux-android) abi=arm64-v8a; machine=AArch64 ;;
    x86_64-linux-android) abi=x86_64; machine=X86-64 ;;
    *) echo "Unsupported Android target: $target" >&2; exit 2 ;;
esac
export ANDROID_NDK_ROOT="${ANDROID_HOME:?}/ndk/28.2.13676358"
toolchain="$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64"
export PATH="$toolchain/bin:$PATH"
key=${target//-/_}
export "CC_$key=$toolchain/bin/${target}26-clang"
export "CXX_$key=$toolchain/bin/${target}26-clang++"
export "AR_$key=$toolchain/bin/llvm-ar"
export "RANLIB_$key=$toolchain/bin/llvm-ranlib"
export "CARGO_TARGET_${key^^}_LINKER=$toolchain/bin/${target}26-clang"
python3 scripts/check-engine-dependencies.py --sdk-target "$target"
cargo build --release --locked -p thematrix-ffi --lib --target "$target"
lib="target/$target/release/libthematrix_ffi.so"
out="target/mobile/jniLibs/$abi"
mkdir -p "$out"
llvm-readelf --file-header "$lib" > "$out/../$abi-header.txt"
grep -i "$machine" "$out/../$abi-header.txt"
llvm-nm -D --defined-only --extern-only "$lib" > "$out/../$abi-symbols.txt"
python3 scripts/mobile/check-exports.py target/mobile/bindings/swift/TheMatrixEngineFFI.h "$out/../$abi-symbols.txt"
install -m 0644 "$lib" "$out/"
llvm-readelf -d "$lib" > "$out/../$abi-needed.txt"
if grep -q 'libc++_shared.so' "$out/../$abi-needed.txt"; then
    install -m 0644 "$toolchain/sysroot/usr/lib/$target/libc++_shared.so" "$out/"
fi
