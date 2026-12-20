# Codex and Matrix online staging (PR #224)

Use the `feat/ai-core-event-driven-orchestration` branch on a trusted Linux or
macOS host. This is a short staging check, not the M7 soak. Keep the PR in
draft. Do not pass room content, passwords, role directories, or Matrix
session tokens to Codex.

## 1. Verify transport without signing in

With Python 3.11+, curl, and Codex CLI installed:

```sh
python3 AI-CORE/online_preflight.py --codex "$(command -v codex)" --matrix-public
```

The preflight starts the real Codex app-server in a fresh temporary home with
a cleared environment, uses stdio for `initialize` / `initialized`, and
exits without creating a thread or starting a turn. The optional Matrix
check makes an unauthenticated HTTPS request to
`https://citizenz.ca/_matrix/client/versions`. This host answered the Matrix
versions endpoint directly; client auto-discovery returned HTTP 404 during
staging, so enter the explicit homeserver URL below. Nothing in this step
confirms account access or consumes Codex inference quota.

## 2. Verify the existing Matrix read-only launcher

Use one already-created encrypted test room with exactly two dedicated
accounts already joined and trusted: admin and one research peer. Use a
new local profile name if preparing a profile for the first time. Leave
extra peers offline.

```sh
bash scripts/ai-core-connector.sh configure citizenz-staging
bash scripts/ai-core-connector.sh agents citizenz-staging --check
```

Skip `configure` if a matching local profile already exists. Enter
`https://citizenz.ca` for each homeserver and the actual room ID and full
Matrix user IDs at the terminal. Enter passwords only at the hidden
prompts. The configure command logs in and saves protected local sessions;
it does not create a room or invite anyone. Treat the entire saved profile
as a credential. The `--check` run verifies the configured authenticated
identities, exact joined/trusted roster, and launcher readiness, then
exits. Do not add `--full`, run the `chat` or `file` test, or use
`supervise` for this check: those are write-capable or make live changes.

For a brief stream check, run the same `agents` command without
`--check` in a retained terminal. Use the launcher-returned binary and
session; in a second terminal run exactly one read stream:

```sh
"$binary" agent "$session/admin" events |
  jq -c 'select(.type == "stream_connected") | {type}'
```

Keep stream bodies and snapshots on the host. Observe `stream_connected`
before doing anything further. Stop the exact session from the supervising
terminal with `touch "$session/stop"`, then confirm both processes exit.
If readiness fails, the roster differs, or no stream connects promptly,
stop and report the failed gate without posting or enabling full access.

## 3. Keep acceptance gates separate

- **Codex account gate:** verify one synthetic, tool-free turn with the
  operator's own signed-in Codex CLI in a clean directory. Do not give it
  the Matrix profile or transcript. A normal CLI result verifies the account,
  not AI-CORE app-server turn lifecycle acceptance.
- **Matrix account gate:** record only the configured/account/roster checks
  and whether the read-only stream connected. Do not publish identifiers or
  paste private content into the PR.
- **Integrated gate (still open):** exercise a real app-server turn through
  AI-CORE, then bind the authorized single Matrix reader to orchestration
  with no automatic posting. The existing session launcher and preflight do
  not connect Matrix messages to the M0–M6 scheduler. Live replay, durable
  delivery confirmation, cancellation and research-peer scale are not
  certified by either independent check. M7 remains operator-run; these
  commands are not an M7 soak command.
