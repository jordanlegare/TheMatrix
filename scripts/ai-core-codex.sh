#!/usr/bin/env bash
# Foreground session. Keep credentials out of the Rust build environment.
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077
unset AI_CORE_TOKEN AI_CORE_PROFILE_KEY AI_CORE_PASSWORD AI_CORE_USERNAME AI_CORE_AGENTS

bootstrap=false
if [[ ${1:-} == --bootstrap ]]; then
    bootstrap=true
    shift
fi
if ! command -v cargo >/dev/null && [[ -r "${HOME}/.cargo/env" ]]; then
    source "${HOME}/.cargo/env"
fi
if ! command -v cargo >/dev/null && [[ $bootstrap == true ]]; then
    [[ $(uname -s)-$(uname -m) == Linux-x86_64 ]] || {
        echo 'Install Rust 1.96+ for this platform.' >&2
        exit 1
    }
    # Use only checkout-local tools. No changes to the user shell or default toolchain.
    toolchain="$PWD/target/ai-core-rust"
    export CARGO_HOME="$toolchain/cargo" RUSTUP_HOME="$toolchain/rustup"
    export PATH="$CARGO_HOME/bin:$PATH"
    if [[ ! -x "$CARGO_HOME/bin/cargo" ]]; then
        mkdir -p "$toolchain"
        installer=$(mktemp "$toolchain/installer.XXXXXXXX")
        trap 'rm -f "$installer"' EXIT
        curl --proto '=https' -fsSL --retry 2 \
            https://static.rust-lang.org/rustup/archive/1.29.3/x86_64-unknown-linux-gnu/rustup-init -o "$installer"
        printf '%s  %s\n' b1c8cb14e30889e7e2999e6b69e62d9e9b9ffc0f4df8180564d306d9680e6c55 "$installer" | sha256sum -c - >&2
        chmod 700 "$installer"
        mv "$installer" "$toolchain/rustup-init"
        "$toolchain/rustup-init" -y --no-modify-path --profile minimal --default-toolchain 1.96.0 >&2
    fi
fi
command -v cargo >/dev/null || { echo 'Install Rust 1.96+ or use --bootstrap on Linux x86-64.' >&2; exit 1; }
exec cargo run --locked --release -p ai-core --bin AI-CORE -- codex "$@"
