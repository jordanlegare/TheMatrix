#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
build_only=0
export_apk=0
device_apk=0
for arg in "$@"; do
    case "$arg" in
        --build-only) build_only=1 ;;
        --export-apk) export_apk=1 ;;
        --device-apk) device_apk=1 ;;
        *) echo "Unknown argument: $arg" >&2; exit 2 ;;
    esac
done
if (( device_apk && !export_apk )); then
    echo '--device-apk requires --export-apk' >&2; exit 2
fi
if (( build_only )); then
    bash scripts/mobile/validate-local.sh android --build-only
else
    bash scripts/mobile/validate-local.sh android
fi
verify_native_apk() {
    local entries abi lib
    entries=$(unzip -Z1 "$1")
    for abi in arm64-v8a x86_64; do
        for lib in libthematrix_ffi.so libjnidispatch.so; do
            grep -Fx "lib/$abi/$lib" <<< "$entries"
        done
        # A stale incremental package can have the correct filenames but old binaries.
        if ! unzip -p "$1" "lib/$abi/libthematrix_ffi.so" |
            cmp - "target/mobile/jniLibs/$abi/libthematrix_ffi.so"; then
            echo "APK does not contain the verified $abi Rust library. Export cancelled." >&2
            exit 1
        fi
    done
}
if (( device_apk )); then
    (
        cd apps/android
        mkdir -p ../../target/mobile
        log=$(mktemp ../../target/mobile/assemble-release.XXXXXXXX.log)
        if ! gradle :assembleRelease --stacktrace --console=plain 2>&1 | tee "$log"; then
            # Kotlin reports the source locations before Gradle's long stack trace.
            grep -E '^e: ' "$log" | head -n 20 >&2 || true
            echo "Full release Gradle log: $(realpath "$log")" >&2
            exit 1
        fi
    )
    release_apks=(apps/android/build/outputs/apk/release/*-unsigned.apk)
    [[ ${#release_apks[@]} == 1 && -s ${release_apks[0]} ]] ||
        { echo 'Expected exactly one unsigned release APK.' >&2; exit 1; }
    verify_native_apk "${release_apks[0]}"
    bash scripts/mobile/sign-android-release.sh "${release_apks[0]}"
fi
(
    cd apps/android
    echo "Assembling debug APK in $PWD"
    mkdir -p ../../target/mobile
    log=$(mktemp ../../target/mobile/assemble-debug.XXXXXXXX.log)
    echo "Gradle log: $(realpath "$log")"
    assemble_debug() {
        gradle :assembleDebug --stacktrace --console=plain "$@" 2>&1 | tee -a "$log"
    }
    if ! assemble_debug; then
        # Only retry an APK packaging failure. A compilation or configuration
        # error needs its own fix and must not trigger another full build.
        if ! grep -Eq "^> Task :packageDebug FAILED|Execution failed for task ':packageDebug'" "$log"; then
            exit 1
        fi
        if grep -Eq 'OutOfMemoryError: (Java heap space|GC overhead limit exceeded)' "$log"; then
            echo "Gradle ran out of Java heap while packaging the APK." >&2
            echo "Check org.gradle.jvmargs in ${GRADLE_USER_HOME:-$HOME/.gradle}/gradle.properties for an override of the project's -Xmx4g. Increase the heap if RAM permits." >&2
            exit 1
        fi
        echo "APK packaging failed. Free space and shell file size limit:" >&2
        df -h . "${TMPDIR:-/tmp}" >&2 || true
        ulimit -f >&2
        if grep -Eqi 'No space left on device|Disk quota exceeded|File too large|Permission denied' "$log"; then
            echo "Resolve the filesystem error above before rebuilding." >&2
            exit 1
        fi
        echo "Retrying APK assembly once without incremental state or build cache." | tee -a "$log"
        if ! assemble_debug --rerun-tasks --no-build-cache; then
            echo "APK packaging retry failed. Last reported cause:" >&2
            grep 'Caused by:' "$log" | tail -1 >&2 || true
            echo "Full Gradle log: $(realpath "$log")" >&2
            exit 1
        fi
    fi
    if (( !build_only )); then
        gradle :testDebugUnitTest :connectedDebugAndroidTest
    fi
)
apks=(apps/android/build/outputs/apk/debug/*.apk)
[[ ${#apks[@]} == 1 && -s ${apks[0]} ]] || { echo "Expected exactly one debug APK." >&2; exit 1; }
apk=${apks[0]}
verify_native_apk "$apk"
sha256sum "$apk"
if (( export_apk )); then
    dest="$HOME/Downloads/TheMatrix/APK"
    mkdir -p "$dest"
    staged=$(mktemp "$dest/.TheMatrix-debug.XXXXXXXX")
    trap 'rm -f -- "$staged"' EXIT
    cp -- "$apk" "$staged"
    cmp -- "$apk" "$staged"
    mv -fT -- "$staged" "$dest/TheMatrix-debug.apk"
    echo "Verified APK: $dest/TheMatrix-debug.apk"
fi
