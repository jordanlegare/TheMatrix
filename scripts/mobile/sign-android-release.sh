#!/usr/bin/env bash
set -euo pipefail
umask 077
fail() { echo "$*" >&2; exit 1; }
[[ $# == 1 && -s $1 ]] || fail 'Supply the unsigned release APK.'
unsigned=$1
tools="${ANDROID_HOME:?}/build-tools/35.0.0"
[[ -x $tools/apksigner && -x $tools/zipalign ]] || fail 'Install Android SDK Build Tools 35.0.0.'
command -v keytool >/dev/null || fail 'JDK 17 keytool is required.'
command -v flock >/dev/null || fail 'flock is required for signing-key initialization.'
dest="$HOME/Downloads/TheMatrix"
mkdir -p "$dest"
config="${XDG_CONFIG_HOME:-$HOME/.config}/thematrix"
mkdir -p "$config"
keydir="$config/android-release-signing"
exec 9>"$config/.android-release-signing.lock"
flock -x 9
work=$(mktemp -d "$dest/.release-build.XXXXXXXX")
keytmp=''
cleanup() {
    rm -rf -- "$work"
    if [[ -n $keytmp ]]; then rm -rf -- "$keytmp"; fi
}
trap cleanup EXIT
if [[ ! -e $keydir && ! -L $keydir ]]; then
    [[ ! -e $dest/TheMatrix-release.apk ]] ||
        fail 'Existing release APK but signing key is missing. Restore the original signing directory.'
    keytmp=$(mktemp -d "$config/.release-signing.XXXXXXXX")
    python3 -c 'import secrets; print(secrets.token_hex(32))' > "$keytmp/password"
    keytool -genkeypair -storetype PKCS12 -keystore "$keytmp/release.p12" \
        -storepass:file "$keytmp/password" -keypass:file "$keytmp/password" \
        -alias thematrix -keyalg RSA -keysize 3072 -validity 10000 \
        -dname 'CN=TheMatrix Local Android Release' -noprompt
    mv -T -- "$keytmp" "$keydir"
    keytmp=''
    echo "Created local release signing identity in $keydir. Back it up securely."
fi
[[ -d $keydir && ! -L $keydir && -O $keydir && -s $keydir/release.p12 && -s $keydir/password &&
    ! -L $keydir/release.p12 && ! -L $keydir/password &&
    -O $keydir/release.p12 && -O $keydir/password ]] ||
    fail 'Release signing identity is incomplete or invalid. Restore it; never replace an existing key automatically.'
chmod 700 "$keydir"
chmod 600 "$keydir/release.p12" "$keydir/password"
"$tools/zipalign" -P 16 -f 4 "$unsigned" "$work/aligned.apk"
# PKCS12 uses the same password for the store and the private key.
# apksigner consumes successive lines when a password file is referenced
# twice; our persistent credential contains only one line. Omit --key-pass
# so it reuses the store password. Do not prompt for an unexpected key password.
"$tools/apksigner" sign --ks "$keydir/release.p12" --ks-type PKCS12 \
    --ks-key-alias thematrix --ks-pass "file:$keydir/password" \
    --out "$work/signed.apk" "$work/aligned.apk" </dev/null
"$tools/apksigner" verify --verbose --print-certs "$work/signed.apk"
"$tools/zipalign" -c -P 16 4 "$work/signed.apk"
if [[ -e $dest/TheMatrix-release.apk ]]; then
    fingerprint() {
        "$tools/apksigner" verify --print-certs "$1" | grep -F 'certificate SHA-256 digest:'
    }
    old_cert=$(fingerprint "$dest/TheMatrix-release.apk") || fail 'Existing release signature is invalid.'
    new_cert=$(fingerprint "$work/signed.apk") || fail 'New release certificate unavailable.'
    [[ $old_cert == "$new_cert" ]] || fail 'Release signing certificate changed; existing export preserved.'
fi
for abi in arm64-v8a x86_64; do
    unzip -p "$work/signed.apk" "lib/$abi/libthematrix_ffi.so" |
        cmp - "target/mobile/jniLibs/$abi/libthematrix_ffi.so"
    unzip -p "$work/signed.apk" "lib/$abi/libjnidispatch.so" >/dev/null
done
sha256sum "$work/signed.apk"
mv -fT -- "$work/signed.apk" "$dest/TheMatrix-release.apk"
echo "Verified signed device APK: $dest/TheMatrix-release.apk"
