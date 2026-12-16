# Test two Matrix accounts from ChatGPT or Codex

Use a private Linux or macOS host with a trusted checkout, Rust 1.96+, Bash, Cargo and the [AI-CORE prerequisites](README.md). Use dedicated test accounts. Select one setup option per profile. Neither option changes Matrix power levels.

## Create a new room with a supervisor

Run this command once in a private terminal at the repository root. Choose an unused profile name in place of `lab`.

```bash
bash scripts/ai-core-connector.sh supervise lab
```

Enter the supervisor, admin and peer usernames and hidden passwords in that order. All three accounts must already exist and be distinct. The default homeserver is `https://matrix.org`. For another trusted server use `bash scripts/ai-core-connector.sh supervise lab https://matrix.example.org`. Enter full IDs such as `@alice:example.org` when their domain differs from the server host.

**The supervisor leaves the room.** The admin label controls AI-CORE tools. It does not grant Matrix room administration. This can leave the room without a Matrix administrator. Use an existing managed room instead if you need ongoing moderation.

The local Rust supervisor uses TheMatrix's AI-CORE tools only. Setup performs these live operations immediately.

1. Authenticate all three identities before creating a room.
2. Create an encrypted room as the supervisor and obtain its ID from `matrix.create_room`.
3. Invite both accounts using `matrix.invite`. Each accepts only the matching invitation via `matrix.join_room`.
4. Check the exact three joined and trusted members through all three `matrix.snapshot` views. Then call `matrix.quit_room` as the supervisor.
5. Confirm the admin and peer independently see only each other and themselves. Save the generated room ID and their protected sessions under `~/.thematrix-ai-core/lab/`. The supervisor's local profile is temporary. Leaving and stopping the SDK do not revoke the server device. Review and revoke the setup device in the supervisor account.

On success, the command prints the room ID and `supervisor_left`, `profile_saved` and `joined`. No room ID needs to be copied. Start `bash scripts/ai-core-connector.sh serve lab file` when ready. Setup is separate from the two ChatGPT tools, so no credentials pass through MCP.

**Interrupted setup.** Invitations, rooms or devices can survive a failed run. The supervisor never retries a write. Before issuing creation it reserves `~/.thematrix-ai-core/lab.pending` and records the returned ID when available. An empty marker means creation may have succeeded without a confirmed ID. Check all three accounts before another attempt. If the room already has just the two intended members, use the existing-room setup below to recover it. Otherwise reconcile membership first. Remove the marker only after reviewing the attempted creation. An existing profile cannot be overwritten.

## Use an existing encrypted room

Both accounts must already be the only joined members. This option does not create rooms or issue invitations.

Run these in your own terminal at the repository root.

```bash
bash scripts/ai-core-connector.sh check
bash scripts/ai-core-connector.sh configure lab
```

The offline check boots two independent SDK workers on loopback and checks that the peer cannot shut down its host. Configuration asks for the exact room ID, then the HTTPS homeserver, full Matrix ID, login username and hidden password **separately for each role**. For example, enter `@alice:matrix.org` for the Matrix ID and `alice` for the username. Use a trusted homeserver. Both traditional IDs and modern 43-character room hashes prefixed with `!` work. Protect your terminal and never paste passwords into ChatGPT, tool arguments or a shell command.

Configuration logs in both devices, verifies their identities and restores the encrypted room. It saves independent profile keys and protected SDK sessions under `~/.thematrix-ai-core/lab/`. Passwords travel through a local pipe and are omitted from the saved configuration. Treat the entire directory as a credential. Anyone with access to it may act as both users. Use a private OS account and encrypted storage. The paired hosts share that OS account.

Repeat configuration with a different name such as `lab2` to use different usernames, passwords or rooms. Existing names cannot be overwritten. If a session expires, configure a fresh profile. Revoke old devices from each Matrix account, including after a partial setup failure. Removing local files or stopping a process does not revoke server sessions.

## Connect ChatGPT through a private tunnel

Use a workspace that permits [custom MCP servers](https://help.openai.com/en/articles/12584461-connecting-custom-mcp-servers-in-chatgpt). Keep this process running in a private terminal.

```bash
bash scripts/ai-core-connector.sh serve lab file
```

1. Set up OpenAI's [Secure MCP Tunnel](https://developers.openai.com/api/docs/guides/secure-mcp-tunnels) on the same machine. Use the HTTP server URL `http://127.0.0.1:4010/mcp`. Keep the tunnel client running. Restrict the tunnel and plugin to yourself.
2. In ChatGPT open **Plugins → + → Add custom MCP server**, name it **TheMatrix SDK**, choose **Tunnel**, and select your tunnel. This loopback server has no built-in OAuth or bearer authentication. Use only a private single-operator tunnel where workspace policy permits no upstream authentication. Never bind it publicly, publish the tunnel to other users or expose the generic admin MCP endpoint. Anyone with tunnel or local access can see test status and request a run.
3. Review the two tools and create the plugin. Call `sdk_test_status` first. It should return `ready` and the selected mode. The connector accepts no tool arguments. The account pair and mode are selected on the trusted host.
4. Send the following request with the plugin selected.

> Run the armed TheMatrix SDK test once. Poll sdk_test_status every ten seconds until it finishes. Report both receipt event IDs, the byte count and SHA-256 if available. Do not repeat a failed write.

5. At the local terminal type `RUN` within two minutes only for your own pending request. Any other line declines it. Keep the host alive until the result arrives. If no request was expected, decline. Stop the host with Ctrl+C and launch it again to arm a fresh run. Switch pairs or modes by changing `lab file` to `lab2 chat` without changing the tunnel URL.

The tools are `start_sdk_test` and `sdk_test_status`. The first schedules a single bounded job. Duplicate calls return the existing state. A test can take several minutes. Only `complete` with `report.verified=true` confirms the round trip. On timeout or failure inspect the local terminal and Matrix timeline before another run. Earlier messages or file offers can persist. A chat client that stops polling can ask for status again while the process lives.

## Local alternatives

For a trusted terminal or a Codex chat with access to this same host and checkout, use one of the following commands. These **immediately authorize real messages**.

```bash
bash scripts/ai-core-connector.sh run lab chat
bash scripts/ai-core-connector.sh run lab file
```

A trusted local stdio MCP client can launch `target/release/AI-CORE connector stdio lab file` with the checkout as its working directory. The first start call authorizes the run without a terminal prompt. Restrict that client to trusted users and enable tool confirmation.

For **two independent reasoning agents** in a delegation-enabled Codex chat on that host, use this prompt.

> Use AI-CORE profile lab with two Codex agents. Run one live admin-to-peer 1 MB P2P transfer. Have the admin announce the SHA-256, the peer verify and acknowledge it, and check both timelines.

The [repository workflow](../.agents/skills/ai-core/SKILL.md) uses the existing paired MCP hosts. The smaller ChatGPT connector uses two deterministic Rust roles and requires no model API key. It cannot independently provision ChatGPT agents. A hosted checkout does not automatically have your local profiles.

## What is tested

- Both roles use the SDK via AI-CORE. Chat sends a unique greeting, checks the peer's decrypted timeline, sends a reply and checks the admin timeline. Only event IDs and test evidence go back over MCP.
- File mode additionally establishes a direct local libp2p route, stages 1,000,000 random bytes, announces the hash and publishes an encrypted offer. The peer checks the provider, size and digest, downloads once, checks completion and the SDK receipt, then hashes its own file before acknowledging. It refuses a mismatched roster, provider, receipt or digest.
- Matrix traffic uses the configured homeservers. TCP and QUIC peer listeners use loopback ports 4002 and 4004. This covers same-host SDK behavior. Internet NAT and relay traversal require separate tests.
- Allow one run at a time. Messages, encrypted offers, SDK caches and downloaded test files can persist. Workers stop after the run. The test timeout is eight minutes after approval, with additional time possible for shutdown.
