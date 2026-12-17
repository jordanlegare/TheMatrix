#!/usr/bin/env bash
set -euo pipefail
set +x
umask 077
cd "$(dirname "$0")/.."
unset AI_CORE_TOKEN AI_CORE_PROFILE_KEY AI_CORE_USERNAME AI_CORE_PASSWORD AI_CORE_AGENTS AI_CORE_PAIR_CONFIG
if [[ ${1:-} == agents ]]; then
    [[ $# -ge 2 && $2 =~ ^[a-zA-Z0-9_-]{1,48}$ ]] || exit 2
    export AI_CORE_PAIR_CONFIG="$HOME/.thematrix-ai-core/$2/pair.json"
    shift 2
    exec bash scripts/ai-core-codex.sh --live --loopback "$@"
fi
cargo build --locked --release -p ai-core --bin AI-CORE >&2
bin="${CARGO_TARGET_DIR:-target}/release/AI-CORE"
if [[ ${1:-} == supervise ]]; then
    [[ $# -ge 2 && $# -le 3 && -t 0 && $2 =~ ^[a-zA-Z0-9_-]{1,48}$ ]] || {
        echo "Use supervise NAME [https://homeserver] in a private terminal" >&2
        exit 1
    }
    server=${3:-https://matrix.org}
    [[ $server =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?/?$ ]] || { echo 'Expected HTTPS homeserver' >&2; exit 1; }
    pending="$HOME/.thematrix-ai-core/$2.pending"
    if [[ -f "$pending/invitations-started" ]]; then
        echo "An invitation may already have been sent for this room. Inspect room membership before retrying." >&2
        exit 1
    fi
    if [[ -e "$pending" && ! -f "$pending/room-created" ]]; then
        echo "A setup is pending but room creation is not confirmed. Inspect $pending and Matrix before retrying." >&2
        exit 1
    fi
    if [[ -f "$pending/room-created" ]]; then
        echo 'Reusing the confirmed pending room. Enter admin and peer credentials to continue.' >&2
        fields=()
        for role in admin peer; do
            read -r -p "$role username or full Matrix ID: " login
            read -rs -p "$role password: " password
            echo >&2
            fields+=("$login" "$password")
            unset password login
        done
        printf '%s\0' "${fields[@]}" | "$bin" connector supervise-join "$2"
        unset fields
        exit
    fi
    echo "First authenticate supervisor007 so AI-CORE can create the encrypted room. Admin and peer credentials are requested after creation." >&2
    read -r -p 'supervisor007 username or full Matrix ID: ' login
    read -rs -p 'supervisor007 password: ' password
    echo >&2
    printf '%s\0' "$server" "$login" "$password" | "$bin" connector supervise-create "$2"
    unset password login
    echo 'Room created. Enter the two participant logins so AI-CORE can invite them.' >&2
    fields=()
    for role in admin peer; do
        read -r -p "$role username or full Matrix ID: " login
        read -rs -p "$role password: " password
        echo >&2
        fields+=("$login" "$password")
        unset password login
    done
    printf '%s\0' "${fields[@]}" | "$bin" connector supervise-join "$2"
    unset fields
    exit
fi
if [[ ${1:-} == add-supervisor ]]; then
    [[ $# == 2 && -t 0 && $2 =~ ^[a-zA-Z0-9_-]{1,48}$ ]] || {
        echo "Use add-supervisor PROFILE in a private terminal" >&2
        exit 1
    }
    echo 'This invites @supervisor007 to the selected encrypted room and keeps that account joined.' >&2
    read -r -p 'supervisor007 HTTPS homeserver [https://matrix.org]: ' server
    read -r -p 'supervisor007 full Matrix ID (@supervisor007:server): ' user
    read -r -p 'supervisor007 login username: ' login
    read -rs -p 'supervisor007 password: ' password
    echo >&2
    fields=("${server:-https://matrix.org}" "$user" "$login" "$password")
    printf '%s\0' "${fields[@]}" | "$bin" connector add-supervisor "$2"
    unset password fields
    exit
fi
if [[ ${1:-} != configure ]]; then
    exec "$bin" connector "$@"
fi
[[ $# == 2 && -t 0 ]] || { echo "Use configure NAME in your private terminal" >&2; exit 1; }
read -r -p 'Exact encrypted room ID: ' room
fields=("$room")
for role in admin peer; do
    read -r -p "$role HTTPS homeserver [https://matrix.org]: " server
    read -r -p "$role full Matrix ID (@name:server): " user
    read -r -p "$role login username: " login
    read -rs -p "$role password: " password
    echo >&2
    fields+=("${server:-https://matrix.org}" "$user" "$login" "$password")
    unset password
done
printf '%s\0' "${fields[@]}" | "$bin" connector configure "$2"
