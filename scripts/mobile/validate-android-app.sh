#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
build_only=0
export_apk=0
for arg in "$@"; do
    case "$arg" in
        --build-only) build_only=1 ;;
        --export-apk) export_apk=1 ;;
        *) echo "Unknown argument: $arg" >&2; exit 2 ;;
    esac
done
if (( build_only )); then
    bash scripts/mobile/validate-local.sh android --build-only
else
    bash scripts/mobile/validate-local.sh android
fi
(
    cd apps/android
    echo "Assembling debug APK in $PWD"
    gradle :assembleDebug
    if (( !build_only )); then
        gradle :testDebugUnitTest :connectedDebugAndroidTest
    fi
)
apks=(apps/android/build/outputs/apk/debug/*.apk)
[[ ${#apks[@]} == 1 && -s ${apks[0]} ]] || { echo "Expected exactly one debug APK." >&2; exit 1; }
apk=${apks[0]}
entries=$(unzip -Z1 "$apk")
for abi in arm64-v8a x86_64; do
    for lib in libthematrix_ffi.so libjnidispatch.so; do
        grep -Fx "lib/$abi/$lib" <<< "$entries"
    done
done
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
