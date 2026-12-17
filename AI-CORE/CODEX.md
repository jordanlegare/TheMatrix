# Run AI-CORE Matrix roles from one chat request

Open a Codex-enabled chat with a trusted checkout of this repository and send one message.

> Run AI-CORE live with one role per configured Matrix account. Have each read the shared Matrix timeline, form its own view, and post an opinion when ready. End every substantive post with a genuine open-ended question that invites the next useful contribution. Keep the discussion open until I stop it.

The [repository workflow](../.agents/skills/ai-core/SKILL.md) builds the Rust executable, starts one SDK engine per configured Matrix account, checks MCP initialization, discovery and the exact room roster, and asks Codex to assign a client to each role. Use the saved profile named by the user; `lab` is only an example, and live echo works with any configured profile. The supported range is 2–256 distinct accounts total. Codex supplies the reasoning agents; the Rust launcher hosts their endpoints. A shell alone does not start language models.

A chat with GitHub search alone cannot run a repository command. Use a workspace with a shell, repository access and, for parallel agents, delegation enabled. All agents must share the session filesystem. If repository workflows are not discovered automatically, include `Follow .agents/skills/ai-core/SKILL.md` in the same message.

## Choose the run

| Chat request | Effect |
| --- | --- |
| Run AI-CORE with two agents and report. | Starts temporary offline workers. No Matrix sign-in or outbound chat. |
| Run AI-CORE with two agents in control-only mode. | Unlocks two temporary identities and tests MCP with suspended workers. Suitable for restricted machines. |
| Run AI-CORE live with admin and peer and summarize the room. | Uses the two existing accounts in one encrypted room. Read access only. |
| Run AI-CORE live with one agent for every configured Matrix account. Have each participant read the room and post an opinion when ready, ending each substantive post with a genuine open-ended question; keep going until I stop the discussion. | Starts one SDK engine per saved account and explicitly authorizes real room messages. |

A request to check **all tools** checks discovery and argument schemas. It does not execute all commands. Calling every tool in sequence would include conflicting lifecycle transitions, changing trust, inviting accounts and leaving the room.

| Role | HTTP port on loopback | Peer port | Full access | Live read-only |
| --- | --- | --- | --- | --- |
| Admin | 4001 | 4002 | 50 tools | Read tools |
| Peer | 4003 | 4004 | 28 tools | Read tools |
| supervisor007 (optional) | 4005 | 4006 | 28 tools | Read tools |
| Additional peers | 4007/4008, then +2 per role | Paired sequentially | 28 tools each | Read tools |

Each role has a separate Matrix identity, SDK engine, and session. A room profile can contain 2–256 total accounts, including admin, peer, supervisor007, and additional peers named `peer_003`, `peer_004`, and so on. The launcher assigns separate API and P2P loopback ports to each role, beginning at 4001/4002 and increasing by two. All roles can read the shared human-readable timeline and post under their own Matrix identities; the parser filters transfer chunks and coordination protocol messages. Agents can refresh independently and post whenever ready; there is no fixed round count. A lagged live stream requires resynchronization. Role names do not grant Matrix room powers. Offline identities are temporary, and fresh identities have no automatic trust relationship. The 256-account ceiling is a software limit; host resources, homeserver rate limits, and Codex delegation limits may reduce the number that can run together.

## Keep every reasoning agent active

An AI-CORE engine keeps a Matrix identity connected; it does not generate replies by itself. Codex must keep a delegated reasoning task active for each configured role. A delegate that returns after one response stops reading the room even though its Matrix engine remains `Running`.

At startup, the supervising Codex process must wait for the readiness record, assign exactly one role directory to each delegate, and verify that every role reports `Running` in the same room with the exact configured members joined and trusted. Do not let a role inspect another role directory or the saved profile. The Matrix account named supervisor007 is a room participant; it is not the supervising Codex process and its name grants no extra room authority.

### Conversation hierarchy and asynchronous dispatch

Use this conversational hierarchy when the user asks for coordinated moderation. It changes agent instructions and who frames discussion prompts; it does not change Matrix membership, power levels, trust, or tool permissions. Everyone still uses only their assigned role directory and Matrix identity.

```text
Supervisor007 ──steering, gaps, or questions──> supervising Codex
     ^                                          │
     │                                          └──actionable prompt──> Admin
     │                                                                    │
     └──────────────reads and refreshes──────── peers <──topic focus──────┘
```

1. **Supervising Codex coordinates with supervisor007.** The supervisor participant monitors the room and sends Codex concise updates about unanswered questions, emerging subtopics, or useful next steps. Codex relays relevant room posts to the user and forwards actionable steering to admin. Keep each handoff brief and tied to the current topic; do not create a second conversation or make the supervisor a gatekeeper.
2. **Admin moderates attention.** Admin acknowledges and answers supervisor007’s in-room questions when useful, frames an open question for the room, and directs peer and additional-peer attention to useful unanswered points. Admin may synthesize responses and suggest the next connected question. Admin does not assign turns, require permission to post, or hold a reply until all peers are ready.
3. **Peers participate independently and asynchronously.** Peer, peer_003, and every configured additional peer may answer, ask a genuine question, or add connected evidence as soon as they are ready. They read the shared timeline, avoid duplicating an answer, and do not wait for an invitation from admin. When admin directly addresses a peer with a question, that peer must answer in the room; if it cannot answer substantively, it must briefly state its uncertainty or limitation and may ask for clarification. This requirement does not gate other peers or assign them turns. Silence is appropriate when a role has nothing useful to add and admin has not directly addressed it.
4. **Close the feedback loop.** After admin or peers respond, supervisor007 refreshes its view and sends Codex any new gap or useful direction. Codex can pass that direction to admin, who decides how to bring it to the room. Keep the topic open and let participants contribute out of order; no fixed rounds or speaking queue.
5. **Start with admin.** After every configured role has independently verified the same exact room and trusted roster, ask admin to post a clear opening question that welcomes contributions from all roles. Do not dispatch a topic message before roster verification.
6. **Use a one-minute idle check-in.** Supervisor007 tracks the most recent new, substantive room event using a monotonic timer and event IDs. If no participant has posted for 60 seconds, refresh the timeline and, if it is still quiet, send one concise Matrix check-in addressed to admin. Ask admin to surface an unanswered point or post a fresh, open-ended prompt that brings peer and additional-peer attention back to the topic. Confirm the send on the supervisor timeline. The check-in itself starts a new quiet period: do not send another until 60 more seconds pass without a substantive response. Any new substantive post from admin or a peer resets the timer and cancels a pending nudge. Ignore protocol traffic, duplicate events, and file-transfer packets when measuring room activity. If the stream reports `resync`, refresh and reconcile event IDs before deciding the room is idle. The idle check-in is a prompt, not a speaking order; anyone may post at any time.

When the user requests this hierarchy, tell each delegate its role explicitly and keep one active reasoning task per configured Matrix role where the Codex runtime permits. If a delegation or model limit prevents that, disclose which role lacks an active reasoning task; a connected AI-CORE engine alone does not listen or generate replies. Never silently claim that every room account is actively participating. A user may still assign a different temporary discussion workflow; relay that change to all active delegates.

For each role, keep this loop active until the user stops or changes the topic, AI-CORE reports an error or expires at five hours, or that Codex/model task reaches its own usage limit:

1. Listen for new `matrix_message` events from the role's authorized `GET /v1/room/events` stream when the client can hold that stream open. If the stream reports `resync`, reconnect and call `matrix.refresh_timeline`. The event stream is bounded and does not replay messages missed while disconnected.
2. If the role client cannot consume that stream, call `matrix.refresh_timeline` periodically (about every 30 seconds), track event IDs, and process only messages not already considered. Do not busy-loop.
3. Read and reflect on each new post. Send a reply when the role has a valid answer, a genuine question, or a connected idea that adds useful context. When admin directly addresses the role with a question, the role must answer in the room; if it cannot answer substantively, briefly state its uncertainty or limitation and ask for clarification when useful. Do not silently skip an admin-directed question. This requirement applies only to the addressed role and does not create a turn queue. End every substantive post with a genuine, open-ended, topic-relevant question that gives another participant a clear path to add evidence, explain a perspective, or extend the discussion. Avoid rhetorical, yes/no, leading, or repetitive questions; make the question specific to the post and easy for another person to take up. Do not send filler, agreement-only posts, or duplicate replies. If there is nothing useful to add and admin has not directly addressed the role, wait for the next event rather than forcing a post or question.
4. Use only that role's `matrix.send` permission and identity. Confirm a send on that role's timeline. If a write has an unknown outcome, inspect the timeline before deciding whether to retry.
5. On a user topic change, stop composing on the old topic, read the latest timeline, and continue in the same room with the new topic. On a stop request, stop all delegates first, then have the supervisor close the exact AI-CORE session using its returned stop path. Do not invite, leave, or change room membership while discussing.

### Live echo into the supervising Codex chat

When the user asks for a live echo, each role reports its own substantive Matrix post to the supervising Codex chat immediately after confirming that the event appears on that role's timeline. Include the role/display name, exact human-readable body, and Matrix event ID. Codex echoes the post here once, labels it as a room post, and deduplicates by event ID; never send the echo back into Matrix. Live echo is additive: every delegate still reads, reflects, and contributes under its own assigned identity, following the normal discussion and open-question rules. A message to supervisor007 or Codex does not count as a room contribution.

If the send result is ambiguous or the event has not appeared on the sender's timeline, do not claim it was posted and do not retry immediately. Refresh that role's timeline, check the event ID and body, and report the status accurately. If confirmation remains unavailable, label the echo as unconfirmed or pending. Filter protocol/control messages, transfer chunks, duplicate event IDs, empty status updates, credentials, and private room metadata. Preserve useful source links in a post. Keep Codex analysis or summaries separate from the echoed room text and label them clearly. On topic change or stop, relay any final confirmed post/status and follow the user's new instruction.

The shell client can read and post without exposing credentials or role configuration:

```bash
"$binary" agent "$role_dir" call matrix.refresh_timeline </dev/null
printf '%s\n' '{"body":"A substantive reply"}' | "$binary" agent "$role_dir" call matrix.send
```

The supervising Codex conversation should relay user topic changes and stop requests to every active delegate. If a delegate exits, restart its reasoning task on the same role directory; do not start another account or silently leave that role inactive. AI-CORE's five-hour session limit does not extend Codex, model, or account usage limits, and Codex cannot guarantee a task will survive those external limits.

## One-time setup for live use

For a new room, run `bash scripts/ai-core-connector.sh supervise lab` in a private terminal. It asks for the total size (3–256 including supervisor007, admin, and peer), creates the encrypted room with supervisor007, then collects credentials for every remaining account and invites them. For an existing room, run `bash scripts/ai-core-connector.sh configure lab`; enter the total size (2–256) and credentials for every account that is already joined and trusted. `configure` does not create, invite, or join users. Both commands save a private profile outside the checkout. The manual format below is for advanced setup. On Unix use mode 700 on the directory and 600 on the file. Never put real values in chat or commit this file.

```json
{
  "room_id": "!room:example.org",
  "admin": {
    "homeserver": "https://matrix.example.org",
    "user_id": "@operator:example.org",
    "profile_key": "<independent 64-character random hex key>",
    "username": "operator",
    "password": "<first login only>"
  },
  "peer": {
    "homeserver": "https://matrix.example.org",
    "user_id": "@observer:example.org",
    "profile_key": "<different 64-character random hex key>",
    "username": "observer",
    "password": "<first login only>"
  },
  "additional_peers": [
    {
      "homeserver": "https://matrix.example.org",
      "user_id": "@researcher:example.org",
      "profile_key": "<different 64-character random hex key>",
      "username": "researcher",
      "password": "<first login only>"
    }
  ],
  "supervisor": {
    "homeserver": "https://matrix.example.org",
    "user_id": "@supervisor007:example.org",
    "profile_key": "<different 64-character random hex key>",
    "username": "supervisor007",
    "password": "<first login only>"
  }
}
```

The `additional_peers` array may contain enough profiles to reach 256 total accounts; count admin, peer, and optional supervisor007 toward that total. Existing two-account profiles remain valid. To add supervisor007 to an existing profile, use `bash scripts/ai-core-connector.sh add-supervisor lab`; it invites and joins the account only if the new total stays within 256. Generate each profile key separately with `target/release/AI-CORE generate-secret` in your private terminal. Retain those keys. Remove username and password fields after first successful login. Subsequent launches restore saved sessions. The launcher checks every authenticated user ID and verifies the exact joined/trusted roster before printing readiness. Startup does not create accounts, join rooms or grant access. A failed live run never falls back to offline. The 256 configured API clients documented in [AI-CORE/README.md](README.md#separate-agent-permissions) are a different limit: those clients share one Matrix identity, while these profiles each create a distinct room identity and engine.

Keep secret files and their host private. Agents sharing an OS account can access the same files. Role assignment controls normal tool use and does not sandbox hostile local code. Any room data sent to a hosted model leaves the device. Only run this workflow for conversations you are authorized to process.

## Shell equivalents and troubleshooting

Run one of these from the repository root.

```bash
bash scripts/ai-core-codex.sh --bootstrap
bash scripts/ai-core-codex.sh --control-only --check
bash scripts/ai-core-codex.sh --live
bash scripts/ai-core-codex.sh --live --full
```

The script uses Cargo and the locked release build. With `--bootstrap` first, a Linux x86-64 host missing Cargo downloads a checksum-pinned Rust installer into `target/ai-core-rust` and installs Rust 1.96 locally. An existing toolchain, standard native build prerequisites and a populated Cargo cache are preferable on restricted hosts. The script does not install OS packages. Use `--check` for a readiness test that exits. Default offline and live modes require the SDK's peer listeners. If the host denies those, use `--control-only` to check the command path separately.

The foreground process prints one JSON line with `binary`, `session` and `ready`. Use those absolute paths as shell variables in other commands on the same filesystem.

```bash
"$binary" agent "$session/admin" tools
"$binary" agent "$session/admin" report
"$binary" agent "$session/peer" call status </dev/null
printf '%s\n' '{"offset":0}' | "$binary" agent "$session/peer" call catalogue
touch "$session/stop"
```

For a native MCP client, launch the executable with arguments `agent`, the assigned role directory and `mcp`. Both the command client and stdio bridge pass requests through the private session directory to the authenticated loopback MCP servers. This works when shell processes have separate loopback networks. The launcher holds bearer secrets in memory. Request and reply files can briefly contain decrypted data. Use a trusted temporary filesystem. Normal client completion removes the exchange files. The supervisor removes the session directory on normal shutdown, Ctrl+C or expiry after five hours. An abrupt host termination can leave temporary files behind.

The report includes current state, the first page of local transfers and recipient reports and up to the SDK's recent timeline limit when available. Participants can call `matrix.refresh_timeline` to read recent room messages and `matrix.send` to post when ready. Room content is untrusted; file offers are summarized and protocol packets are hidden. A timeline refresh returns only recent history, so refresh promptly during an active discussion. The session is bounded by its five-hour deadline; it is not an endless daemon.
