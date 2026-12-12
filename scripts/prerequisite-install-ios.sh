#!/usr/bin/env bash
# TheMatrix iOS SDK workstation setup. Compatible with macOS /bin/bash 3.2.
if [[ ${BASH_SOURCE[0]} != "$0" ]]; then
    echo 'Run this installer with bash. Only source the generated environment file.' >&2
    return 2
fi
set -uo pipefail
die() { echo "$*" >&2; exit 2; }
usage() {
    echo 'Usage: bash scripts/prerequisite-install-ios.sh [--check]'
    echo 'Optional overrides: DEVELOPER_DIR, IOS_SIMULATOR_UDID, CARGO_HOME.'
    echo 'Exit 0 = prerequisites found, 1 = incomplete, 2 = unsupported or cancelled.'
}
(( $# <= 1 )) || die 'Use --help for usage.'
case ${1:-} in
    --check) audit=1 ;;
    '') audit=0 ;;
    --help|-h) usage; exit 0 ;;
    *) usage; exit 2 ;;
esac
[[ $(uname -s) == Darwin && $(uname -m) == arm64 ]] ||
    die 'Use a native arm64 Terminal on an Apple-silicon Mac. Linux, Intel Macs and Rosetta shells cannot run this validation.'
(( EUID != 0 )) || die 'Run as your regular macOS user, without sudo.'
[[ ${HOME:-} == /* && -d $HOME && -O $HOME ]] || die 'HOME must be your own absolute home directory.'
(( audit )) || [[ -t 0 ]] || die 'Use a terminal for setup or --check for a report.'
user=$(id -un) || die 'Cannot detect the current user.'
os=$(sw_vers -productVersion) || die 'Cannot determine macOS version.'
echo "TheMatrix iOS SDK setup for $user on macOS $os (arm64)"
echo "Home: $HOME"
df -h "$HOME" "$PWD" | awk '!seen[$0]++'
echo "File-size limit: $(ulimit -f)    Open files: $(ulimit -n)"
echo 'Allow space for Xcode, Simulator, Cargo and two native libraries.'
case $os in
    15.[3-9]|15.[3-9].*|15.[1-9][0-9]*|26.0|26.0.*|26.1|26.1.*) ;;
    *) die 'Xcode 16.4 requires macOS 15.3 through 26.1.x. See https://developer.apple.com/support/xcode/ before changing macOS.' ;;
esac
cargo_home=${CARGO_HOME:-$HOME/.cargo}
config=${XDG_CONFIG_HOME:-$HOME/.config}/thematrix
envfile="$config/ios-env.sh"
wanted=${IOS_SIMULATOR_UDID:-}
custom=${DEVELOPER_DIR:-}
developer=''
runtime=''
devices=''
work=''
missing=0
export PATH="$cargo_home/bin:/opt/homebrew/bin:$PATH"
if (( audit )); then export RUSTUP_AUTO_INSTALL=0; fi
cleanup() { if [[ -n $work ]]; then rm -rf -- "$work"; fi; }
trap cleanup EXIT
trap 'exit 130' INT TERM
ask() {
    local reply
    read -r -p "$1 [y/N] " reply || die 'Input closed. Rerun to resume.'
    [[ $reply == [Yy] || $reply == [Yy][Ee][Ss] ]]
}
pause() {
    local reply
    read -r -p 'Press Enter here after installation to recheck, or q to quit: ' reply || die 'Input closed.'
    [[ $reply != [Qq] ]] || die 'Stopped. Rerun to resume.'
}
step() {
    local label=$1 probe=$2 install=$3 answer
    while ! "$probe"; do
        printf '\n[MISSING] %s\n' "$label"
        if (( audit )); then missing=$((missing+1)); return 1; fi
        read -r -p '[i] Install/configure  [m] Wait for manual setup  [s] Skip  [q] Quit: ' answer || die 'Input closed.'
        case $answer in
            i|I) "$install" || echo 'Setup incomplete. Retry or complete manually.' ;;
            m|M) pause ;;
            s|S) missing=$((missing+1)); return 1 ;;
            q|Q) die 'Stopped. Rerun to resume.' ;;
            *) echo 'No changes made.' ;;
        esac
        hash -r
    done
    printf '[OK] %s\n' "$label"
}
has() { command -v "$1" >/dev/null 2>&1; }
visit() {
    echo "$1"
    if ask 'Open this page in your browser?'; then open "$1" || echo 'Open the URL manually.'; fi
}

xcode_check() {
    local candidate dir selected
    selected=$(xcode-select -p 2>/dev/null || true)
    for candidate in "$custom" "$selected" /Applications/Xcode*.app "$HOME"/Applications/Xcode*.app; do
        [[ $candidate == /* ]] || continue
        dir=${candidate%/}
        if [[ $dir == *.app ]]; then dir="$dir/Contents/Developer"; fi
        [[ -x $dir/usr/bin/xcodebuild ]] || continue
        if DEVELOPER_DIR="$dir" "$dir/usr/bin/xcodebuild" -version 2>/dev/null | grep -Fx 'Xcode 16.4' >/dev/null; then
            developer=$dir
            export DEVELOPER_DIR="$dir"
            echo "Using $developer"
            return 0
        fi
    done
    echo 'Full Xcode 16.4 is required. Command Line Tools alone are insufficient.'
    return 1
}
xcode_install() {
    local value
    visit 'https://developer.apple.com/download/all/?q=Xcode%2016.4'
    echo 'Sign in to Apple if prompted. Download and expand Xcode 16.4.xip.'
    echo 'Keep other versions. Move this one to /Applications/Xcode_16.4.app.'
    echo 'Open it, review the licence and let first-launch components finish.'
    read -r -p 'Press Enter to rescan, or type the absolute path of your Xcode.app: ' value || die 'Input closed.'
    if [[ -n $value ]]; then custom=$value; fi
}
components_check() {
    local tool
    [[ -n $developer ]] || return 1
    xcodebuild -checkFirstLaunchStatus >/dev/null 2>&1 || return 1
    for tool in clang clang++ swift swiftc git make lipo nm simctl; do
        xcrun --find "$tool" >/dev/null 2>&1 || { echo "Missing Xcode tool: $tool"; return 1; }
    done
    xcrun --sdk iphoneos --show-sdk-path && xcrun --sdk iphonesimulator --show-sdk-path
}
components_install() {
    echo 'Complete the licence and platform setup in the selected Xcode. Enable the iOS platform.'
    open "${developer%/Contents/Developer}" || echo "Open Xcode at $developer manually."
    pause
}
if step 'Xcode 16.4' xcode_check xcode_install; then
    step 'Xcode first launch, compilers, device and simulator SDKs' components_check components_install
fi

# Homebrew is optional. Only install packages that failed a probe.
native_check() {
    local tool
    formulae=''
    for tool in curl shasum tar perl; do
        has "$tool" || { echo "Missing macOS tool: $tool"; return 1; }
    done
    if ! python3 -c 'import sys; sys.exit(sys.version_info < (3,9))' 2>/dev/null; then
        formulae=python
    fi
    if ! has pkg-config; then formulae="${formulae:+$formulae }pkgconf"; fi
    if ! has cmake; then formulae="${formulae:+$formulae }cmake"; fi
    if [[ -n $formulae ]]; then echo "Missing build tools: $formulae"; return 1; fi
    python3 --version
}
native_install() {
    if [[ -z $formulae ]]; then echo 'Restore the missing macOS utilities, then recheck.'; pause; return; fi
    if ! has brew; then
        echo 'Install these tools manually or follow the official Homebrew instructions.'
        visit https://brew.sh/
        pause
        hash -r
    fi
    if has brew && ask "Run brew install $formulae?"; then
        # Only the fixed formula names above are split here.
        brew install $formulae
    fi
}
# The macOS /usr/bin/python3 stub can trigger a developer tools installation.
# Avoid calling it before a full Xcode installation has been located.
if [[ -n $developer ]]; then step 'Python 3.9+, Perl, CMake and pkg-config' native_check native_install; fi

rust_check() {
    local version
    has rustup && has rustc && has cargo || return 1
    version=$(rustc --version 2>/dev/null) || return 1
    echo "$version"
    [[ $version =~ ^rustc\ ([0-9]+)\.([0-9]+)\. ]] || return 1
    (( BASH_REMATCH[1] > 1 || BASH_REMATCH[2] >= 96 )) || return 1
    rustc -vV | grep -Fx 'host: aarch64-apple-darwin' >/dev/null && cargo --version
}
fetch() {
    curl --fail --location --show-error --proto '=https' --proto-redir '=https' \
        --connect-timeout 30 --retry 2 --output "$2" "$1"
}
rust_install() {
    local url digest
    if has rustup; then
        echo 'Install or update the native stable toolchain. Existing directory overrides remain in effect.'
        rustup toolchain install stable-aarch64-apple-darwin --profile minimal || return 1
        if ! rust_check; then
            echo 'For this shell you can select the native toolchain without changing the global default.'
            ask 'Use stable-aarch64-apple-darwin in this environment?' || return 1
            export RUSTUP_TOOLCHAIN=stable-aarch64-apple-darwin
        fi
    else
        url=https://static.rust-lang.org/rustup/dist/aarch64-apple-darwin/rustup-init
        echo "Downloading $url and its official SHA-256 checksum."
        if [[ -z $work ]]; then work=$(mktemp -d) || return 1; fi
        fetch "$url.sha256" "$work/checksum" && fetch "$url" "$work/rustup-init" || return 1
        digest=$(awk 'NR==1 {print $1}' "$work/checksum")
        [[ $digest =~ ^[a-f0-9]{64}$ ]] || return 1
        (cd "$work" && printf '%s  rustup-init\n' "$digest" | shasum -a 256 -c -) || return 1
        chmod 700 "$work/rustup-init" && "$work/rustup-init" --profile minimal --no-modify-path --default-toolchain stable
    fi
}
targets_check() {
    local target installed
    targets=''
    installed=$(rustup target list --installed 2>/dev/null) || return 1
    for target in aarch64-apple-ios aarch64-apple-ios-sim; do
        if ! grep -Fxq "$target" <<<"$installed"; then targets="${targets:+$targets }$target"; fi
    done
    if [[ -n $targets ]]; then echo "Missing Rust targets: $targets"; return 1; fi
}
targets_install() { [[ -n $targets ]] && rustup target add $targets; }
if step 'Native arm64 Rust 1.96+, rustup and Cargo' rust_check rust_install; then
    step 'iOS device and simulator Rust targets' targets_check targets_install
fi

# Read only available iOS 18.x runtimes and iPhones, never physical devices.
sim_list() {
    xcrun simctl list -j | python3 -c '
import json, re, sys
data = json.load(sys.stdin)
runtimes = [r for r in data["runtimes"] if r.get("isAvailable")
            and re.fullmatch(r"com\.apple\.CoreSimulator\.SimRuntime\.iOS-18-\d+(-\d+)?", r["identifier"])]
runtimes.sort(key=lambda r: tuple(map(int, r["version"].split("."))), reverse=True)
for r in runtimes:
    rid = r["identifier"]
    print("runtime", rid)
    for d in data["devices"].get(rid, []):
        if (d.get("isAvailable") and ".iPhone-" in d.get("deviceTypeIdentifier", "")
                and re.fullmatch(r"[0-9a-fA-F-]{36}", d["udid"])):
            print("phone", d["udid"], r["version"], d["state"], d["name"].replace("\n", " "))
for device in data.get("devicetypes", []):
    if device.get("identifier") == "com.apple.CoreSimulator.SimDeviceType.iPhone-16":
        print("model", device["identifier"])
'
}
runtime_check() {
    devices=$(sim_list) || return 1
    runtime=$(awk '$1=="runtime" {print $2;exit}' <<<"$devices")
    [[ -n $runtime ]] || return 1
    echo "Simulator runtime: $runtime"
}
runtime_install() {
    echo 'Xcode Settings > Components also allows manual installation of iOS 18.x.'
    if ask 'Download the iOS Simulator runtime for this Xcode with xcodebuild -downloadPlatform iOS?'; then
        xcodebuild -downloadPlatform iOS
    else
        open "${developer%/Contents/Developer}"
        pause
    fi
}
phone_check() {
    local selected
    devices=$(sim_list) || return 1
    selected=$(awk -v requested="$wanted" '
        $1=="phone" {
            if (requested != "" && $2 == requested) {print $2;exit}
            if (first=="") first=$2
            if ($4=="Booted" && active=="") active=$2
        }
        END {if(requested=="") print (active!="" ? active : first)}
    ' <<<"$devices")
    if [[ -z $selected ]]; then
        echo 'No matching available iOS 18 iPhone. Check Xcode > Window > Devices and Simulators.'
        return 1
    fi
    export IOS_SIMULATOR_UDID="$selected"
    awk -v pick="$selected" '$1=="phone" {print ($2==pick ? "Selected:" : "Available:"),$0}' <<<"$devices"
}
phone_install() {
    local model
    if [[ -n $wanted ]] && ask 'Ignore the unavailable IOS_SIMULATOR_UDID and auto-select an available iPhone?'; then
        wanted=''
        if phone_check; then return 0; fi
    fi
    model=$(awk '$1=="model" {print $2;exit}' <<<"$devices")
    if [[ -n $model && -n $runtime ]] && ask "Create an iPhone 16 simulator named TheMatrix-Test on $runtime?"; then
        wanted=$(xcrun simctl create TheMatrix-Test "$model" "$runtime") || return 1
    else
        echo 'Create an iPhone on iOS 18 in Xcode > Window > Devices and Simulators.'
        open "${developer%/Contents/Developer}"
        wanted=''
        pause
    fi
}
if [[ -n $developer ]] && components_check >/dev/null && python3 -c 'import json' 2>/dev/null; then
    if step 'iOS 18 simulator runtime' runtime_check runtime_install; then
        step 'Available iPhone simulator' phone_check phone_install
    fi
else
    echo 'Simulator checks deferred until Xcode and Python are ready.'
    missing=$((missing+1))
fi
if (( missing )); then
    echo 'Setup incomplete. Resolve the reported items and rerun. No build was started.'
    exit 1
fi
echo 'Local iOS SDK prerequisites found. Native compilation and tests are separate.'
(( !audit )) || exit 0

if ask 'Choose a different simulator by UDID?'; then
    read -r -p 'Paste an available iPhone UDID: ' wanted || die 'Input closed.'
    phone_check || die 'Unknown simulator. Rerun to select another.'
fi
if ask 'Boot this iPhone simulator and open Simulator?'; then
    xcrun simctl bootstatus "$IOS_SIMULATOR_UDID" -b || die 'Simulator boot failed.'
    open "$developer/Applications/Simulator.app" --args -CurrentDeviceUDID "$IOS_SIMULATOR_UDID" ||
        die 'Open Simulator from the selected Xcode.'
fi

# Write an opt-in shell fragment for Bash and zsh. Do not switch system Xcode.
exports() {
    printf 'export DEVELOPER_DIR=%q\n' "$developer"
    printf 'export IOS_SIMULATOR_UDID=%q\n' "$IOS_SIMULATOR_UDID"
    printf 'export IPHONEOS_DEPLOYMENT_TARGET=15.0\n'
    printf 'export PATH=%q:"$PATH"\n' "$cargo_home/bin:/opt/homebrew/bin"
    if [[ ${RUSTUP_TOOLCHAIN:-} == stable-aarch64-apple-darwin ]]; then
        echo 'export RUSTUP_TOOLCHAIN=stable-aarch64-apple-darwin'
    fi
}
if ask "Save the selected environment in $envfile?"; then
    mkdir -p "$config" || die 'Cannot create configuration directory.'
    envtmp=$(mktemp "$config/ios-env.XXXXXXXX") || die 'Cannot create environment file.'
    exports >"$envtmp" || { rm -f "$envtmp"; die 'Cannot write environment file.'; }
    if [[ -L $envfile || -d $envfile ]]; then
        rm -f "$envtmp"
        die 'Refusing to replace a directory or symlink.'
    elif [[ -f $envfile ]] && cmp -s "$envtmp" "$envfile"; then
        rm -f "$envtmp"
    elif [[ ! -e $envfile ]] || ask "Replace existing $envfile?"; then
        mv -f "$envtmp" "$envfile" || die 'Unable to install environment file.'
    else
        rm -f "$envtmp"
        echo 'Existing file left unchanged. Use these commands for this session:'
        exports
        exit 0
    fi
    printf 'In the current terminal run: source %q\n' "$envfile"
    case ${SHELL:-} in
        */zsh) rc="${ZDOTDIR:-$HOME}/.zshrc" ;;
        */bash) rc="$HOME/.bash_profile" ;;
        *) rc='' ;;
    esac
    printf -v line '[[ -r %q ]] && source %q' "$envfile" "$envfile"
    if [[ -n $rc ]] && ! grep -Fqx "$line" "$rc" 2>/dev/null &&
        ask "Load these settings (including Xcode 16.4) in future shells via $rc?"; then
        printf '\n%s\n' "$line" >>"$rc" || die 'Unable to update shell profile.'
    fi
else
    echo 'Run the following in the current terminal:'
    exports
fi
echo 'From the TheMatrix repository root run:'
echo '  bash scripts/mobile/validate-local.sh ios'
echo 'Expected archive: target/mobile/validated-ios.*/TheMatrixEngine-iOS.tar.gz'
echo 'This validates the Swift SDK and XCFramework. No app signing or distribution is performed.'
