#!/usr/bin/env bash
# Guided Linux workstation setup for TheMatrix's Android validation scripts.
# Run as the developer, never with sudo. No downloads or installs in --check.
if [[ ${BASH_SOURCE[0]} != "$0" ]]; then
    echo 'Run this file with bash, do not source it.' >&2
    return 2
fi
set -uo pipefail
case ${1:-} in
    --check) audit=1 ;;
    --check-build) audit=2 ;;
    '') audit=0 ;;
    --help|-h)
        echo 'Usage: bash scripts/prerequisite-install.sh [--check|--check-build]'
        echo 'Use --check-build to audit compilation prerequisites without requiring KVM or an AVD.'
        echo 'Set ANDROID_HOME, JAVA_HOME or GRADLE_HOME first for custom locations.'
        echo 'Exit 0 = prerequisites found, 1 = missing, 2 = unsupported or cancelled.'
        exit 0 ;;
    *) echo 'Unknown option. Use --help.' >&2; exit 2 ;;
esac
(( $# <= 1 )) || { echo "Use --help for usage." >&2; exit 2; }
die() { echo "$*" >&2; exit 2; }
[[ $(uname -sm) == 'Linux x86_64' ]] || die 'Android validation requires Linux x86_64.'
(( EUID != 0 )) || die 'Run as your regular user without sudo. Only system steps use sudo.'
[[ ${HOME:-} == /* && -d $HOME && -O $HOME ]] || die 'HOME must be your own absolute home directory.'
(( audit )) || [[ -t 0 ]] || die 'Interactive setup needs a terminal. Use --check for a report.'
user=$(id -un) || die 'Cannot detect user.'
sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}
cargo_home=${CARGO_HOME:-$HOME/.cargo}
config="${XDG_CONFIG_HOME:-$HOME/.config}/thematrix"
envfile="$config/android-env.sh"
opt="$HOME/.local/opt"
ndk=28.2.13676358
image='system-images;android-35;google_apis;x86_64'
avd=thematrix-m3
work=''
missing=()
cleanup() { if [[ -n $work ]]; then rm -rf -- "$work"; fi; }
trap cleanup EXIT
trap 'exit 130' INT TERM
has() { command -v "$1" >/dev/null 2>&1; }
ask() {
    printf '%s [y/N] ' "$1"
    local reply
    read -r reply || die 'Input closed. Rerun to resume.'
    [[ $reply == [Yy] || $reply == [Yy][Ee][Ss] ]]
}
pause() {
    local reply
    read -r -p 'Return here and press Enter to check again, or q to quit: ' reply || die 'Input closed.'
    [[ $reply != [Qq] ]] || die 'Stopped. Rerun to resume.'
    hash -r
}
# Check first, install only when explicitly requested, always probe again.
step() {
    local label=$1 probe=$2 install=$3 answer
    while ! "$probe"; do
        printf '\n[MISSING] %s\n' "$label"
        if (( audit )); then missing+=("$label"); return; fi
        printf '  [i] Install or configure   [m] Manual installation   [s] Skip   [q] Quit\n'
        read -r -p 'Choose: ' answer || die 'Input closed.'
        case $answer in
            i|I) "$install" || echo 'Setup incomplete. Retry, finish manually, or skip.' ;;
            m|M) echo 'Use another terminal or the application installer. Existing PATH entries are rechecked.'
                 if [[ $probe == tools_check || $probe == sdk_check ]]; then
                     echo "Android Studio > SDK Manager: use $sdk and install Android SDK Command-line Tools (latest)."
                     echo 'Android Studio is optional: https://developer.android.com/studio'
                     if has xdg-open && ask 'Open the official Android Studio download page?'; then
                         xdg-open https://developer.android.com/studio || echo 'Open the link manually.'
                     fi
                 fi
                 pause ;;
            s|S) missing+=("$label"); return ;;
            q|Q) die 'Stopped. Completed steps are retained. Rerun to resume.' ;;
            *) echo 'No changes made.' ;;
        esac
        hash -r
    done
    echo "[OK] $label"
}

echo "TheMatrix Android setup for $user on $(uname -sm)"
if (( audit )); then export RUSTUP_AUTO_INSTALL=0; fi
echo "Home: $HOME    Current directory: $PWD"
df -h "$HOME" "$PWD" | awk '!seen[$0]++'
echo "File-size limit: $(ulimit -f)    Open files: $(ulimit -n)"
[[ $(ulimit -f) == unlimited ]] || echo 'Warning: a file-size limit can interrupt Rust builds. Review ulimit -Sf.'
echo 'Allow space for Cargo, two Android targets, Gradle, the NDK and an emulator.'
if [[ -z ${ANDROID_HOME:-}${ANDROID_SDK_ROOT:-} ]]; then
    for candidate in "$HOME/Android/Sdk" "$HOME/Android/sdk" /opt/android-sdk /usr/lib/android-sdk; do
        if [[ -d $candidate ]]; then sdk=$candidate; break; fi
    done
fi
if (( !audit )); then
    echo 'The CLI setup does not require Android Studio. For GUI installation choose Manual at the SDK prompts.'
    read -r -p "Android SDK directory (absolute path, Enter for $sdk): " choice || die 'Input closed.'
    sdk=${choice:-$sdk}
fi
[[ $sdk == /* && $sdk != / && $sdk != *:* && $sdk != *$'\n'* ]] || die 'Invalid SDK directory.'
echo "Android SDK: $sdk"
export ANDROID_HOME="$sdk" ANDROID_SDK_ROOT="$sdk" ANDROID_NDK_ROOT="$sdk/ndk/$ndk"
export PATH="$cargo_home/bin:$PATH"
manager=''
if has apt-get; then manager=apt; elif has dnf; then manager=dnf; fi
packages() {
    case $manager in
        apt) echo "sudo apt-get update && sudo apt-get install $*"
             ask 'Proceed with these package manager commands?' || return 1
             sudo apt-get update && sudo apt-get install "$@" ;;
        dnf) echo "sudo dnf install $*"
             ask 'Proceed with this package manager command?' || return 1
             sudo dnf install "$@" ;;
        *) echo 'Install the listed dependencies with your distribution package manager.'
           pause ;;
    esac
}
host_check() {
    local cmd pkg
    needed=()
    for cmd in git curl unzip zip tar gzip make gcc g++ perl pkg-config python3 cmake clang sha256sum; do
        pkg=$cmd
        case $cmd in
            sha256sum) pkg=coreutils ;;
            g++) [[ $manager != dnf ]] || pkg=gcc-c++ ;;
            pkg-config) [[ $manager != dnf ]] || pkg=pkgconf-pkg-config ;;
        esac
        if ! has "$cmd"; then needed+=("$pkg")
        elif [[ $cmd == python3 ]] && ! python3 -c 'import sys; sys.exit(sys.version_info < (3,9))'; then
            needed+=(python3)
        fi
    done
    if [[ ! -r /usr/include/stdio.h ]]; then
        if [[ $manager == dnf ]]; then needed+=(glibc-devel); else needed+=(libc6-dev); fi
    fi
    if ! pkg-config --exists openssl 2>/dev/null; then
        if [[ $manager == dnf ]]; then needed+=(openssl-devel); else needed+=(libssl-dev); fi
    fi
    [[ -r /etc/ssl/certs/ca-certificates.crt || -r /etc/pki/tls/certs/ca-bundle.crt ]] || needed+=(ca-certificates)
    if (( ${#needed[@]} )); then echo "Needed packages: ${needed[*]} (Python >=3.9)"; return 1; fi
}
host_install() { packages "${needed[@]}"; }
step 'Native build tools and Python 3.9+' host_check host_install

# Never pipe a download into a shell. Verify the archive before extracting.
download() {
    local url=$1 name=$2 digest=$3
    if [[ -z $work ]]; then work=$(mktemp -d) || return 1; fi
    echo "Downloading $url"
    curl --fail --location --show-error --proto '=https' --proto-redir '=https' \
        --connect-timeout 30 --retry 2 --output "$work/$name" "$url" || return 1
    (cd "$work" && printf '%s  %s\n' "$digest" "$name" | sha256sum --check -)
}
install_zip() {
    local dest=$1 source=$2 url=$3 digest=$4 stage
    [[ ! -e $dest && ! -L $dest ]] || { echo "Will not overwrite $dest. Repair manually."; return 1; }
    download "$url" tools.zip "$digest" || return 1
    stage=$(mktemp -d "$work/unpack.XXXXXXXX") || return 1
    unzip -q "$work/tools.zip" -d "$stage" && mkdir -p "$(dirname "$dest")" &&
        mv -nT "$stage/$source" "$dest"
}
jdk_check() {
    local home javac
    javac=$(command -v javac || true)
    if [[ -n $javac ]]; then javac=$(dirname "$(dirname "$(readlink -f "$javac")")"); fi
    for home in "${JAVA_HOME:-}" "$javac" /usr/lib/jvm/*17* "$HOME"/.jdks/*17* "$opt"/*17*; do
        [[ -n $home && -x $home/bin/java && -x $home/bin/javac && -x $home/bin/jar && -x $home/bin/keytool ]] || continue
        [[ $("$home/bin/javac" -version 2>&1) == 'javac 17.'* ]] || continue
        export JAVA_HOME="$home" PATH="$home/bin:$PATH"
        echo "Using JDK $home"
        return 0
    done
    return 1
}
jdk_install() {
    local meta url digest stage dest="$opt/temurin-17"
    if ask 'Download a user-local Eclipse Temurin JDK 17 instead of using system packages?'; then
        [[ ! -e $dest && ! -L $dest ]] || { echo "Will not overwrite $dest."; return 1; }
        meta=$(curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
            'https://api.adoptium.net/v3/assets/latest/17/hotspot?architecture=x64&image_type=jdk&os=linux&vendor=eclipse' |
            python3 -c 'import json,sys; p=json.load(sys.stdin)[0]["binary"]["package"]; print(p["link"],p["checksum"])') || return 1
        read -r url digest <<<"$meta"
        [[ $url == https://github.com/adoptium/temurin17-binaries/releases/download/*tar.gz && $digest =~ ^[a-f0-9]{64}$ ]] || return 1
        download "$url" jdk.tar.gz "$digest" || return 1
        stage=$(mktemp -d "$work/jdk.XXXXXXXX") || return 1
        tar -xzf "$work/jdk.tar.gz" -C "$stage" --strip-components=1 &&
            mkdir -p "$opt" && mv -nT "$stage" "$dest"
    elif [[ $manager == dnf ]]; then packages java-17-openjdk-devel
    else packages openjdk-17-jdk
    fi
}
step 'Java development kit 17' jdk_check jdk_install

gradle_check() {
    local home bin
    bin=$(command -v gradle || true)
    if [[ -n $bin ]]; then bin=$(dirname "$(dirname "$(readlink -f "$bin")")"); fi
    for home in "${GRADLE_HOME:-}" "$bin" "$opt/gradle-8.10.2" "$HOME/.sdkman/candidates/gradle/8.10.2" /opt/gradle-8.10.2; do
        [[ -n $home && -x $home/bin/gradle ]] || continue
        "$home/bin/gradle" --version 2>/dev/null | grep -Fx 'Gradle 8.10.2' >/dev/null || continue
        export GRADLE_HOME="$home" PATH="$home/bin:$PATH"
        echo "Using Gradle $home"
        return 0
    done
    return 1
}
gradle_install() {
    install_zip "$opt/gradle-8.10.2" gradle-8.10.2 \
        https://services.gradle.org/distributions/gradle-8.10.2-bin.zip \
        31c55713e40233a8303827ceb42ca48a47267a0ad4bab9177123121e71524c26
}
step 'Gradle 8.10.2' gradle_check gradle_install

rust_check() {
    local version
    has rustup && has cargo && has rustc || return 1
    version=$(rustc --version 2>/dev/null) || return 1
    echo "$version"
    [[ $version =~ ^rustc\ ([0-9]+)\.([0-9]+)\. ]] || return 1
    (( BASH_REMATCH[1] > 1 || BASH_REMATCH[2] >= 96 )) && cargo --version
}
rust_install() {
    if ! has rustup; then
        echo 'Install official rustup with the minimal stable toolchain, without editing PATH.'
        download https://static.rust-lang.org/rustup/archive/1.28.2/x86_64-unknown-linux-gnu/rustup-init \
            rustup-init 20a06e644b0d9bd2fbdbfd52d42540bdde820ea7df86e92e533c073da0cdd43c || return 1
        chmod 700 "$work/rustup-init" && "$work/rustup-init" --profile minimal --no-modify-path --default-toolchain stable
    else
        echo 'Updating stable. A project override may still require manual adjustment.'
        rustup update stable
    fi
}
step 'Rust 1.96+, Cargo and rustup' rust_check rust_install
targets_check() {
    local installed target
    targets=()
    installed=$(rustup target list --installed 2>/dev/null) || return 1
    for target in aarch64-linux-android x86_64-linux-android; do
        grep -Fxq "$target" <<<"$installed" || targets+=("$target")
    done
    if (( ${#targets[@]} )); then echo "Missing Rust targets: ${targets[*]}"; return 1; fi
}
targets_install() { (( ${#targets[@]} )) && rustup target add "${targets[@]}"; }
step 'Rust Android targets for ARM64 and x86_64' targets_check targets_install

tools_check() {
    local dir
    for dir in "$sdk/cmdline-tools/latest/bin" "$sdk"/cmdline-tools/*/bin; do
        if [[ -x $dir/sdkmanager && -x $dir/avdmanager ]]; then
            tools=$dir
            export PATH="$tools:$PATH"
            return 0
        fi
    done
    return 1
}
tools_install() {
    echo 'Review the Android SDK licence at https://developer.android.com/studio#command-tools'
    ask 'Do you accept the Android SDK terms and want to download the Linux command-line tools?' || return 1
    install_zip "$sdk/cmdline-tools/latest" cmdline-tools \
        https://dl.google.com/android/repository/commandlinetools-linux-13114758_latest.zip \
        7ec965280a073311c339e571cd5de778b9975026cfcbe79f2b1cdcb1e15317ee
}
tools="$sdk/cmdline-tools/latest/bin"
step 'Android SDK command-line tools (sdkmanager and avdmanager)' tools_check tools_install
build="$sdk/build-tools/35.0.0"
export PATH="$tools:$sdk/platform-tools:$sdk/emulator:$build:$PATH"
sdk_check() {
    local llvm=$ANDROID_NDK_ROOT/toolchains/llvm/prebuilt/linux-x86_64/bin t
    sdk_needed=()
    [[ -x $sdk/platform-tools/adb ]] || sdk_needed+=(platform-tools)
    [[ -s $sdk/platforms/android-35/android.jar ]] || sdk_needed+=('platforms;android-35')
    [[ -x $build/zipalign && -x $build/apksigner && -x $build/aapt2 ]] || sdk_needed+=('build-tools;35.0.0')
    for t in aarch64-linux-android26-clang x86_64-linux-android26-clang \
        aarch64-linux-android26-clang++ x86_64-linux-android26-clang++ llvm-ar llvm-ranlib llvm-nm llvm-readelf; do
        if [[ ! -x $llvm/$t ]]; then sdk_needed+=("ndk;$ndk"); break; fi
    done
    if (( audit != 2 )); then
        [[ -x $sdk/emulator/emulator ]] || sdk_needed+=(emulator)
        [[ -s $sdk/system-images/android-35/google_apis/x86_64/system.img ]] || sdk_needed+=("$image")
    fi
    if (( ${#sdk_needed[@]} )); then
        printf '  Missing SDK package: %s\n' "${sdk_needed[@]}"
        return 1
    fi
}
sdk_install() {
    [[ -x $tools/sdkmanager ]] || { echo 'Install command-line tools first.'; return 1; }
    echo 'Review the licence prompts directly in sdkmanager. Downloads can take several GB.'
    "$tools/sdkmanager" --sdk_root="$sdk" --licenses &&
        "$tools/sdkmanager" --sdk_root="$sdk" "${sdk_needed[@]}"
}
step 'API 35, build tools, platform tools, NDK, emulator and system image' sdk_check sdk_install

kvm_check() {
    [[ -c /dev/kvm && -r /dev/kvm && -w /dev/kvm ]] || return 1
    [[ ! -x $sdk/emulator/emulator ]] || "$sdk/emulator/emulator" -accel-check
}
kvm_install() {
    if [[ ! -c /dev/kvm ]]; then
        echo 'Enable Intel VT-x or AMD-V in firmware and verify the Linux KVM modules.'
        echo 'If you need to reboot, quit and rerun this script after logging back in.'
        if [[ $manager == apt || $manager == dnf ]] && ask 'Install qemu-kvm via the package manager?'; then
            packages qemu-kvm || return 1
        fi
    elif [[ ! -r /dev/kvm || ! -w /dev/kvm ]]; then
        if getent group kvm >/dev/null && ! id -nG "$user" | tr ' ' '\n' | grep -Fxq kvm; then
            if ask "Grant $user access to virtualization with sudo usermod -aG kvm?"; then
                sudo usermod -aG kvm "$user" || return 1
            fi
        fi
        echo 'Log out and back in for group changes. Skip this step now and rerun after login.'
    else
        echo 'Review emulator -accel-check and resolve the reported acceleration issue.'
        pause
    fi
}
if (( audit != 2 )); then
    step 'KVM hardware acceleration and current user access' kvm_check kvm_install
fi

avd_check() {
    [[ -x $sdk/emulator/emulator ]] || return 1
    local names
    names=$("$sdk/emulator/emulator" -list-avds) || return 1
    if [[ -n $names ]]; then printf 'Existing virtual devices:\n%s\n' "$names"; fi
    local candidate base
    base=${ANDROID_AVD_HOME:-${ANDROID_USER_HOME:-$HOME/.android}/avd}
    if grep -Fxq "$avd" <<<"$names"; then
        if [[ ! -f $base/$avd.avd/config.ini ]] ||
            grep -Eq '^abi[.]type[[:space:]]*=[[:space:]]*x86_64[[:space:]]*$' "$base/$avd.avd/config.ini"; then
            return 0
        fi
        echo "$avd has an incompatible ABI. Choose another x86_64 AVD."
    fi
    while read -r candidate; do
        [[ $candidate =~ ^[A-Za-z0-9_.-]+$ ]] || continue
        if grep -Eq '^abi[.]type[[:space:]]*=[[:space:]]*x86_64[[:space:]]*$' "$base/$candidate.avd/config.ini" 2>/dev/null; then
            avd=$candidate
            echo "Found x86_64 emulator $avd. Use only disposable test profiles."
            return 0
        fi
    done <<<"$names"
    return 1
}
avd_install() {
    local choice
    read -r -p "Existing x86_64 AVD name, or Enter to create $avd: " choice || die 'Input closed.'
    if [[ -n $choice ]]; then
        [[ $choice =~ ^[A-Za-z0-9_.-]+$ ]] || return 1
        avd=$choice
        return 0
    fi
    [[ -x $tools/avdmanager ]] || return 1
    if "$sdk/emulator/emulator" -list-avds | grep -Fx "$avd" >/dev/null; then
        echo 'This name is already taken. Choose another name in Android Studio.'
        return 1
    fi
    echo 'Use the default hardware profile or answer the avdmanager questions.'
    "$tools/avdmanager" create avd -n "$avd" -k "$image"
}
if (( audit != 2 )); then
    step 'Disposable Android emulator profile (thematrix-m3)' avd_check avd_install
fi

if (( ${#missing[@]} )); then
    printf '\nOutstanding prerequisites:\n'
    printf '  - %s\n' "${missing[@]}"
    echo 'Complete these steps and rerun the installer. No build was started.'
    exit 1
fi
if (( audit == 2 )); then
    echo 'Android compilation prerequisites found. Emulator setup was not checked.'
else
    echo 'Static prerequisites found. A running x86_64 emulator is required for validation.'
fi
(( !audit )) || exit 0

write_environment() {
    local tmp line
    mkdir -p "$config" || return 1
    tmp=$(mktemp "$config/env.XXXXXXXX") || return 1
    {
        printf '# Generated by TheMatrix prerequisite-install.sh for Bash\n'
        printf 'export JAVA_HOME=%q\nexport GRADLE_HOME=%q\n' "$JAVA_HOME" "$GRADLE_HOME"
        printf 'export ANDROID_HOME=%q\nexport ANDROID_SDK_ROOT=%q\n' "$sdk" "$sdk"
        printf 'export ANDROID_NDK_ROOT=%q\n' "$ANDROID_NDK_ROOT"
        printf 'export PATH=%q:"$PATH"\n' "$tools:$sdk/platform-tools:$sdk/emulator:$build:$GRADLE_HOME/bin:$JAVA_HOME/bin:$cargo_home/bin"
    } >"$tmp" || { rm -f "$tmp"; return 1; }
    if [[ -e $envfile || -L $envfile ]]; then
        if cmp -s "$tmp" "$envfile"; then
            rm -f "$tmp"
        elif ask "Replace existing $envfile with this configuration?"; then
            mv -T "$tmp" "$envfile" || return 1
        else
            rm -f "$tmp"
            return 1
        fi
    else
        mv -T "$tmp" "$envfile" || return 1
    fi
    printf 'For the current terminal after setup, run: source %q\n' "$envfile"
    printf -v line '[[ -r %q ]] && source %q' "$envfile" "$envfile"
    if ! grep -Fqx "$line" "$HOME/.bashrc" 2>/dev/null && ask 'Append one source line to ~/.bashrc for future Bash terminals?'; then
        printf '\n%s\n' "$line" >>"$HOME/.bashrc" || return 1
    fi
}
if ask "Save this toolchain environment to $envfile?"; then
    write_environment || echo 'Environment not saved. Check permissions and rerun.'
else
    printf 'Temporary exports for your current Bash shell:\n'
    for name in ANDROID_HOME ANDROID_NDK_ROOT ANDROID_SDK_ROOT JAVA_HOME GRADLE_HOME PATH; do
        printf 'export %s=%q\n' "$name" "${!name}"
    done
fi

# Only inspect emulator serials. Never select a physical phone for instrumentation.
ready_device() {
    local serial
    while read -r serial; do
        [[ $serial =~ ^emulator-[0-9]+$ ]] || continue
        [[ $(adb -s "$serial" shell getprop ro.kernel.qemu | tr -d '\r') == 1 ]] || continue
        [[ $(adb -s "$serial" shell getprop ro.product.cpu.abi | tr -d '\r') == x86_64 ]] || continue
        [[ $(adb -s "$serial" shell getprop sys.boot_completed | tr -d '\r') == 1 ]] || continue
        printf 'Ready emulator. In your build terminal run: export ANDROID_SERIAL=%q\n' "$serial"
        return 0
    done < <(adb devices | awk '$2=="device" {print $1}')
    return 1
}
printf 'Launch command: emulator -avd %q\n' "$avd"
if ask 'Check running emulators with adb and optionally start one?'; then
    if ! ready_device; then
        if ask "Launch $avd now?"; then
            mkdir -p "$config" || die 'Cannot create log directory.'
            log=$(mktemp "$config/emulator.XXXXXXXX") || die 'Cannot create emulator log.'
            nohup "$sdk/emulator/emulator" -avd "$avd" >"$log" 2>&1 </dev/null &
            echo "Emulator log: $log"
        fi
        until ready_device; do
            echo 'Wait for a disposable x86_64 emulator to boot, or start it in Android Studio.'
            pause
        done
    fi
fi
echo 'From the repository root, with only your disposable emulator connected:'
printf '  bash scripts/mobile/build-android.sh --avd %q\n' "$avd"
echo 'This builds, exports to ~/Downloads/TheMatrix/APK and launches the debug APK. No release key is used.'
