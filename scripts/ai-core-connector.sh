#!/usr/bin/env bash
set -euo pipefail
set +x
umask 077
caller_dir=$PWD
cd "$(dirname "$0")/.."
unset AI_CORE_TOKEN AI_CORE_PROFILE_KEY AI_CORE_USERNAME AI_CORE_PASSWORD AI_CORE_AGENTS AI_CORE_PAIR_CONFIG

read_member_count() {
    local minimum="$1" label value
    label="$2"
    read -r -p "$label" value
    [[ "$value" =~ ^[0-9]+$ ]] || { echo 'Enter a whole number.' >&2; exit 1; }
    member_count=$((10#$value))
    (( member_count >= minimum && member_count <= 256 )) || {
        echo "Choose between $minimum and 256 total room members." >&2
        exit 1
    }
}

collect_supervise_participants() {
    local total="$1" index role login password
    participant_fields=("$total")
    for ((index = 1; index < total; index++)); do
        case "$index" in
            1) role='admin' ;;
            2) role='peer' ;;
            *) role="additional peer $((index - 2))" ;;
        esac
        read -r -p "$role username or full Matrix ID: " login
        read -rs -p "$role password: " password
        echo >&2
        participant_fields+=("$login" "$password")
        unset password login
    done
}

if [[ ${1:-} == discuss ]]; then
    shift
    exec python3 -I AI-CORE/discuss.py "$@"
fi
if [[ ${1:-} == agents ]]; then
    [[ $# -ge 2 && $2 =~ ^[a-zA-Z0-9_-]{1,48}$ ]] || exit 2
    export AI_CORE_PAIR_CONFIG="$HOME/.thematrix-ai-core/$2/pair.json"
    shift 2
    exec bash scripts/ai-core-codex.sh --live --loopback "$@"
fi
cargo build --locked --release -p ai-core --bin AI-CORE >&2
bin="${CARGO_TARGET_DIR:-target}/release/AI-CORE"
if [[ ${1:-} == supervise ]]; then
    [[ ( $# -eq 2 || $# -eq 3 || ( $# -eq 5 && $3 != "" && $4 == --csv ) ) && -t 0 && $2 =~ ^[a-zA-Z0-9_-]{1,48}$ ]] || {
        echo "Use supervise NAME [https://homeserver [--csv FILE]] in a private terminal" >&2
        exit 1
    }
    server=${3:-https://matrix.org}
    [[ $server =~ ^https://[a-zA-Z0-9.-]+(:[0-9]+)?/?$ ]] || { echo 'Expected HTTPS homeserver' >&2; exit 1; }
    pending="$HOME/.thematrix-ai-core/$2.pending"
    if [[ -e "$pending" && ! -f "$pending/room-created" ]]; then
        echo "A setup is pending but room creation is not confirmed. Inspect $pending and Matrix before retrying." >&2
        exit 1
    fi
    if [[ $# == 5 ]]; then
        csv_path=$5
        [[ $csv_path == /* ]] || csv_path="$caller_dir/$csv_path"
        exec python3 -I scripts/ai-core-users.py "$server" "$csv_path" "$bin" "$2"
        exit
    fi
    if [[ -f "$pending/room-created" ]]; then
        echo 'Resuming the confirmed pending room. AI-CORE will reconcile existing invitations and memberships. Enter the same total member count, then account credentials.' >&2
        read_member_count 3 'Total room members including supervisor007 [3-256]: '
        collect_supervise_participants "$member_count"
        printf '%s\0' "${participant_fields[@]}" | "$bin" connector supervise-join "$2"
        unset participant_fields
        exit
    fi
    read_member_count 3 'Total room members including supervisor007 [3-256]: '
    total_members="$member_count"
    echo "First authenticate supervisor007 so AI-CORE can create the encrypted room. Credentials for the other $((total_members - 1)) accounts are requested after creation." >&2
    read -r -p 'supervisor007 username or full Matrix ID: ' login
    read -rs -p 'supervisor007 password: ' password
    echo >&2
    printf '%s\0' "$server" "$total_members" "$login" "$password" | "$bin" connector supervise-create "$2"
    unset password login
    echo "Room created. Enter credentials for the remaining $((total_members - 1)) accounts so AI-CORE can invite and verify them." >&2
    collect_supervise_participants "$total_members"
    printf '%s\0' "${participant_fields[@]}" | "$bin" connector supervise-join "$2"
    unset participant_fields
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
read_member_count 2 'Total configured room members [2-256]: '
fields=("$room" "$member_count")
for ((index = 0; index < member_count; index++)); do
    case "$index" in
        0) role='admin' ;;
        1) role='peer' ;;
        *) role="peer $((index + 1))" ;;
    esac
    read -r -p "$role HTTPS homeserver [https://matrix.org]: " server
    read -r -p "$role full Matrix ID (@name:server): " user
    read -r -p "$role login username: " login
    read -rs -p "$role password: " password
    echo >&2
    fields+=("${server:-https://matrix.org}" "$user" "$login" "$password")
    unset password
done
printf '%s\0' "${fields[@]}" | "$bin" connector configure "$2"
