#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
case ${1:-} in
    --apk-only)
        echo "APK only. Skipping standalone SDK validation, unit and connected tests."
        bash scripts/mobile/validate-local.sh android --apk-only ;;
    ''|--export-apk)
        bash scripts/mobile/validate-local.sh android --with-app
        gradle -p apps/android :testDebugUnitTest :connectedDebugAndroidTest ;;
    *) echo "Unknown app validation mode: $1" >&2; exit 2 ;;
esac
apks=(apps/android/build/outputs/apk/debug/*.apk)
[[ ${#apks[@]} == 1 && -s ${apks[0]} ]] || { echo "Expected one nonempty APK in apps/android/build/outputs/apk/debug/." >&2; exit 1; }
apk=${apks[0]}
entries=$(unzip -Z1 "$apk")
for abi in arm64-v8a x86_64; do
    for lib in libthematrix_ffi.so libjnidispatch.so; do
        grep -Fx "lib/$abi/$lib" <<< "$entries" || {
            echo "Missing lib/$abi/$lib in $apk. Export stopped." >&2
            exit 1
        }
    done
done
sha256sum "$apk"
if [[ ${1:-} == --export-apk || ${1:-} == --apk-only ]]; then
    dest="$HOME/Downloads/TheMatrix/APK"
    mkdir -p "$dest"
    staged=$(mktemp "$dest/.TheMatrix-debug.XXXXXXXX")
    trap 'rm -f -- "$staged"' EXIT
    cp -- "$apk" "$staged"
    cmp -- "$apk" "$staged"
    mv -fT -- "$staged" "$dest/TheMatrix-debug.apk"
    echo "Exported debug APK: $dest/TheMatrix-debug.apk"
fi
