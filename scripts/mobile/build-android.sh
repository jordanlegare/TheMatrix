#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

fail() { echo "$*" >&2; exit 1; }

# Match the installer audit's search order and pinned Gradle version. Unlike
# the audit subprocess, this runs in the shell that launches all build stages.
detect_gradle() {
    local path_gradle candidate executable home
    path_gradle=$(command -v gradle || true)
    for candidate in "${GRADLE_HOME:+$GRADLE_HOME/bin/gradle}" "$path_gradle" \
        "$HOME/.local/opt/gradle-8.10.2/bin/gradle" \
        "$HOME/.sdkman/candidates/gradle/8.10.2/bin/gradle" \
        /opt/gradle-8.10.2/bin/gradle; do
        [[ -n $candidate && -x $candidate ]] || continue
        executable=$(readlink -f -- "$candidate") || continue
        home=$(dirname -- "$(dirname -- "$executable")")
        [[ -x $home/bin/gradle ]] || continue
        "$home/bin/gradle" --version 2>/dev/null | grep -Fx 'Gradle 8.10.2' >/dev/null || continue
        export GRADLE_HOME="$home"
        export PATH="$GRADLE_HOME/bin:$PATH"
        hash -r
        printf 'Using Gradle: %s\n' "$GRADLE_HOME/bin/gradle"
        printf 'GRADLE_HOME=%s\n' "$GRADLE_HOME"
        return 0
    done
    fail 'Gradle 8.10.2 not found. Source the saved Android environment or set GRADLE_HOME to its installation directory.'
}

# The validator calls this script once per ABI. Only the top-level invocation
# should assemble the APK and optionally start an emulator and install it.
build_app() {
    local avd=thematrix-m3 update=0 build_only=0 envfile serial devices state log deadline pid=''
    while (($#)); do
        case "$1" in
            --update) update=1 ;;
            --build-only) build_only=1 ;;
            --avd)
                [[ ${2:-} =~ ^[A-Za-z0-9_.-]+$ ]] || fail 'Supply an AVD name after --avd.'
                avd=$2
                shift ;;
            -h|--help)
                echo 'Usage: bash scripts/mobile/build-android.sh [--update] [--avd NAME] [--build-only]'
                echo 'Build and export a signed device release APK, then build and launch a debug APK on a disposable x86_64 emulator.'
                echo 'Use --update to fast-forward a clean main checkout before building.'
                echo 'Use --build-only to export both APKs without starting or contacting an emulator.'
                echo 'For full SDK and app tests, run scripts/mobile/validate-android-app.sh separately.'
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
        if (( build_only )); then
            exec bash scripts/mobile/build-android.sh --avd "$avd" --build-only
        fi
        exec bash scripts/mobile/build-android.sh --avd "$avd"
    fi
    envfile="${XDG_CONFIG_HOME:-$HOME/.config}/thematrix/android-env.sh"
    if [[ -f $envfile ]]; then source "$envfile"; fi
    echo '[1/3] Checking Android build prerequisites'
    bash scripts/prerequisite-install.sh --check-build ||
        fail 'Android prerequisite check failed; no APK build was started.'
    # The audit runs in a child process: its discovered exports do not persist.
    export ANDROID_HOME="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
    : "${ANDROID_HOME:?Load your Android environment or rerun scripts/prerequisite-install.sh and save it.}"
    export ANDROID_SDK_ROOT="$ANDROID_HOME"
    if [[ -n ${JAVA_HOME:-} ]]; then export PATH="$JAVA_HOME/bin:$PATH"; fi
    export PATH="${CARGO_HOME:-$HOME/.cargo}/bin:$ANDROID_HOME/platform-tools:$ANDROID_HOME/emulator:$PATH"
    detect_gradle
    echo '[2/3] Building Rust SDK, signed device release APK, then emulator debug APK'
    bash scripts/mobile/validate-android-app.sh --build-only --export-apk --device-apk
    if (( build_only )); then
        echo 'APK build and export complete; emulator installation skipped.'
        return
    fi
    echo "[3/3] Installing the exported APK on disposable emulator $avd"
    command -v adb >/dev/null || fail 'APK exported. Install Android platform-tools for emulator installation.'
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
            command -v emulator >/dev/null || fail 'APK exported. Install the Android emulator or use --build-only.'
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
    emulator_ready "$serial" "$avd" || fail 'APK exported. Emulator unavailable for install.'
    adb -s "$serial" install -r "$HOME/Downloads/TheMatrix/APK/TheMatrix-debug.apk" ||
        fail 'APK exported successfully, but emulator installation failed.'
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
grep -Eq "[[:space:]]Java_org_thematrix_sdk_AndroidTls_initializeNative$" "$out/../$abi-symbols.txt"
python3 scripts/mobile/check-exports.py target/mobile/bindings/swift/TheMatrixEngineFFI.h "$out/../$abi-symbols.txt"
install -m 0644 "$lib" "$out/"
llvm-readelf -d "$lib" > "$out/../$abi-needed.txt"
if grep -q 'libc++_shared.so' "$out/../$abi-needed.txt"; then
    install -m 0644 "$toolchain/sysroot/usr/lib/$target/libc++_shared.so" "$out/"
fi
