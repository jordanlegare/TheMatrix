# Run two AI-CORE roles from one chat request

Open a Codex-enabled chat with a trusted checkout of this repository and send one message.

> Run AI-CORE with two Codex agents, admin and peer. Check the full tool catalog and report both results.

The [repository workflow](../.agents/skills/ai-core/SKILL.md) builds the Rust executable, starts two SDK engines, checks MCP initialization and discovery, and asks Codex to assign a client to each role. The agents can invoke tools in the current session without modifying global MCP settings. Codex supplies the reasoning agents. The Rust launcher hosts the two endpoints. A shell alone does not start language models.

A chat with GitHub search alone cannot run a repository command. Use a workspace with a shell, repository access and, for parallel agents, delegation enabled. Both agents must share the session filesystem. If repository workflows are not discovered automatically, include `Follow .agents/skills/ai-core/SKILL.md` in the same message.

## Choose the run

| Chat request | Effect |
| --- | --- |
| Run AI-CORE with two agents and report. | Starts temporary offline workers. No Matrix sign-in or outbound chat. |
| Run AI-CORE with two agents in control-only mode. | Unlocks two temporary identities and tests MCP with suspended workers. Suitable for restricted machines. |
| Run AI-CORE live with two agents and summarize recent messages and file exchanges. | Uses the operator's two existing accounts in one encrypted room. Read access only. |
| Run AI-CORE live with two agents. Send one test greeting from admin and one acknowledgement from peer, confirm both receipts and report. | Enables admin and peer writes for the requested exchange. This sends real messages. |

A request to check **all tools** checks discovery and argument schemas. It does not execute all commands. Calling every tool in sequence would include conflicting lifecycle transitions, changing trust, inviting accounts and leaving the room.

| Role | HTTP port on loopback | Peer port | Full access | Live read-only |
| --- | --- | --- | --- | --- |
| Admin | 4001 | 4002 | 50 tools | Read tools |
| Peer | 4003 | 4004 | 28 tools | Read tools |

Both roles use the existing SDK authorization rules. The role names do not grant Matrix room powers. Offline identities are temporary, and two fresh identities have no automatic trust relationship.

## One-time setup for live use

Use a trusted persistent execution host with network access to both accounts' homeservers. Each account must already belong to the same encrypted room. Put a private JSON file outside the checkout in its own directory. On Unix use mode 700 on the directory and 600 on the file. Set `AI_CORE_PAIR_CONFIG` in the execution environment to its absolute path. The parent directory will contain persistent `admin/` and `peer/` profile directories. Never put real values in chat or commit this file.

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
  }
}
```

Generate each profile key separately with `target/release/AI-CORE generate-secret` in your private terminal. Retain those keys. Remove the username and password fields for each account after its first successful login, including if the next step failed. Subsequent launches restore that account's saved session. Before starting the workers the launcher checks each authenticated user ID and requests live membership and encryption verification. Both roles must pass before it prints readiness. Startup does not create accounts, join rooms or grant access. A failed live run never falls back to offline.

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

The report includes current state, the first page of local transfers and recipient reports and up to the SDK's recent timeline limit when available. The two agents can query subsequent transfer pages. Recipient reports alone cannot establish delivery. Correlate each transfer ID with the receiver's verified filename. This workflow is a bounded session, not continuous monitoring.
