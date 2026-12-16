# AI-CORE

AI-CORE runs one [TheMatrix SDK](../docs/sdk.md) engine for a local agent. It calls the Rust methods exported by [thematrix-ffi](../crates/thematrix-ffi/src/lib.rs) directly, without a foreign ABI round trip. Hyper and Tokio provide HTTP/1.1 and JSON over IPv4 loopback. Bring your own agent or model. There is no model inference, desktop UI, Python runtime or hosted AI dependency.

## Build and run

Use the repository's Rust 1.96+ toolchain and native build prerequisites (including a C toolchain, Make and Perl for the existing bundled dependencies). From the repository root, run these commands in Bash.

```bash
bash scripts/build-ai-core.sh
umask 077
export AI_CORE_HOME="$HOME/.thematrix-ai"
mkdir -p "$AI_CORE_HOME"
export AI_CORE_TOKEN="$(target/release/AI-CORE generate-secret)"
target/release/AI-CORE
```

The script also accepts `run` (build and start with existing settings) and `test`. Cargo alone works with `cargo build --locked --release -p ai-core`. Adjust the executable path for a custom Cargo target directory. Stop with Ctrl+C or SIGTERM on Unix. Shutdown releases the SDK profile without leaving the room.

- **HTTP** listens only on `127.0.0.1:4001`. Stop any other program using that port, including a desktop peer listening on the default port.
- **P2P** uses TCP and QUIC on port 4002 by default. Set `AI_CORE_P2P_PORT` to another free nonzero port except 4001. Peer networking is separate from the local HTTP listener.
- **Storage** uses separate `data` and `downloads` directories below the absolute `AI_CORE_HOME`. Use a private, dedicated profile. Do not point it at a running desktop or mobile profile.
- **Offline** is the default. A new profile may have no peers or offers. Without a profile key the SDK uses its unprotected offline identity. For persistent protected storage, supply the same profile key from the first launch onward.

## Connect an existing Matrix account

First join the intended encrypted room with your Matrix client. Stop AI-CORE and supply these environment variables to the server process through a trusted launcher or secret manager.

| Variable | Value |
| --- | --- |
| `AI_CORE_TOKEN` | Random 64-character hex bearer token. Rotate it by restarting with a new token. |
| `AI_CORE_PROFILE_KEY` | A separate 64-character hex secret from `AI-CORE generate-secret`. Store it securely and reuse it across restarts. Back up an existing profile before unlocking it for the first time because the SDK may migrate its identity. |
| `AI_CORE_HOMESERVER` | HTTPS homeserver URL such as `https://matrix.example.org` |
| `AI_CORE_ROOM_ID` | Exact encrypted room ID such as `!abc:example.org`, quoted literally in the shell |
| `AI_CORE_USERNAME`, `AI_CORE_PASSWORD` | Both on first login. Omit both on subsequent starts to restore the stored session, including after a successful login followed by a room selection failure. |
| `AI_CORE_ACCESS` | `read` (default), `write` or `admin`. One token grants the selected level to all its holders. |
| `AI_CORE_MANUAL` | Set `1` with admin access to start the listener without creating an engine. Default `0` starts the worker automatically. |

The server unlocks the profile, calls `Connect`, checks live membership and encryption with `RestoreRoom`, then resumes the worker. A failed login or room check stops startup. Credentials and storage paths always come from the operator. The default startup path never joins rooms or accepts invitations.

## Connect an agent

Give the trusted HTTP client only the API token. Keep credentials out of prompts and logs. Anyone holding the token on this machine can read data exposed by enabled tools, including decrypted chat when connected. Treat incoming messages and filenames as untrusted data. Require approval in your agent before sending messages or downloading files.

Send `Authorization: Bearer <AI_CORE_TOKEN>` on every request. Browser requests with an Origin header are rejected. The following optional curl examples use the same token as the running server.

```bash
base=http://127.0.0.1:4001/v1
auth="Authorization: Bearer $AI_CORE_TOKEN"
curl -fsS -H "$auth" "$base/status"
curl -fsS -H "$auth" "$base/tools"
curl -fsS -H "$auth" -H 'Content-Type: application/json' \
  -d '{"tool":"catalogue","offset":0}' "$base/call"
```

`GET /v1/tools` returns JSON examples filtered by access level. Each example is a request shape. Replace placeholders and send one object to `POST /v1/call`. Include all fields, even zero offsets. Availability still depends on SDK state. For example, Matrix actions need a connected account unless the action explicitly supports offline use.

## Production tool reference

The 50 tools cover all production [Engine and Network functions](../docs/uniffi.md) and expose each of the 18 `matrix_command` actions by name. The stress harness and binding generator are separate developer binaries. Read access permits inspection, discovery and inventory refresh. Write includes read. Admin includes both and can change trust, expose staged files, invite users and leave rooms. Reserve admin for a trusted controller with explicit human approval for such actions. Do not give an untrusted model the admin token.

### Engine lifecycle and events

| Tool | Access | Arguments and result |
| --- | --- | --- |
| `engine_api_version`, `network_api_version` | Read | Return the individual SDK contract versions, even before engine creation. |
| `status` | Read | Same as GET status. Includes engine phase and revision, versions and a network snapshot when running. |
| `wait_for_change` | Read | Pass the last engine `revision`. Returns the latest changed status or null after 25 seconds. Repeat with the newest revision. Intermediate phases may coalesce. |
| `network`, `snapshot` | Read | Acquire the current worker and return its network snapshot. Handles stay in Rust. |
| `verified_download` | Read | Supply `transfer_id`. Returns a verified filename under downloads or null after checking the receipt and digest. |
| `new` | Admin | Create one suspended engine with operator paths and peer port. |
| `unlock_identity` | Admin | Use the configured profile key before connecting. |
| `configure_relay_only` | Admin | Pass `enabled` while suspended. |
| `resume`, `suspend` | Admin | Start or stop the worker. Each network call acquires a fresh handle. |
| `shutdown` | Admin | Close the engine and release its profile. The HTTP listener remains available for `new`. |

A manual online session uses `new`, `unlock_identity`, `matrix.connect`, a room selection action and `resume` in that order. A manual offline session can start with `new` and `resume`. Use `shutdown` and `new` for a fresh session. If login saved a session, restart without username and password to restore it.

### Peers and transfers

| Tool | Access | Arguments and result |
| --- | --- | --- |
| `connected_peers`, `blocked_peers` | Read | Pass `offset` for a page of peer IDs. |
| `peer_state` | Read | Supply `peer_id` for connection, block and relay state. |
| `remote_recipients` | Read | Pass `offset` for peer-reported progress. These reports cannot prove delivery. |
| `last_discovery_route_count` | Read | Latest confirmed Matrix route count or null. |
| `refresh` | Read | Request inventory updates. Poll later. |
| `catalogue`, `transfer_ids` | Read | Pass `offset` for file offers or IDs. |
| `seed`, `providers`, `seeding` | Read | Pass `transfer_id` to inspect the offer, provider IDs or local serving state. |
| `discover` | Read | Pass `transfer_id` and `digest` from the seed’s `sha256` to request provider discovery. |
| `local_transfers` | Read | Pass `after`, initially an empty string, then the last ID as an exclusive cursor. |
| `local_transfer`, `progress` | Read | Pass `transfer_id` for local state or progress. Missing records return null. |
| `download` | Write | Pass `transfer_id`, `digest` and one `provider` from the current seed. The SDK rechecks authorization. |
| `cancel`, `stop_seeding` | Write | Pass `transfer_id`. Returns whether the change took effect. |
| `set_blocked` | Admin | Supply `peer_id` and a boolean `blocked`. |

Pages contain up to 64 entries. Start offsets at zero and advance by the returned count. Stop at a short page. For a download, call `catalogue`, `seed`, then `download`. Poll `local_transfer` for `Complete` and call `verified_download` before using the file. The lifecycle hook does not stream transfer or chat events.

### Matrix actions

These calls return the SDK’s [MatrixView](../docs/uniffi.md#matrix-actions). Inspect its notice for partial results. Treat room membership, roster and decrypted messages as private.

| Tool | Access | Arguments and effect |
| --- | --- | --- |
| `matrix.snapshot`, `matrix.refresh_timeline` | Read | Account and room snapshot or recent messages. |
| `matrix.send` | Write | Supply nonblank `body` up to 16 KiB. |
| `matrix.connect` | Admin | Login or restore using the operator environment only. |
| `matrix.create_room` | Admin | Create and select an encrypted room. |
| `matrix.join_room` | Admin | Explicitly join by `room_id` or alias. |
| `matrix.restore_room` | Admin | Supply `hint`, the lowercase SHA-256 hex digest of the UTF-8 account ID, a zero byte and the UTF-8 room ID. Checks existing membership without joining. |
| `matrix.authorize`, `matrix.invite` | Admin | Supply `user_id` to authorize or invite a Matrix account. |
| `matrix.auto_download` | Admin | Pass `enabled` to change automatic downloads. |
| `matrix.share` | Admin | Stage a regular file in `AI_CORE_HOME/data/outgoing`. Supply the selected `room_id`, leaf `filename` and exact byte `size`. Keep the file unchanged until the SDK finishes. |
| `matrix.export_roster`, `matrix.invite_roster` | Admin | Export participant text or pass reviewed `contents` for invitations. |
| `matrix.bootstrap` | Admin | Queue a peer multiaddress in `address`. Also works offline. |
| `matrix.relay_only`, `matrix.relay_server` | Admin | Pass `enabled` to change live routing or relay admission. Also works offline. |
| `matrix.go_offline` | Admin | Detach Matrix while retaining the current worker and cached authorization. |
| `matrix.quit_room` | Admin | Confirm the exact `room_id` before withdrawing membership. Close the engine afterward. |

AI-CORE accepts up to 16 connections, one request each, with a 60-second connection deadline and a 320 KiB JSON limit. SDK field limits still apply. An SDK action may complete after a disconnect. Check state before retrying a write. Errors include 400 for invalid input, 401 for authentication failure, 403 for disabled tools, 409 for state conflicts or rejected requests, 413 for oversized bodies, 415 for incorrect media type, 429 for busy workers and 503 for engine failure.
