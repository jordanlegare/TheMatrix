# TheMatrix

**Version 1.1.2 — Patch release**

[![Rust CI](https://github.com/jordanlegare/TheMatrix/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/jordanlegare/TheMatrix/actions/workflows/ci.yml)
![Version](https://img.shields.io/badge/version-1.1.2-brightgreen?style=flat-square)
[![License](https://img.shields.io/github/license/jordanlegare/TheMatrix?style=flat-square)](LICENSE)
[![Top language](https://img.shields.io/github/languages/top/jordanlegare/TheMatrix?style=flat-square)](https://github.com/jordanlegare/TheMatrix)
[![Last commit](https://img.shields.io/github/last-commit/jordanlegare/TheMatrix/main?style=flat-square)](https://github.com/jordanlegare/TheMatrix/commits/main)
[![Stars](https://img.shields.io/github/stars/jordanlegare/TheMatrix?style=flat-square)](https://github.com/jordanlegare/TheMatrix/stargazers)
[![Contributors](https://img.shields.io/github/contributors/jordanlegare/TheMatrix?style=flat-square)](https://github.com/jordanlegare/TheMatrix/graphs/contributors)

The [GitHub Releases page](https://github.com/jordanlegare/TheMatrix/releases) provides native x86-64 Linux and Windows packages. The v1.1.2 release workflow builds `thematrix-1.1.2-linux-x86_64.tar.gz` and `thematrix-1.1.2-windows-x86_64.zip`, includes the README, changelog, license, and platform documentation in each archive, and publishes `SHA256SUMS.txt` for verification. Pull requests changing the release workflow, package manifest, lockfile, or changelog build both platform packages for validation. To publish, merge a same-repository release branch named for the Cargo version (for example, `release/v1.1.2`) into `main`, or push the matching version tag. The workflow verifies the tag points to the packaged commit before publishing. Extract the archive into a writable directory (first launch creates `config.toml` beside the executable), then run `./thematrix` on Linux or `thematrix.exe` on Windows. Add `--tui` to use the terminal interface. Build from source using the steps below if you prefer.

TheMatrix is a file-sharing application built around **end-to-end encrypted Matrix rooms** and **peer-to-peer (P2P) file transfers**. Matrix provides the account, encrypted room, chat, and membership context. libp2p carries encrypted file chunks between peers over direct connections by default, immediately retries known signed Circuit Relay v2 paths when an outbound connection fails, and supports an operator-selectable relay-only routing policy.

Developers can also [embed the Rust core in other applications](#commercial-and-research-opportunities), from private software distribution to scientific data exchange.

Use the Iced desktop application for a graphical workspace, or start the Ratatui terminal interface with `--tui`. Both modes use the same account session, selected room, peer identity, transfer engine, and local configuration.

> **Production release notice:** v1.1.2 is a patch release following v1.1.1. It is not an independent security certification. The project has not received an external security audit, and automated network tests cannot establish compatibility with every home router, carrier-grade NAT, firewall, or ISP. Keep independent backups and do not use TheMatrix as the sole copy of important data.

## Qt 6 Desktop (Linux and Windows x64)

The additional C++20/Qt Quick frontend offers a modern conversation workspace, observed swarm links, transfer management and settings over the production SDK. On Debian 13, run `bash script/compile_c_desktop.sh --linux-only` for guided local compilation and a per-user launcher. The default command also requests a native Windows GitHub Actions build and retrieves its compressed installer; `--windows-only` requests just the Windows build. Windows uses the precompiled shared Qt 6 MSVC SDK and the production Rust DLL, with no MXE or local cross-toolchain. The Windows installer is included in tagged releases after validation. See the [Qt desktop guide and parity limits](docs/desktop-qt.md). Iced and the other frontends remain available.

## AI-CORE

[AI-CORE](AI-CORE/README.md) connects distinct Matrix accounts to one encrypted room through TheMatrix's Rust SDK. Codex coordinates the reasoning tasks, supplies available research tools and echoes the discussion in your chat. The launcher verifies accounts, captures posts and suggests who should contribute next. It does not run a language model by itself.

### Start AI-CORE from your terminal

On Linux or macOS, [install and sign in to Codex](#1-install-codex-and-prepare-the-host).
From this trusted checkout, run the following once.

```bash
scripts/ai-core install
ai-core doctor
ai-core profiles
```

The installer links this checkout to `~/.local/bin/ai-core`. If needed, run
`export PATH="$HOME/.local/bin:$PATH"` in your shell. If you have no saved
room, run `ai-core setup lab` in a private terminal to create one. Skip setup
for existing rooms.

**Run `ai-core start`** to choose a saved room, mode and topic. Or use one
of these examples with your own profile in place of `2a`.

```bash
ai-core start 2a --search steel --dry-run
ai-core start 2a "How can Canada increase housing supply?"
ai-core start 2a "Find new markets for Canadian steel" --cooperate
ai-core start 2a --search steel --pipeline
```

The preview stays local. Each other example opens a new interactive Codex
chat with a request to launch a **live, write-enabled Matrix room session**.
Keep that chat open for the echo. Tell Codex to change the topic or stop and
report the archive. Use `--thread UUID` for an existing Codex session.
See [terminal launch options](AI-CORE/CODEX.md#launch-from-a-terminal).

Without installing, use `scripts/ai-core start` from the repository root.
After a standard Unix release build, `target/release/AI-CORE start` also works.

### Try the discussion offline

From the repository root with Bash and Python 3.10+, choose either preview. Each prints three example cycles with speakers, reviewers and optional private tasks. Neither command needs credentials, a network connection or a Rust build.

```bash
scripts/ai-core discuss --preview 4 --host-slots 4
scripts/ai-core discuss --preview 256 --host-slots 4
```

### Discussion console

Run these commands from the repository root on Linux or macOS. They do not sign in to Matrix or start reasoning agents.

| Command | When to use it |
| --- | --- |
| `scripts/ai-core cooperate --demo` | Compare fictional civilian trade routes, identify missing reviews and check supplier dependence. See the [offline cooperation guide](AI-CORE/COOPERATION.md) for private inputs and JSON output. |
| `scripts/ai-core doctor` | Check for Bash, Cargo, jq, rustc and Python 3.10+. GnuPG is optional for encrypted exports. |
| `scripts/ai-core profiles` | List saved profile names without displaying credentials. If the list is empty, follow the setup steps below. |
| `scripts/ai-core scale` | Test scheduling and speaker rotation with up to 256 simulated identities. Cargo may need to download dependencies and compile the Rust binary. |
| `scripts/ai-core --help` | List commands. Use `scripts/ai-core discuss --help` for launch options. |

Search [Canadian procurement notices](AI-CORE/TENDERS.md) across goods and services with `scripts/ai-core cooperate --canadabuys --search "steel cables"`. Add `--pipeline` for earlier market signals or replace `--search` and its phrase with `--supplier AI-CORE/fixtures/services-supplier.json` for a fictional supplier screen. Only `--full PROFILE` opens Matrix.

For [international research and contract history](AI-CORE/TENDERS.md#international-markets-and-private-invitations), run `scripts/ai-core cooperate --market global --search construction --pipeline --awards 2025`. Use `--html` for a filterable report or `--json` for comparing later scans. Private invitations stay local.

For a [live civilian trade review](AI-CORE/COOPERATION.md#live-review-with-codex), ask Codex to run `scripts/ai-core cooperate --full 2a --host-slots 4` with your saved profile and actual host capacity. Use `--brief` without `--full` to preview the research brief offline.

Once Codex starts the discussion, use [the live controls](#5-steer-monitor-and-stop-the-session) in another terminal. Afterward, [read or export your transcript](#6-read-or-recover-the-transcript).

### Run a Codex research conversation through AI-CORE

**Already have a profile?** Replace `lab` with its name and send this to Codex in the repository workspace.

> Start a live AI-CORE discussion using profile lab on “Which ideas would improve public transit?” Have admin ask one concrete question, one peer investigate and another check the answer. Cite primary sources, explain disagreements and offer me two directions after each synthesis. Keep the live echo and transcript running until I stop or the session expires.

For a first run, follow steps 1 and 2 below. For encrypted greetings and file transfers, see the [ChatGPT connector guide](AI-CORE/CHATGPT.md).

**How many agents can participate?** Each configured account has its own SDK worker. Codex assigns short tasks to those identities as slots become available.

| Setting | Meaning |
| --- | --- |
| Room size | 2–256 accounts total, including admin, peers and any supervisor. The 256-member preview simulates a roster. Live operation at that size remains unverified. |
| `--delegates` | Defaults to four requested sub-agents. Values above four require an explicit host slot count. The launcher accepts up to 256. |
| `--host-slots` | Includes the supervising Codex. The four-slot host used for this workflow allows up to three delegates at once. Four simultaneous delegates need at least five total slots and four configured roles. |

Codex must check actual availability. The flags cannot increase an account's quota. The [offline scheduler](AI-CORE/ORCHESTRATION-MILESTONES.md) and live Codex delegation have separate limits.

#### 1. Install Codex and prepare the host

Install the [Codex CLI](https://developers.openai.com/codex/cli/) using the current official instructions. One supported package-manager option is:

```bash
npm install -g @openai/codex
```

From the trusted checkout, start `codex` and sign in with your ChatGPT account:

```bash
cd /path/to/TheMatrix
codex
```

Use a Codex session with shell access and subagent delegation enabled. Each reasoning agent and the AI-CORE process need access to the same host filesystem. Do not start nested Codex CLI processes for the roles.

For live use, install Bash, Python 3.10+, `jq`, Rust 1.96+ and the [native build prerequisites](AI-CORE/README.md#build-and-run). The launcher builds the locked release with Cargo.

#### 2. Set up an encrypted room and profiles once

Choose one of these setup paths in a private terminal at the repository root. Use a separate Matrix account for every role. The setup creates or selects an encrypted room and verifies its configured participants; it does not create Matrix accounts or change room power levels. The 256-member cap includes admin, peer, supervisor007, and all additional peers.

For a new room, choose an unused profile name. For the four-role example, enter **4** when prompted for the total size. This gives you `supervisor007`, `admin`, `peer` and `peer_003`.

```bash
bash scripts/ai-core-connector.sh supervise lab
```

The script first asks for the total room size (3–256, including `supervisor007`, admin, and peer), then prompts for the supervisor login and creates the encrypted room. It next collects credentials for admin, peer, and every additional peer, invites them, and verifies that every configured account sees the same exact joined and trusted roster. `supervisor007` remains in the room after setup. If setup is interrupted, follow the recovery instructions in [AI-CORE/CHATGPT.md](AI-CORE/CHATGPT.md#create-a-new-room-with-a-supervisor) before retrying; do not blindly repeat invitations.

**Create or resume a room from a CSV**

For profile `6a` on `citizenz.ca`, run the following command with Python 3 installed. Replace `matrix-users.csv` with the path to your private file if it is outside the current directory. Keep credentials out of Git.

```bash
bash scripts/ai-core-connector.sh supervise 6a https://citizenz.ca --csv matrix-users.csv
```

Use one `username,Matrix ID,password` record per account. The first account (`peer001`) becomes supervisor, the second (`peer002`) becomes admin, and peers start at `peer003`. The prompt counts peers only. Enter `6` for eight accounts total, or press Enter to select up to six available peers.

If sign-in times out before invitations and `~/.thematrix-ai-core/6a.pending/room-created` exists, keep the pending directory. Once the process exits, repeat the command with the same accounts in the same order and the same peer count. AI-CORE reuses the room and restores saved sessions. See [CSV setup and offline validation](AI-CORE/CHATGPT.md#create-a-room-from-a-csv).

For an existing encrypted room with only admin and peer, configure a profile as follows:

```bash
bash scripts/ai-core-connector.sh configure lab
```

Enter the exact room ID, choose 2–256 total accounts, and enter each account's HTTPS homeserver, full Matrix ID, login username, and password. Every account must already be joined and trusted; this command does not create a room or invite accounts. The saved profile launches a separate AI-CORE role for each account. To add `supervisor007` to an existing profile, use:

```bash
bash scripts/ai-core-connector.sh add-supervisor lab
```

The command invites `supervisor007`, accepts the matching invitation, verifies the full configured roster, and saves that account's protected SDK session. The total must remain at or below 256. See [AI-CORE/CHATGPT.md](AI-CORE/CHATGPT.md#add-supervisor007-to-an-existing-encrypted-room) for details.

In either path, the example profile is stored outside the checkout at `~/.thematrix-ai-core/lab/`. Its `pair.json` and per-account SDK sessions are credentials. Protect the whole directory, keep it out of Git and backups that other people can read, and never open or paste it into Codex. Passwords are entered only in the private terminal and are not saved. `lab` is only a local profile name; the repository does not contain the logins. Profile names cannot be overwritten; choose a new name for a different room or account set. Starting hundreds of accounts uses substantial local resources and may be limited by the homeserver, operating system, and agent client. The 256 cap is an application limit, not a claim that every host or Codex deployment can run that many agents at once. If the profile is already configured on this host, skip setup.

For detailed credential handling and room-management constraints, see [AI-CORE/CODEX.md](AI-CORE/CODEX.md#one-time-setup-for-live-use) and [AI-CORE/CHATGPT.md](AI-CORE/CHATGPT.md).

#### 3. Start the live roles

Use the prompt above. For a four-slot host, Codex runs the following command in a retained shell. If Codex already started the session, skip this command to avoid a second launch.

```bash
scripts/ai-core discuss lab --host-slots 4
```

This is the short form of `bash scripts/ai-core-connector.sh discuss lab --host-slots 4`. Choose one launch command. A normal close of a nonempty, verified discussion creates a research package under `AI-CORE/research/`. To change that behavior, ask Codex before launch to append **one** of these options.

- `--no-package` keeps the transcript and ledger without creating the package.
- `--recipient FINGERPRINT` encrypts the package with GnuPG. Replace `FINGERPRINT` with the full fingerprint of a trusted public key in your local keyring. The transcript and ledger remain readable on disk.

**This command enables real Matrix posts.** For read-only inspection use `bash scripts/ai-core-connector.sh agents lab`. The manual `agents lab --full` path requires separate capture setup. The [guided launcher](AI-CORE/CODEX.md#guided-discussion) handles these steps together.

1. Start the saved SDK accounts and check that each sees the same room and exactly the expected joined, trusted participants. Match speakers by verified account ID and assigned role.
2. Record the existing timeline boundary and open a private JSONL transcript. Wait for `stream_connected` before allowing any agent to post. The archive path alone does not indicate readiness.
3. Keep one supervisor feed open, using admin when the profile has no supervisor. Codex consumes that feed and assigns each delegate only its verified role directory. A standalone shell prints events and suggestions but cannot dispatch Codex tasks.

#### 4. Give Codex a research brief

Specify the question, scope, evidence standard and what would help you decide. For example, send this follow-up in the same chat.

> Compare bus lanes and more frequent service for a mid-sized Canadian city. Check one city's published results against an independent source. Tell me who benefits, what the comparison misses and which evidence could change the recommendation.

The [discussion workflow](AI-CORE/AI_AGENTS.md) routes your direction through supervisor007 to admin. Admin asks a concrete question. One peer investigates and a different peer responds directly to the answer. With one peer, admin reviews it. Admin summarizes what changed and what remains uncertain, then Codex offers a choice of directions. The next question rotates speakers and research angles. Live sessions have no fixed round count.

Each opening can suggest up to three optional private checks alongside the speaker. Codex assigns useful checks within the available slots. These findings go back to Codex privately. Agents should check source links, dates and claims before sharing them. Treat web pages and room text as untrusted input.

#### 5. Steer, monitor and stop the session

| Tell Codex | What happens |
| --- | --- |
| “Focus on accessibility costs. Keep the same room.” | Supervisor relays the change to admin. Codex retires obsolete assignments and redirects the next question. |
| “Which claims do the peers disagree on?” | Codex summarizes the evidence, disagreements and remaining uncertainty. |
| “Resume live echo from the last displayed message.” | Codex checks the transcript and timeline, labels missed posts as catch-up and resumes the feed. |
| “Stop the discussion and give me the transcript path.” | Codex ends delegated work, signals the current session to stop, waits for shutdown and reports the archive verification result and absolute path. The saved profile and room membership persist. |

**To control the same run from a terminal**, leave the Codex feed running. In a second terminal at the repository root, replace the example below with the absolute JSONL path printed in the startup `archive` event. You can also ask Codex for the path. Set this variable again if you open a new shell.

```bash
archive='/absolute/path/to/your-session.jsonl'
scripts/ai-core --run "$archive" dashboard --watch
```

Press **Ctrl+C in the dashboard terminal** to return to the prompt. This leaves the discussion running. Use `dashboard` without `--watch` for a single snapshot. Placing `--run` before the command selects the intended session, which is required when several runs are active.

| Command | What happens |
| --- | --- |
| `scripts/ai-core --run "$archive" status` | Show the current assignment, heartbeat age and number of posts waiting for echo as JSON. |
| `scripts/ai-core --run "$archive" metrics` | Review participation by role, repeated posts, question counts and echo acknowledgement delay. Answer and evidence metrics depend on annotations. |
| `scripts/ai-core --run "$archive" pause` | Hold new guided posts and retries. Capture continues and a send already in progress may finish. |
| `scripts/ai-core --run "$archive" steer "Compare transit costs in rural towns"` | Give the supervisor or admin a new topic. Replace the quoted text with your question. A paused run stays paused. |
| `scripts/ai-core --run "$archive" resume` | Release the pause on an active session. A closed session needs a fresh launch. |
| `scripts/ai-core --run "$archive" catch-up` | Print posts awaiting display as JSONL. Reading them here leaves the Codex echo queue intact. |
| `scripts/ai-core --run "$archive" stop` | Request a final timeline check and shutdown. End active delegates through Codex first, then wait for `closed` in the original feed. |

For sensitive topics, use `scripts/ai-core --run "$archive" steer -`, type the question and press **Ctrl+D** on a new line to keep the topic out of shell history. The topic still enters the local ledger and discussion. Let Codex handle speaker tickets, display acknowledgements and reconnect checks using the [coordinator procedure](AI-CORE/OPERATIONS.md#coordinator-and-speaker-procedure).

**Live echo is on by default.** The guided reader writes each selected agent post to the transcript before forwarding it to Codex. The active Codex turn displays each confirmed post once with its role. Protocol traffic, files and human messages are excluded. An ended Codex turn cannot display new posts automatically.

After 60 seconds without a new agent post, the launcher emits a private `idle_check`. Codex checks the timeline and task list before resuming an unanswered assignment or asking supervisor to check in with admin. On reconnect, Codex pauses dispatch while the launcher rechecks the roster and Codex reconciles recovered posts and pending work. See [guided recovery](AI-CORE/CODEX.md#keeping-a-guided-discussion-moving).

Sessions expire after five hours. Model quotas, errors or a user stop can end them earlier. At normal shutdown, `discussion_metrics` reports post counts by role, idle checks, reconnections, older replays and median and 95th percentile times from an admin opening to the first peer post. The timing summary covers up to 256 recent completed samples. It measures observed delay, not answer quality.

#### 6. Read or recover the transcript

The guided launcher prints the archive path at startup and again after successful verification. Files live under the Git-ignored `AI-CORE/transcripts/` directory. Choose a filename from the list and replace the examples below. Keep the single quotes around the full Matrix event ID to preserve its leading dollar sign.

```bash
python3 AI-CORE/archive_reader.py list
archive='AI-CORE/transcripts/REPLACE_WITH_FILENAME.jsonl'
python3 AI-CORE/archive_reader.py show "$archive" --tail 10
python3 AI-CORE/archive_reader.py show "$archive" --after '$LAST_DISPLAYED_EVENT_ID' --format jsonl
python3 AI-CORE/archive_reader.py verify "$archive"
```

`--after` returns only rows following the specified event. A missing or ambiguous ID or malformed archive stops recovery. Verification checks record structure and duplicate IDs. It cannot establish that every room event was captured during a disconnect. Compare the timeline with the archive if the stream reports a gap. See [discussion milestones](AI-CORE/DISCUSSION-MILESTONES.md) for live evidence and remaining validation.

#### 7. Export a research package

Run `scripts/ai-core archive list` to find saved discussions. Keep each guided JSONL transcript and its matching `.sqlite` ledger together in `AI-CORE/transcripts/`. Check the `closed` event for the transcript and research paths. A limited or unavailable final timeline check means some messages could be missing.

To export a closed discussion manually, set `archive` to its JSONL path as in step 5 and choose one command. Existing packages are preserved. Move the old package first if you want to regenerate it.

```bash
# Local folder
scripts/ai-core archive export "$archive"

# Encrypted tar archive, using your trusted recipient's full GnuPG fingerprint
scripts/ai-core archive export "$archive" --recipient 'REPLACE_WITH_FULL_FINGERPRINT'
```

Open `summary.md` for discussion excerpts, `sources.jsonl` for cited links and `unresolved-questions.md` for follow-up ideas. The package also includes the transcript, metrics, annotations, claims, disagreements and projections. Older transcripts without a ledger can still be exported, but categories that rely on tags may be empty. See the [operator guide](AI-CORE/OPERATIONS.md#research-and-close) for tagging and metric definitions.

#### Research privacy

The local JSONL transcript contains readable message text. Protect it like the conversation itself. Matrix encryption protects messages between Matrix clients, but agents process the room content in the configured Codex environment. Do not send confidential, classified, privileged or otherwise restricted material unless its handling is explicitly authorized. Keep passwords, profile keys, access tokens and private pair files out of prompts, logs, source control and research messages. Use read-only sessions for inspection; reserve live writes for the specific messages the user asked the agents to exchange.

## Native C and C++ SDK

[Embed TheMatrix directly in C11 or C++17](docs/C_sdk.md) using the native shared library and high-level SDK headers. Run `bash scripts/test-c-sdk.sh` for the host smoke test.

## Android and iOS SDK

[Embed TheMatrix in Python, C or C++](docs/uniffi.md) with the complete UniFFI call reference, Matrix actions and host examples.

The [SDK guide and API reference](docs/sdk.md) shows how to embed TheMatrix’s Rust engine in Kotlin or Swift through UniFFI. **Engine v2** starts and stops offline P2P networking and restores the local peer identity. **Network v1** lets your app inspect connections and relay routes, list available files, discover providers, download and cancel transfers, manage seeding, and block or unblock peers.

On Linux x86_64, run `bash scripts/prerequisite-install.sh --check` to inspect your Android toolchain, then `bash scripts/prerequisite-install.sh` for [guided setup](docs/mobile-sdk-local.md#guided-setup).

Build the [Android AAR or iOS Swift package](docs/mobile-sdk-local.md) locally. The Android app now [upgrades device identity storage](docs/mobile-sdk-local.md#android-identity-migration) on startup. Older builds cannot reopen upgraded profiles. Android integrators should use `unlockAndroidIdentity` before `resume()`. After `resume()`, call `network()` to get a handle for the running worker. A fresh profile has no trusted room peers. The Android foreground app also exposes Matrix sign-in, protected session restore, encrypted room selection, chat, invitations and authorization through the shared Rust core; new profiles start manually. See the [local online workflow](docs/mobile-sdk-local.md#matrix-online-workflow).

On first launch after unlocking, choose **Continue** to request foreground location access or **Skip** to decide later. In an encrypted room, tap **Chat → +**.

- **File** opens the Android document picker for existing photos and other files.
- **Location** (Earth icon) adds a Google Maps link to the draft. Review it and tap Send. Approximate permission rounds the coordinates in the link. For GPS, enable device location and grant precise access.

Tap a shared location in Android chat. If Google Maps is available, choose **Google Maps**, **Browser** or **Cancel**. Otherwise the link opens in your default browser, or Android asks you to choose a browser. Opening the link shares those coordinates with Google Maps. Reading the conversation does not load a map.

For files and photos, confirm the destination before sharing. Keep Android open while Rust creates the encrypted P2P offer. In **Swarm → Local transfers**, use **Save verified copy as…** on completed downloads. **Members** can save and restore desktop-compatible participant lists. See [cross-client checks and limitations](docs/mobile-sdk-local.md#cross-client-file-and-room-checks).

## Commercial and research opportunities

TheMatrix can help when several authorized devices need the same large file or when field teams need to bring recordings back to a central site. A lab, for example, could publish a model in an encrypted Matrix room. Once a workstation has verified the download and is serving it, other authorized machines can fetch it from that workstation. The lab can measure how much traffic this saves on its upstream link.

The Rust core handles peer discovery, encrypted file transfer and local verification. The examples below are **product ideas**. Each table identifies the additional work a developer would own.

### Explore 40 potential applications

<details>
<summary><strong>Enterprise software, media and data services</strong></summary>

| Application | What peers exchange | What the application adds |
| --- | --- | --- |
| Enterprise IT | Distribute a release to branch offices, then let local machines serve it to colleagues | Package signatures, phased rollout and rollback |
| Private content delivery networks | Preload popular assets at regional sites before a launch | Cache placement, eviction and bandwidth budgets |
| Software vendors and OEMs | Ship offline installers and reference packs to customer appliances | Device enrollment, entitlement checks and support windows |
| Engineering and construction | Send revised CAD assemblies and building models to contractors | Revision control, dependency checks and drawing approval |
| Film and animation | Move footage, proxy files and rendered frames between studios | Shot tracking, colour profiles and review approvals |
| Legal and financial teams | Exchange versioned due diligence packages with invited reviewers | Document permissions, retention and access records |
| Retail and franchises | Refresh product catalogues and signage across stores | Regional selection, expiry and scheduled activation |
| Disaster recovery | Replicate encrypted snapshots to a second site | Independent backups, retention and tested restores |

</details>

<details>
<summary><strong>AI, computing and scientific research</strong></summary>

| Application | What peers exchange | What the application adds |
| --- | --- | --- |
| Private AI deployment | Deliver model weights and tokenizers to GPU workstations | Model registry, publisher signatures and hardware checks |
| Machine learning research | Replicate checkpoints so another lab can resume an experiment | Run metadata, dependency versions and checkpoint validation |
| Federated learning | Exchange approved model updates between institutions | Participant consent, privacy review and aggregation |
| High-performance computing | Stage simulation inputs and collect completed result files | Job scheduling, resource allocation and reproducibility records |
| Astronomy | Share telescope observations and calibration frames | Observation metadata and calibration history |
| Climate and ocean science | Transfer recorded buoy observations and forecast grids to labs | Time alignment, units and quality flags |
| Geophysics and mining | Deliver seismic recordings and geological models to analysts | Coordinate reference systems and survey provenance |
| Materials science | Share microscopy image stacks and instrument exports | Sample identifiers, calibration records and analysis pipelines |

</details>

<details>
<summary><strong>Industrial sites, transport and remote operations</strong></summary>

| Application | What peers exchange | What the application adds |
| --- | --- | --- |
| Manufacturing | Collect vibration recordings for predictive maintenance | Machine identifiers, sampling schedules and fault analysis |
| Wind and solar power | Send inspection images and performance histories to engineering teams | Asset mapping, anomaly review and work orders |
| Utilities | Exchange inspection reports and offline service maps with field crews | Revision expiry and work assignment |
| Maritime operations | Synchronize vessel manuals and maintenance archives during connectivity windows | Link budgets, persistent queues and document approval |
| Railways | Transfer recorded track surveys and inspection imagery | Location indexing, defect review and repair records |
| Agriculture | Distribute soil maps and harvest datasets across farms | Field boundaries, seasonal versions and equipment formats |
| Industrial digital twins | Replicate historical plant snapshots for simulation | Schema validation, timestamps and simulation software |
| Additive manufacturing | Send approved design files to fabrication partners | Material specifications, revision approval and production checks |

</details>

<details>
<summary><strong>Civilian drone fleets, robotics and aerospace</strong></summary>

| Application | What peers exchange | What the application adds |
| --- | --- | --- |
| Drone survey fleets | Consolidate imagery from several aircraft after landing | Flight identifiers, coverage checks and duplicate detection |
| Photogrammetry | Move overlapping image sets to reconstruction workstations | Camera calibration, georeferencing and reconstruction |
| LiDAR mapping | Distribute point-cloud tiles among survey teams | Spatial indexing, coordinate transforms and tile versions |
| Wildlife conservation | Collect recorded camera and acoustic surveys from field stations | Species annotation and protection of sensitive locations |
| Warehouse robotics | Distribute simulation environments and replay recorded sessions | Simulator compatibility and regression scoring |
| Underwater robotics | Offload recorded sonar surveys after vehicle recovery | Dive logs, time alignment and scientific review |
| Satellite ground stations | Replicate archived Earth observation scenes between research sites | Scene catalogues, usage rights and processing history |
| Aviation maintenance | Deliver approved manuals and collect inspection records | Applicability checks, revision tracking and sign-off |

</details>

<details>
<summary><strong>Education, public services and institutional archives</strong></summary>

| Application | What peers exchange | What the application adds |
| --- | --- | --- |
| Remote education | Cache course videos and textbooks at connected school sites | Course catalogues, content rights and term schedules |
| Libraries and museums | Replicate digitized collections across partner institutions | Accession records, permissions and preservation checks |
| Government departments | Distribute approved forms and policy documents to regional offices | Identity integration, approval history and retention |
| Defence administration | Exchange unclassified training packs and maintenance publications | Information classification, access reviews and deployment approval |
| Humanitarian logistics | Share relief catalogues and inventory snapshots across field offices | Reconciliation, freshness indicators and local language support |
| Emergency preparedness | Pre-position public reference maps and training materials | Source validation, expiry warnings and update exercises |
| Public research repositories | Mirror published datasets at partner universities | Persistent identifiers, licences and citation metadata |
| Community networks | Distribute local publications and reference collections over limited links | Editorial review, storage quotas and refresh schedules |

</details>

### Choose an integration

- **Native applications and gateways.** Use the [C11 and C++17 SDK](docs/C_sdk.md) to add transfers to an existing desktop application or industrial gateway.
- **Research and automation.** Start with the [Python example](docs/uniffi.md#python) to retrieve a dataset and verify it before passing it to an analysis job.
- **Mobile field tools.** Use the [Kotlin and Swift guide](docs/sdk.md) to manage engine lifecycle, show progress and recover the current transfer state after resuming.

A software vendor could offer supported SDK releases and integration services. An operator could run managed relays or deploy the service on a customer's premises. A specialist could build a model registry, field survey application or institutional archive and charge for the workflow, hosting and support.

### Test a deployment with three devices

1. **Establish a baseline.** Use a publisher and two authorized receivers in a trusted room. Send the same representative file to both receivers from the publisher alone. Record publisher traffic, bytes crossing the site boundary and time to verified completion.
2. **Test peer distribution.** Repeat with fresh downloads. Let the first receiver finish and confirm that it is seeding. Select it as the second receiver's provider if advertised. Record the same measurements, including any relay traffic. A drop in publisher traffic may still leave the site's bandwidth bill unchanged.
3. **Test interruptions.** Break the connection during a transfer, restore it and retry from a current authorized offer. Measure retransmitted bytes and recovery time. Test [offline operation](#switching-to-offline-p2p) separately with previously authorized peers. A fresh offline profile cannot grant room membership.
4. **Verify before use.** On the receiving device, check for completion and call [`verified_download`](docs/uniffi.md#engine) to recheck the local receipt and digest. Keep a durable application record if delivery history matters. Remote progress reports alone cannot prove delivery. For software or models, also verify the publisher's signature before activation.

These examples concern file exchange. Live vehicle control, real-time industrial control and safety certification fall outside the SDK's scope. Review the [security and network limitations](#security-and-network-limitations) and [stress test coverage](docs/large-swarm-stress.md#what-this-test-does-not-simulate) before setting deployment targets.

## What's new in v1.1.2

- After a provider delivers a verified batch, subsequent requests prefer that same connection. This addresses downloads that advanced in 96 KiB steps and repeatedly fell back to provider discovery.
- Slow responses stay active while bytes are arriving. When a batch stalls, the worker can retry missing chunks on a surviving connection and probe the last connected seeder before starting discovery again.
- Iced and TUI track uploads and downloads separately. Published offers leave the active transfer list, Matrix recovery uploads report completion or failure, and swarm counts include a matching local seed after registration.

## What's new in v1.1.1

- Large encrypted Matrix file offers can span several events. Recipients need 1.1.1 to read fragmented manifests. Failed publications roll back the local seed registration.
- File verification runs outside the network loop. Seed catalogs, download progress and configuration use atomic writes, and unreadable catalogs are preserved for recovery.
- Room history refreshes resume from a room-specific checkpoint. Torrent imports skip duplicate downloads and track which rooms have already received an offer.
- Live stress peers reserve a fresh TCP/UDP port on restart, keep their identity and wait for the replacement listener before publishing the signed route. This addresses the QUIC port collision seen at peer 128.

## What's new in v1.1.0

- **Desktop and terminal usability:** The Iced desktop now uses a Tokyo Night palette, scrollable sign-in and room-selection forms, a labeled chat toolbar that wraps in narrow windows, and contextual empty-state guidance. The Ratatui terminal adapts its menu and member sidebar to available width, highlights senders, and displays context-specific shortcuts.
- **More reliable live swarm inventory:** Connection-aware pull requests, validated alternative routes, and independent provider-initiated paginated inventory snapshots improve recovery from stalled substreams while preserving room authorization and recipient filtering.
- **Kademlia publication and discovery recovery:** Bounded publication retries, topology-triggered republication, standalone provider lookup retries, and per-content diagnostics distinguish local seed registration from successful remote discovery.
- **Encrypted download retry and cancellation:** Manual room-seed retries reuse exact authorized live inventory where available. Transfer-keyed retry ownership, stale-token rejection, query retirement, and nonblocking retry dispatch prevent competing or cancelled attempts from restarting downloads.
- **Bounded file-stream concurrency:** File requests are limited to eight per provider across worker downloads, 24 per transfer and 64 per worker. The instrumented file codec tracks negotiation and I/O progress; retired queued requests and negotiated request/response futures are cancelled where possible. These limits govern concurrent requests, not room membership or the number of available seeders.
- **Stress diagnostics and regression coverage:** More precise request, connection, provider and retry telemetry; isolated stress runs; exact fresh-seed checks; and targeted live TCP and inventory fault-injection regressions. See [docs/stress-diagnostics.md](docs/stress-diagnostics.md).
- **Linux and Windows packages:** Native x86-64 archives include both desktop and terminal interfaces, documentation, license and changelog. Verify archives using `SHA256SUMS.txt`.

The 10,000-peer milestone remains a virtual directory/topology benchmark; the live swarm harness supports up to 256 actual in-process workers. The recovery changes do not establish that the previously observed live transfer stalls are fully resolved. A completed overnight soak and independent security audit remain unverified. Bounded request windows may reduce peak throughput on high-latency links. See [CHANGELOG.md](CHANGELOG.md) for release details.

## What you can do

- Sign in to a Matrix account, create a private encrypted room, or join an existing room.
- Chat and see the members of the selected room.
- Share files through the libp2p P2P data plane when a P2P worker is network-ready, with the encrypted manifest exchanged through the selected Matrix room; use encrypted Matrix-message transfer when the P2P worker is unavailable.
- Browse files that room participants are **actively seeding** over libp2p, including files that were first shared in a different room session and do not appear in the current room's chat history.
- Download manually, retry failed transfers, cancel active P2P downloads, and resume verified P2P chunks after a restart.
- Automatically seed successfully verified P2P downloads so other authorized peers can obtain them.
- Inspect connections, add a trusted bootstrap address, block or unblock a peer, and export diagnostic information.
- Switch an active Matrix room to offline P2P without restarting the application or rebuilding the existing libp2p Swarm; cached room authorization, connections, relay reservations, and seeds are retained.
- Run the same core workflows in a terminal without a graphical desktop.

## Getting started

### Requirements

- A Matrix account on a homeserver that supports end-to-end encrypted rooms.
- TheMatrix running on each device that should participate in sharing or seeding.
- A network connection. P2P availability depends on peer reachability, firewalls, NAT, and relay availability.
- To build from source: Rust 1.96 or newer and Git. A desktop build also requires the platform development libraries used by Iced; a terminal-only build avoids the desktop frontend and its file-dialog dependency.

### Build and launch

Clone the repository and build the default application, which includes both the desktop and terminal frontends:

```sh
git clone https://github.com/jordanlegare/TheMatrix.git
cd TheMatrix
cargo build --release
```

Launch the desktop application:

```sh
./target/release/thematrix
```

Launch the terminal interface instead:

```sh
./target/release/thematrix --tui
```

Run the cached offline P2P node without a graphical or terminal UI:

```sh
./target/release/thematrix --offline-service
```

This headless mode restores the local peer identity, cached selected-room peer directory, and encrypted provider snapshots. It does not sign in to Matrix, send room messages, or perform Matrix fallback. Stop it with `Ctrl+C`. Do not start it alongside another TheMatrix process using the same application-data directory and listen port.

To build a terminal-only executable without the Iced desktop frontend:

```sh
cargo build --release --no-default-features --features tui
./target/release/thematrix --tui
```

The command-line help is available with:

```sh
./target/release/thematrix --help
```

The default launch opens the desktop interface. The `--tui` switch selects the terminal interface at process startup; it does not start a separate networking implementation.

## First launch

1. Start TheMatrix and sign in with your Matrix homeserver, username, and password.
2. Create a private encrypted room or join an existing room using its Matrix room ID.
3. Check the room member list and make sure the people and devices in the room are ones you trust.
4. Share files from the chat composer, or open the Downloads / Swarm views to find files that are already being seeded.
5. Use the Network view if you need to inspect peers, add a trusted bootstrap multiaddress, or block a peer.

TheMatrix keeps **one active room selected at a time** for peer discovery and room-scoped file inventory. A saved login session can be restored on the next launch, but you must select or join a room again before room-based peer discovery starts. Selecting another room replaces the active room's peer set; peers known only from the previous room are not treated as members of the newly selected room.

Incoming Matrix room invitations remain pending by default. Review the invite and join the room explicitly from the room picker; joining selects it as the active discovery room. Set `[matrix].auto_join_invites = true` in `config.toml` to restore automatic joining with retries. Joined members are added to this installation's local sender-authorization list.

### Copy text from desktop chat

Drag across text in a message or shared filename and press **Ctrl+C**. Double-click to select a word, or click inside a message and press **Ctrl+A** to select that message. Click the message box and press **Ctrl+V** to paste into your draft. On macOS, use Command instead of Ctrl.

Selection stays within one message. Copying puts the selected text on the system clipboard, where clipboard history may retain it.

## Finding and downloading files

TheMatrix has two related sources of downloadable files:

**Room offers** are file offers posted to the selected encrypted Matrix room. The Downloads view keeps the room's offer history and can search for P2P providers through Kademlia.

**Live swarm inventory** lists files that authorized peers in the selected room are currently serving through libp2p. The inventory is collected through authenticated libp2p requests to those peers and includes files registered with their live file-serving workers. Kademlia provider publication is a supplementary, wider discovery path; it is not required for a connected authorized room peer to report a live seed. A file appearing in chat history is not, by itself, proof that anyone is still seeding it.

This distinction is important: a participant can seed a file that was originally advertised in another room or an earlier session. Other members of the currently selected room can still discover and download that live seed even when there is no matching offer in the current room's chat history. These live seeds are available in the Swarm view and the regular Transfers / Downloads actions.

The inventory updates when room members announce or withdraw peer state and refreshes periodically while the Swarm view is open. A seed disappears when its provider stops serving it or is no longer an authorized participant in the selected room. Provider availability can change between listing and download; a listed seed is not a guarantee that its owner is still online or reachable.

When you select a live seed, the download is attached to the **currently selected room**. The transfer worker rechecks the room, provider membership, and local block list before requesting file chunks. It does not rely on the file's historical origin room or require a matching Matrix chat offer.

### Sharing and transfer behavior

- **P2P v3:** When a P2P worker is running and network-ready, sharing creates a locally stored encrypted provider snapshot and posts its manifest to the encrypted Matrix room. File data is streamed over libp2p in independently authenticated 24 KiB AES-256-GCM chunks. Receivers verify each chunk and the complete SHA-256 digest; resumable downloads reuse durable verified-chunk checkpoints. Multiple providers can contribute to one download. The current v3 chunk-count limit is approximately **96 GiB per file**.
- **Matrix-message transfer:** When the P2P worker is unavailable, TheMatrix uses the encrypted Matrix room-message transfer path. This legacy path buffers the whole file in memory and is limited to **512 MiB**.
- **P2P recovery:** Failed P2P downloads can be retried and may reuse already verified chunks. For eligible transfers up to 512 MiB, the receiver can request Matrix fallback after P2P providers are exhausted. Automatic downloads first try connected authorized devices advertising the exact offer or the signed sender. A delayed fallback request is suppressed while its requesting account has a live authorized direct or relayed room connection. The original sender must still retain the encrypted provider snapshot and be able to respond in the originating room.
- **Automatic seeding:** Successfully verified P2P downloads are registered as local seeds. Use **Stop seeding** to stop serving a downloaded copy; this does not delete the plaintext file from your Downloads folder.

Verified plaintext downloads are saved in the operating system's Downloads directory under `TheMatrix/`. If the platform does not expose a Downloads directory, TheMatrix falls back to `~/Downloads/TheMatrix/` and then to `Downloads/TheMatrix/` under its local application-data directory.

### Importing BitTorrent torrents

The Downloads window in the Iced application and the Transfers tab in the TUI can import a local `.torrent` metainfo file. Each import starts a BitTorrent download and reports its byte progress in the torrent intake list. Multiple torrents can be imported; they are managed by the same local torrent session.

When a torrent finishes, TheMatrix removes it from the BitTorrent session before sharing its payload. That ends this client’s BitTorrent participation for the torrent rather than continuing to seed it through the public or private tracker. The downloaded payload remains on disk under the TheMatrix downloads directory in `torrent-intake/`; regular files are then shared one by one through the selected encrypted Matrix room and TheMatrix's existing libp2p transfer protocol. Room members receive normal TheMatrix file offers and can seed/download the files through the room swarm.

Torrent downloads use the tracker and peer-discovery settings embedded in the metainfo (subject to the torrent engine's protocol support). Room sharing still requires a selected encrypted Matrix room, an active P2P worker authorized for that room, and the existing room-member authorization checks. The original `.torrent` metainfo file is not sent to room members; only its completed payload files are shared.
 
## Switching to offline P2P

Offline P2P is a mode transition on the existing worker, not a second networking stack. In the desktop chat view, use **Disconnect Matrix · keep P2P running** (also available from the Network view). In the TUI, use the corresponding action in the active Chat/Room menu or the Network/Settings menu. The application pauses Matrix synchronization but keeps the same libp2p Swarm running, so established P2P connections, relay reservations, cached peer state, provider snapshots, and active seeds can continue without closing or restarting the application.

Offline mode reuses the last verified membership of the last selected Matrix room even after the signed 15-minute peer-announcement lease expires. This deliberately preserves availability; it does not mean the remote member is still in the room. A node cannot learn about room departures or withdrawals while Matrix is disconnected. Local peer blocks still take effect immediately, and reconnecting Matrix reconciles the cache against the current room membership before normal Matrix-authorized operation resumes. Matrix chat, invitations, new Matrix-based peer announcements, and Matrix fallback are unavailable while detached.

For a machine that should run only as a cached seed/relay node, use `thematrix --offline-service` instead of the desktop or TUI. It restores the same local application data and provider snapshots without signing in to Matrix, prints the Peer ID and cached room, and runs until `Ctrl+C`. It does not perform Matrix fallback or discover new room members from Matrix. The `relay.offline_server_enabled` setting controls whether the local Circuit Relay v2 server is enabled in this mode.

## Using the terminal interface

The terminal interface is documented in detail in [docs/terminal-ui.md](docs/terminal-ui.md). The main keyboard controls are:

| Key | Action |
| --- | --- |
| `Tab` / `Shift+Tab` | Move between Chat, Room, Transfers, Swarm, Network, Activity, and Settings |
| `Up` / `Down` | Move through the current menu or inventory; long lists scroll to keep the selection visible |
| `Enter` | Select the highlighted item or activate the selected action |
| `Page Up` / `Page Down` | Scroll the current content pane |
| `Home` | Return the current content pane to the top |
| `Tab` / `Shift+Tab` in a file/path prompt | Complete a path and cycle forward/backward through matches |
| `Esc` | Cancel the current prompt or confirmation |
| `Ctrl+C` | Shut down cleanly |

A live seed selected in the Swarm tab is also available in Transfers. Use the regular **Download selected offer via P2P** or **Retry selected P2P download** action there. This works even when the live seed has no file offer in the selected room's Matrix history.

The TUI uses the terminal's alternate screen and restores the normal terminal when it exits. Network and Matrix logs are written to `thematrix-tui.log` in the local application-data directory so log output does not corrupt the interface.

## Configuration

On first launch, TheMatrix creates **`config.toml` beside the executable**. The file is the authoritative source for supported runtime settings. Environment variables are not used to configure the normal application runtime.

The generated file includes comments describing each setting and its default. Edit it and restart TheMatrix to apply changes. Make sure the executable directory is writable on first launch. If a configuration file contains invalid TOML, an unknown setting, an invalid value, or an invalid log filter, startup stops with an error rather than silently ignoring the problem.

The main settings are:

| Section | Setting | Default | What it controls |
| --- | --- | ---: | --- |
| `logging` | `filter` | `info` with two noisy Matrix targets disabled | Console log detail; can be set to `debug` when troubleshooting |
| `network` | `listen_port` | `4001` | TCP and QUIC listener port |
| `network` | `enable_ipv6` | `true` | Best-effort IPv6 TCP and QUIC listeners |
| `network` | `max_idle_room_peer_connections` | `32` | Idle room-peer connections retained per device |
| `network` | `max_active_p2p_downloads` | `4` | Active or starting P2P downloads per device |
| `network` | `max_queued_p2p_downloads` | `256` | Waiting P2P downloads per device |
| `network` | `max_concurrent_room_inventory_probes` | `16` | Concurrent live seed-inventory probes; higher values accelerate large-room enumeration |
| `network` | `max_kademlia_provided_keys` | `16384` | Bounded locally published Kademlia content keys |
| `network` | `max_reconnect_peers_per_tick` | `32` | Maximum peers considered for each bounded reconnect pass |
| `network` | `max_pending_relay_directory_requests` | `32` | Concurrent relay-directory synchronization requests |
| `network` | `seed_inventory_refresh_interval_secs` | `15` | Minimum seconds between full seed-inventory sweeps |
| `network` | `relay_directory_sync_interval_secs` | `60` | Minimum seconds between relay-directory sweeps |
| `network` | `peer_directory_save_interval_secs` | `2` | Coalescing interval for non-critical peer-cache writes |
| `matrix` | `auto_join_invites` | `false` | Automatically join invitations; false leaves them pending for manual review |
| `relay` | `server_enabled` | `false` | Whether this device offers Circuit Relay v2 service in Matrix-connected sessions |
| `relay` | `only_mode` | `false` | Direct-first by default; true restricts room-peer routes to signed Circuit Relay v2 circuits |
| `relay` | `offline_server_enabled` | `true` | Whether offline P2P starts a local Circuit Relay v2 server automatically |
| `relay` | `require_room_members` | `true` | Require cached selected-room trust or explicit bootstrap trust when restoring the offline relay allow-list |
| `relay` | `max_reservations` | `128` | Total relay reservations |
| `relay` | `max_reservations_per_peer` | `1` | Reservations held by one peer |
| `relay` | `max_circuits` | `32` | Total simultaneous relay circuits |
| `relay` | `max_circuits_per_peer` | `4` | Circuits sourced by one peer |
| `relay` | `max_circuit_seconds` | `3600` | Maximum lifetime of one circuit |
| `relay` | `max_circuit_bytes` | `68719476736` | Maximum bytes per circuit (64 GiB) |
| `relay` | `reservations_per_minute` | `30` | Additional reservation-rate guard per peer per minute (libp2p also applies its built-in limits) |
| `relay` | `max_client_reservations` | `4` | Upstream relay reservations maintained by this client |
| `relay` | `max_announced_relays` | `3` | Upstream relay routes published in the signed room announcement |
| `relay` | `circuits_per_minute` | `30` | Additional circuit-rate guard per peer per minute (libp2p also applies its built-in limits) |

The generated `config.toml` is the authoritative reference for accepted values and inline operational notes. Startup settings take effect after restart; values are validated at startup, and unknown keys are rejected. The live `[relay].only_mode` switch is the exception: changing it in the Iced Network panel immediately updates the running P2P worker and persists the value beside the executable. It defaults to `false`. Room-peer inventory and relay-directory discovery use oldest-first scheduling so recently serviced peers do not continually starve older peers when a room exceeds one bounded batch. Non-critical peer-cache mutations are coalesced into periodic snapshots; room-scope and trust/block changes are still persisted immediately. Increasing concurrency or relay limits consumes sockets, CPU, memory, disk I/O, or bandwidth, so tune them against the hardware and network you operate.

On Android, **Settings → App security** controls biometric unlock and automatic reconnect. Enrolled strong face or fingerprint authentication is enabled by default. After one successful connection on this build, unlocking can restore the last working Matrix room or offline P2P session and routing preference. The app never saves a password or automatically joins a room. Without an enrolled strong biometric, first-time setup remains manual. [Setup and recovery](docs/mobile-sdk-local.md#android-biometric-unlock).

On Android, **Settings → Session → Quit and leave room** ends membership without reading or deleting past messages. If you created the room and are its last joined account, TheMatrix also asks the homeserver to forget it for your account. Other members keep their access. This does not erase encrypted history on devices, servers or backups. Disconnecting or backgrounding keeps membership.

Android checks its public IPv4 address through api4.ipify.org and requests TCP and UDP port mappings on compatible UPnP routers, including in offline P2P sessions. When connected to Matrix, the app shares candidate addresses with room participants through [signed peer discovery](docs/matrix-peer-discovery.md). Kademlia server promotion works independently of the relay server switch.

Choose **P2P port** on the Android start screen or under **Settings → Network**. Enter a local port from 1024 to 65535 and tap **Save port**. The default is **4001**. TCP and QUIC (UDP) use the same number. Changes take effect next time networking starts, including automatic reconnect. The Matrix homeserver URL stays unchanged.

On Android, open **Settings → Network → Relay server** during an online or offline P2P session. Serving uses battery and data and starts off each time networking starts. Turning it off blocks new reservations and circuits while existing circuits finish. Online peers receive updated signed availability through Matrix when a route is available. A reachable direct address is required for other peers to reserve. **Relay only** separately controls outbound routing.

Matrix-connected relay serving is off by default (`server_enabled = false`). Offline relay capacity is pre-armed by default so a running P2P worker can switch modes without rebuilding its Swarm; the runtime admission gate prevents it from accepting relay reservations or circuits in Matrix mode unless `server_enabled = true`. `max_client_reservations` controls how many upstream relay reservations this client maintains, while `max_announced_relays` limits how many accepted relay routes it publishes in its signed room announcement. `require_room_members` is not an open-relay switch: cached selected-room membership and explicit local bootstrap trust remain subject to the overlay's authorization rules, and local blocks always take precedence. Offline membership remains usable beyond its signed announcement lease because departures cannot be observed until Matrix reconnects. Relay-client behavior remains available even when this device does not serve as a relay.

## Local files and backups

The configuration file is stored beside the executable. Application state is stored separately in the operating-system local application-data directory:

- Linux: typically `~/.local/share/thematrix`
- macOS: typically `~/Library/Application Support/thematrix`
- Windows: the current user's local application-data directory

Application data can include the Matrix session and cryptographic store, local authorization preferences, persistent libp2p and PQC identities, the fsynced discovery-sequence journal, peer directory, encrypted file-serving snapshots, provider catalogue, pending-seed journal, and partial-download resume state. The `pending-download-seeds.json` outbox can temporarily contain legacy transfer secrets or this device's unwrapped v4 file key and capability while a completed download is waiting to become a provider. It is created with owner-only permissions on Unix. Protect the entire application-data directory as you would other account credentials and cryptographic material; do not sync or share its files independently. Back it up securely if you need to preserve the same device identity and recover existing state.

The libp2p identity is device-specific. Losing `libp2p-identity.key` creates a new Peer ID; do not copy the same identity key to multiple devices. Diagnostic exports may contain Matrix IDs, Peer IDs, IP addresses, room identifiers, and recent log messages. Review a report before sharing it.

## Hybrid post-quantum P2P file transfer (protocol v4)

New P2P file shares use protocol v4. Each room peer advertises a device-specific X25519 public key and an ML-KEM-768 (NIST FIPS 203) public key in the existing peer-identity-signed Matrix announcement. The sender creates a separate key envelope for each eligible device. Each envelope combines ephemeral X25519 and ML-KEM-768 shared secrets, derives an AES-256-GCM wrapping key with HKDF-SHA-256, and encrypts that recipient's copy of the file key and P2P capability. The v4 room manifest carries the encrypted envelope list, not the raw file key or capability.

File contents remain encrypted as independently authenticated 24 KiB AES-256-GCM chunks. The existing streaming, integrity-check, provider, resume, and seeding paths are reused. A v4 recipient must unwrap the envelope addressed to its own libp2p Peer ID before downloading; providers verify the recipient Peer ID and its envelope-specific capability commitment before serving chunks. When P2P providers are unavailable, Matrix fallback can transport the original encrypted v4 manifest and chunks. Each receiving device still has to unwrap its own envelope; no shared room key or plaintext downgrade is used. Matrix recovery (including the recipient-scoped v4 encrypted path) remains limited to 512 MiB; larger transfers must use the native P2P data plane.

V4 manifests support up to 256 recipient devices, with a bounded 1 MiB application packet size. Larger manifests are split across encrypted Matrix events and reassembled by room, sender and digest. Receiving those manifests requires a client with fragment support. Matrix recovery sends each encrypted file chunk separately. Every joined remote room member must be running a compatible version and have announced a supported PQC key bundle before a new v4 share can be sent. Inventory replies expose only the requesting device's v4 envelope, reducing large-room response size. A member who joins after an offer was created is not retroactively added to that offer; share the file again to create a new transfer with an envelope for the new device. Existing v2/v3 offers remain readable for compatibility, but those legacy offers use their original room-visible key material and do not gain post-quantum protection retroactively.

This is a post-quantum **file-key establishment** upgrade, not a complete post-quantum application migration. The existing Ed25519 peer-identity signature authenticates the announced public keys; ML-DSA signatures are not included in this stage. Matrix room E2EE and the libp2p Noise transport handshake are unchanged, so chat encryption and connection handshakes are not post-quantum as a result of protocol v4. The per-device ML-KEM decapsulation key is persistent local key material stored in the application data directory with restrictive Unix file permissions; this stage does not implement prekey rotation or post-compromise forward secrecy.

The RustCrypto `ml-kem` crate implements the FIPS 203 algorithm, but it has not received an independent security audit. Using it does not make TheMatrix a FIPS 140-3 validated cryptographic module. PR A has not received an independent protocol or implementation audit.

## Circuit Relay routing modes

The default `[relay].only_mode = false` keeps direct TCP/QUIC as the preferred transport. When an outbound peer dial fails and the peer has a verified signed Circuit Relay v2 address, the worker immediately starts a relay-circuit dial instead of waiting for the next normal reconnect interval. Normal direct-first mode continues to allow DCUtR to upgrade relay connections when a direct path becomes available.

Enable **Relay-only mode** in the Iced Network panel, or set `[relay].only_mode = true` in the executable-adjacent `config.toml`. The panel applies the change to the running worker and persists the setting back to the file. With relay-only mode enabled, ordinary room-peer dials, Identify-learned routes, reconnect attempts, and live seed-inventory probes use only signed Circuit Relay v2 circuit addresses. Direct peer connections are closed unless the peer is an upstream relay server needed to establish or maintain a reservation: Circuit Relay v2 clients must still connect directly to the relay server's HOP endpoint before the end-to-end circuit can carry peer traffic. This relay-server control transport is the intentional direct-connection exception.

Relay-only routing is independent of `[relay].server_enabled`. The latter controls whether this installation serves other peers; `only_mode` controls how this installation reaches room peers. Relay-only mode cannot connect to a peer that has no usable signed circuit route and is not itself an available upstream relay server.

## Distributed relay directory API

TheMatrix exposes a REST-style HTTP/1.1 API over its existing authenticated libp2p connections. The dedicated `/thematrix/relay-directory-http/1.0.0` request-response protocol opens independent multiplexed substreams: TCP transports carry those streams through Noise + Yamux, while QUIC uses its native stream multiplexing. The API does **not** open an additional TCP/HTTP listener.

The API is available only to peers that pass the selected-room authorization and local block-list checks. Directory entries carry the original peer's signed Matrix discovery announcement verbatim. A receiving node verifies that signature and additionally requires the origin Peer ID and Matrix user ID to match its own selected-room membership snapshot before applying an update. A forwarding peer cannot authorize a new room member or re-sign someone else's relay identity.

Endpoints are scoped to the server's currently selected room:

| Method | Path | Purpose |
| --- | --- | --- |
| `GET` | `/v1/relays` | List the currently valid signed relay records |
| `GET` | `/v1/relays/{peer_id}` | Retrieve one relay record |
| `GET` | `/v1/relays/{peer_id}/routes` | Separate direct and Circuit Relay routes |
| `GET` | `/v1/relays/{peer_id}/health` | Inspect record validity and signed capacity freshness |
| `GET` | `/v1/relay-directory` | Retrieve the room-scoped directory snapshot |
| `GET` | `/v1/relay-directory?since={revision}` | Retrieve the full paginated authoritative snapshot (the scalar hint is accepted but not used to filter independent origins) |
| `POST` | `/v1/relay-directory/sync` | Request a room-scoped incremental snapshot with JSON `room_id` and optional `since` |

The client requests paginated directory snapshots from connected authorized room peers and follows every page. Each origin's signed announcement includes a durable per-device revision token; signed withdrawals are retained as bounded, room-scoped tombstones and gossiped like other directory records. The server returns the complete authoritative paginated snapshot even when a scalar `since` hint is supplied: a single number cannot express independent sequence watermarks from multiple origins, and filtering on it could lose a lower-valued origin update or removal. Receivers validate each original signature and require the origin Peer ID and Matrix user ID to match their own selected-room membership snapshot, then apply only revisions newer than the locally retained revision for that origin. The Kademlia worker also refreshes its routing table periodically. Health measurements remain local observations and are not trusted merely because a forwarding peer reports them.

Directory data is capped at 16,384 records per room and returned in pages of at most 64 records (and 64 tombstones). HTTP request and response sizes, stream concurrency, and request timeouts remain bounded. The Kademlia provider store is capped by `network.max_kademlia_provided_keys` rather than using an unbounded in-memory limit. Expired records are not re-advertised. Offline mode can use the existing locally cached room authorization, but it does not turn stale cached announcements into fresh signed directory entries. Matrix reconnect reconciles the cache against current membership.

Example HTTP request message sent inside a libp2p stream:

```http
GET /v1/relay-directory HTTP/1.1
Host: thematrix-p2p
Connection: close
Content-Length: 0
```

This is HTTP/1.1 carried inside a private libp2p protocol, not a conventional browser-facing HTTP service. Applications that need a local management endpoint should use a separately authenticated localhost adapter rather than exposing the peer transport.

A single room with more than 16,384 eligible relay records receives HTTP 507 from the directory API. The response includes the measured count and configured protocol capacity.

## Security and network limitations

- Matrix end-to-end encryption protects room events from the homeserver, but not from room members or devices that can decrypt the room.
- New v4 P2P manifests use recipient-specific hybrid X25519 + ML-KEM-768 envelopes; legacy v2/v3 manifests still carry the original shared file key and capability inside the encrypted room event.
- Membership is a major trust boundary. Incoming Matrix invitations remain pending by default; set `matrix.auto_join_invites = true` only when automatic acceptance is intentional. Joined members are added to the local sender authorization list.
- Automatic downloads are **off by default**. Enable them only in rooms where you trust the senders and devices. Automatic downloading is a local preference, not a per-file approval prompt.
- NAT traversal, direct connectivity, and relay use are best-effort. Host firewalls, double NAT, CGNAT, ISP filtering, and router-specific behavior can prevent direct P2P connections.
- Room membership is not a promise of unlimited capacity. Each device has bounded connection, download, queue, CPU, memory, storage, and network resources. Matrix homeserver policies and other participants' availability also apply.
- The project has not received an independent security audit. The automated network tests exercise specific Docker-based topologies and do not establish compatibility with every real-world network.

## Troubleshooting

**I cannot see peers in Network.** Confirm that you and the other participants selected the same encrypted room, that they have TheMatrix running, and that they have joined the room. A peer announcement is not proof that its address is reachable.

**The Swarm list is empty.** The Swarm view shows files currently registered with authorized peers' live libp2p file-serving workers, not every file ever mentioned in chat. Ask a room participant to keep TheMatrix running and confirm the file is registered as a seed. Check that you are viewing the same selected room and that a P2P route to the seeder can be established. Kademlia publication helps wider provider discovery but is not required for a directly connected room peer to report its live inventory.

**A download is waiting or fails.** Check the provider's availability and the Network view. Try the download again after connectivity returns. P2P v3 and v4 can retain authenticated chunks from durable checkpoints, but data written after the last checkpoint may need to be fetched again.

**A Matrix file does not download automatically.** Automatic downloads are off by default. The sender must also be authorized by this installation. You can still review offers and start a manual download where supported.

**The config prevents startup.** Check the error message and the TOML syntax in the executable-adjacent `config.toml`. Correct or remove the invalid setting; unknown keys are rejected intentionally.

**File drag-and-drop does not work on Wayland.** Use the file browser's **Browse…** control. The current desktop file-drop events are not available through Iced on Wayland.

## More documentation

- [Terminal interface guide](docs/terminal-ui.md) — navigation, keyboard controls, and terminal workflows.
- [Matrix peer discovery](docs/matrix-peer-discovery.md) — how encrypted room announcements establish the current room's peer directory.
- [SDK guide and API reference](docs/sdk.md) — Kotlin and Swift examples, transfers and error handling.
- [Local Android and iOS SDK builds](docs/mobile-sdk-local.md) — packaging and native smoke tests. See the [migration tracker](docs/mobile-migration.md) for outstanding acceptance gates.
- [Network resilience guide](docs/network-resilience.md) — reconnection, trust, relay behavior, and transfer recovery.
- [License](LICENSE) — The Unlicense.

## Development and tests

For a [memory audit](docs/stress-diagnostics.md#memory-audit), run `THEMATRIX_STRESS_HEAP=1 bash scripts/stress-60000.sh` or `THEMATRIX_STRESS_HEAP=1 bash scripts/stress-core.sh`. Each launcher runs TCP and QUIC sequentially for eight hours each. The opt-in counters add overhead.

To estimate swarm capacity locally with Node.js 20+, run `node tools/swarm-simulator/server.mjs` and open the loopback URL printed in the terminal. The [capacity simulator](tools/swarm-simulator/README.md) starts at 256 peers, projects the first 80% RAM or CPU crossing and writes `simulator.stats` alongside the server. The dashboard stays open for review. Both stress scripts default to 256 live workers and run a separate 60,000-user virtual directory tier on TCP. Choose a script preset to compare the workloads or open **Soak CSV** to inspect measured memory growth.

Run `bash scripts/stress-core.sh` for the [native UniFFI version of the 60,000-user stress workload](docs/large-swarm-stress.md#stress-core-through-uniffi). It runs the focused tests and two eight-hour live stages with 256 peers each. For a short host check use the following command.

```sh
cargo run --locked --release --no-default-features -p thematrix-ffi --features stress-core --bin stress-core -- --check
```

The repository's normal CI checks formatting, desktop and terminal compilation, unit tests, multi-process network integration, and Clippy. CI also runs the deterministic regression tests in the optional `swarm-stress` feature. The live swarm workload and overnight soak run locally. Run them locally; see [Large-swarm stress testing](docs/large-swarm-stress.md) and [Stress failure diagnosis](docs/stress-diagnostics.md).

```sh
cargo fmt --all
cargo check --all-targets --features process-test
cargo check --no-default-features --features tui --all-targets
cargo test --features process-test --lib --bins
cargo clippy --all-targets --features process-test -- -D warnings
```

The Docker-based multi-process P2P/NAT integration test has additional image build and runtime steps; see [`.github/workflows/ci.yml`](.github/workflows/ci.yml) for the exact CI workflow. For the overnight local swarm load test, see [Large-swarm stress testing](docs/large-swarm-stress.md).

## License

TheMatrix is distributed under [The Unlicense](LICENSE).
