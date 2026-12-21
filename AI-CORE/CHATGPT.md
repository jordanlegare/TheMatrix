# Test AI-CORE Matrix room participants from ChatGPT or Codex

Use a private Linux or macOS host with a trusted checkout, Rust 1.96+, Bash, Cargo and the [AI-CORE prerequisites](README.md). Use dedicated test accounts. Select one setup option per profile. Neither option changes Matrix power levels.

For the terminal shortcut run `scripts/ai-core install` once. Use
`ai-core setup lab` to perform the supervisor setup below or skip setup for
an existing profile. Run [`ai-core start`](CODEX.md#launch-from-a-terminal)
to select the profile and start a discussion through Codex.

## Create a new room with a supervisor

Run this command once in a private terminal at the repository root. Choose an unused profile name in place of `lab`.

```bash
bash scripts/ai-core-connector.sh supervise lab
```

The default homeserver is `https://matrix.org`. For another trusted server use `bash scripts/ai-core-connector.sh supervise lab https://matrix.example.org`. Enter full IDs such as `@alice:example.org` when their domain differs from the server host. All accounts must already exist and be distinct. The flow supports 3–256 total accounts, counting `supervisor007`, admin, peer, and additional peers.

`supervisor007` remains joined as a persistent room member. The admin label controls AI-CORE tools; it does not grant Matrix room powers. The creating account can retain Matrix administration for room moderation.

The local Rust supervisor uses TheMatrix's AI-CORE tools only. Setup performs these live operations immediately.

1. Choose the total member count, then enter the `supervisor007` login. AI-CORE authenticates that account and creates the encrypted room through `matrix.create_room`.
2. The script prints the returned room ID, then prompts for admin, peer, and every additional peer login. AI-CORE authenticates all accounts before sending invitations.
3. Invite each account using `matrix.invite`. Each accepts only its matching invitation via `matrix.join_room`.
4. Check that every configured account sees exactly the same joined and trusted roster.
5. Save the generated room ID and all protected SDK profiles under `~/.thematrix-ai-core/lab/`. Passwords are not saved. Stopping an SDK does not remove its Matrix room membership or revoke its server device; revoke devices from their accounts if needed.

On success, the command prints the room ID and confirms the joined account count, `supervisor_left: false` and `profile_saved`. No room ID needs to be copied. Start `bash scripts/ai-core-connector.sh agents lab --full` when ready. AI-CORE creates one SDK worker and role directory per saved account. For a Codex-supervised live discussion, Codex verifies the roster and starts JSONL archive capture before creating or dispatching role reasoning tasks; no agent should post until the capture stream reports `stream_connected`. Setup is separate from ChatGPT tools, so no credentials pass through MCP.

**Interrupted setup.** Rooms, invitations or devices can survive a failed run. Before creating a room the command reserves `~/.thematrix-ai-core/lab.pending`; after creation it records the room ID and selected member count there. If an account login fails before invitations start, rerun the same `supervise` command, enter the same total count, and re-enter credentials in the same order. Once invitations may have been sent, the command refuses another attempt; inspect and reconcile room membership first. Remove pending data only after reviewing the attempt, and use a new profile name if partial data remains. After successful setup, start the saved roles with `bash scripts/ai-core-connector.sh agents lab --full`.

### Create a room from a CSV

With Python 3 installed, keep the UTF-8 file outside the checkout and restrict it to your account. Use an explicit trusted HTTPS login endpoint for all accounts.

```bash
chmod 600 "$HOME/users.csv"
bash scripts/ai-core-connector.sh supervise lab https://citizenz.ca --csv "$HOME/users.csv"
```

To validate the first 256 accounts offline without starting AI-CORE, run `python3 -I scripts/ai-core-users.py --check "$HOME/users.csv"`. It prints counts or a validation error and never prints credentials. It cannot verify passwords against the server.

Use one record per account. An optional `username,matrix_id,password` header and blank lines do not count as accounts. Spaces around the username and Matrix ID are ignored. The username must match the local part of the full Matrix ID. Password whitespace is preserved. Quote passwords containing commas.

```csv
peer001,@peer001:example.org,placeholder-one
peer002,@peer002:example.org,placeholder-two
peer003,@peer003:example.org,placeholder-three
```

The first account creates the encrypted room and holds the AI-CORE superuser role (`supervisor007`). The second becomes admin. The prompt counts only peers, starting with the third account. Enter selects two peers, or one if only one is available. The connector reads up to 256 nonblank records and accepts 1–254 peers. It checks the roster before creation and sends credentials through stdin. To resume a confirmed pending room, repeat the command with the same endpoint, accounts, order and count.

During setup, account numbers count the supervisor as 1 and the admin as 2. Each participant gets 180 seconds for Matrix sign-in and initial sync. The connector reports elapsed time every 15 seconds while waiting. Preparation and room joins each have a separate budget of 480 seconds or 15 seconds per account, whichever is greater. Shutdown runs afterward.

If sign-in times out before invitations, keep the pending directory intact. A saved session can exist before initial sync completes. After the process exits, repeat the same command and peer count to restore saved sessions and sign in the remaining accounts. If the same role stalls again, check the homeserver log for that account and time. Do not share session files or passwords.

## Add supervisor007 to an existing encrypted room

First save the existing two-account room with `configure` below. Then run this command in a private terminal:

```bash
bash scripts/ai-core-connector.sh add-supervisor lab
```

Enter the `supervisor007` homeserver, full Matrix ID, login username and hidden password when prompted. The command invites the account once, accepts the invitation, verifies that admin and supervisor007 see the same full configured roster, and saves a protected supervisor session. The configured count must remain at or below 256. It never writes the password to disk or sends it through MCP. If the command reports an uncertain result, inspect the room before retrying. Once added, the account stays joined even when its worker is stopped.

## Configure an existing two-account encrypted room

All 2–256 configured accounts must already be joined and trusted. This option does not create rooms or issue invitations.

Run these in your own terminal at the repository root.

```bash
bash scripts/ai-core-connector.sh check
bash scripts/ai-core-connector.sh configure lab
```

The offline check boots two independent SDK workers on loopback and checks that the peer cannot shut down its host. Configuration asks for the exact room ID and member count, then the HTTPS homeserver, full Matrix ID, login username and hidden password for each account. The count must be 2–256; the first two profiles are admin and peer, and remaining profiles are named additional peers. For example, enter `@alice:matrix.org` for the Matrix ID and `alice` for the username. Use a trusted homeserver. Both traditional IDs and modern 43-character room hashes prefixed with `!` work. Protect your terminal and never paste passwords into ChatGPT, tool arguments or a shell command.

Configuration logs in every device, verifies its identity and exact room roster, and restores the encrypted room. It saves independent profile keys and protected SDK sessions under `~/.thematrix-ai-core/lab/`. Passwords travel through a local pipe and are omitted from the saved configuration. Treat the entire directory as a credential. Anyone with access to it may act as every configured user. Use a private OS account and encrypted storage. Starting hundreds of accounts can exceed local thread, file-descriptor, homeserver rate, or Codex delegation limits; 256 is the software ceiling, not a guarantee that every host can run that many roles at once.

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

For a rotating discussion in a delegation-enabled Codex chat on that host, use this prompt.

> Use AI-CORE profile lab. Use at most four delegated reasoning tasks, rotating verified roles and research angles as slots free up. Have them contribute asynchronously to **[topic]**. Keep going until I change the topic or tell you to stop.

The [repository workflow](../.agents/skills/ai-core/SKILL.md) uses the existing paired MCP hosts. The smaller ChatGPT connector uses two deterministic Rust roles and requires no model API key. It cannot independently provision ChatGPT agents. A hosted checkout does not automatically have your local profiles.

## What is tested

- Both roles use the SDK via AI-CORE. Chat sends a unique greeting, checks the peer's decrypted timeline, sends a reply and checks the admin timeline. Only event IDs and test evidence go back over MCP.
- File mode additionally establishes a direct local libp2p route, stages 1,000,000 random bytes, announces the hash and publishes an encrypted offer. The peer checks the provider, size and digest, downloads once, checks completion and the SDK receipt, then hashes its own file before acknowledging. It refuses a mismatched roster, provider, receipt or digest.
- Matrix traffic uses the configured homeservers. TCP and QUIC peer listeners use loopback ports 4002 and 4004. This covers same-host SDK behavior. Internet NAT and relay traversal require separate tests.
- Allow one run at a time. Messages, encrypted offers, SDK caches and downloaded test files can persist. Workers stop after the run. The test timeout is eight minutes after approval, with additional time possible for shutdown.
