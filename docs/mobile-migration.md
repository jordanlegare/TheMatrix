# TheMatrix 2.0 migration tracker

## AI-CORE host SDK coverage

The [terminal Codex launcher](../AI-CORE/CODEX.md#launch-from-a-terminal)
is a host-only convenience. Linux checks passed with
`python3 AI-CORE/test_launch.py` (isolated terminal and fake Codex),
`cargo build --locked --release -p ai-core --bin AI-CORE` and
`target/release/AI-CORE start 2a --search steel --dry-run`. A real
queued thread and live model handoff remain unverified. No mobile gate changed.

The [procurement screen](../AI-CORE/TENDERS.md) runs in the host console only.
On Linux, `python3 AI-CORE/test_tenders.py` and `python3 AI-CORE/test_live_cooperation.py`
passed with offline fixtures and a simulated guided session. CanadaBuys download
and screening were checked separately. The international expansion in [PR 232](https://github.com/jordanlegare/TheMatrix/pull/232) passed `python3 AI-CORE/test_markets.py` and a read-only four-feed construction scan on Linux. Live tender handoff and mobile operation
remain unverified. No mobile gate or protocol changed.

[CSV room setup](../AI-CORE/CHATGPT.md#create-a-room-from-a-csv) uses the existing supervised room flow. `python3 scripts/test-ai-core-users.py` passed offline against a mock connector for role order, peer selection, optional headers, offline validation and rejection of invalid records before launch. Live CSV setup remains unverified.

[AI-CORE](../AI-CORE/README.md) adds an optional Rust HTTP host for Engine v2 and Network v1. Its discovery test compares the public SDK methods and Matrix actions with the HTTP tool list. Run `bash scripts/build-ai-core.sh test` for the host checks. A local Linux release build and authenticated manual creation, unlock, status and shutdown on port 4001 passed. The development sandbox denied the IPv4 libp2p listener, so running-worker tests require a network-capable host. Live homeserver and cross-device checks remain open. No mobile milestone or wire contract changes.

The [agent integration guide](../AI-CORE/README.md#connect-an-mcp-client) covers the optional MCP and OpenAPI interfaces. A local Linux release in manual mode passed external MCP client 1.29.0 checks over Streamable HTTP and stdio with protocol 2025-11-25. The client listed 50 tools for the operator and one for a restricted agent, fetched the first-check prompt and called tools. The OpenAPI 3.1.1 document and all 50 call examples validated. SSE, WebSocket snapshots, job isolation and audit redaction were exercised on loopback. No live Matrix delivery or mobile interoperability claim follows from these checks.

The [Codex workflow](../AI-CORE/CODEX.md) was tested locally with two simultaneous MCP clients in control-only mode. They discovered 50 admin tools and 28 peer tools, read both engine states and confirmed peer shutdown was denied. The bindings workflow checks offline worker startup separately. Live homeserver access remains untested.

The [ChatGPT connector](../AI-CORE/CHATGPT.md) adds named pairs and a Rust-only loopback listener option without changing the foreign ABI. The local SDK check started both workers and denied peer shutdown. An independent MCP client exercised discovery, status, duplicate starts and declined approval. Live connector execution and ChatGPT tunnel registration remain unverified.

The [connector supervisor](../AI-CORE/CHATGPT.md#create-a-new-room-with-a-supervisor) uses the existing AI-CORE calls to create a room, invite and join both users, verify the roster and leave. Simulated API tests exercised the sequence, failed sign-in identity checks, unmatched invitations, unexpected members and unconfirmed departure. Live three-account provisioning remains unverified.

## Cross-client telemetry parity

The two Qt-native telemetry reads are now typed UniFFI calls: connected peers and remote recipient progress. Android presents independently paginated live peers and recipient reports; TUI lists connected and blocked peers even without a room announcement and distinguishes reported from verified completion. The existing Engine v2 / Network v1 contract is extended additively (33 public calls); wire protocols and transfer formats are unchanged. Rust pagination regression, generated Python, Kotlin and Swift smoke checks, stress-core and export contract coverage are updated. Source changes only; CI, native device builds and real Qt/Android/TUI interoperability remain pending verification. Merge after the Qt desktop parent PR.


## Desktop · Qt 6 / C++20

Qt displays filenames from native local transfer snapshots and lists room offers under Swarm → Seeded files. SDK source coverage passed. The new Rust pagination and offscreen Qt filename checks await a build with Rust and Qt 6. Mobile records and milestone status are unchanged.

An additional [Qt desktop frontend](desktop-qt.md) uses the production C++ SDK with all 31 existing production calls and 18 Matrix variants referenced; additive connected-peer and recipient-progress reads fill two Iced parity gaps. Linux test commands: `bash scripts/test-c-sdk.sh` and `bash scripts/test-qt-desktop.sh`. The source implementation and CI steps are committed; local Qt/Cargo compilation, Debian 13 installation, visual review, online Qt/Iced interoperability, desktop-profile parity and resource benchmarks are not yet verified. Iced remains supported and mobile acceptance gates are unchanged.

## M3 · Native C/C++ SDK

The [native SDK](C_sdk.md) exposes the 31 production UniFFI-exported Rust methods through a separate C ABI and C++17 RAII header. Linux host check: `bash scripts/test-c-sdk.sh` (C and C++ compilation/link, symbols, disposable engine lifecycle and typed rejections). Local Cargo and repository checkout were unavailable to the implementing agent; host CI verification is pending. Successful online C/C++ interoperability, non-Linux packaging and device acceptance gates remain open.

## M3 · Embedding reference

The [UniFFI guide](uniffi.md) covers production and developer hooks. On Linux against base `0a0bcc6`, `python3 scripts/mobile/test_exports.py` passed five tests. Python snippets compiled and both CPython hosts linked. Cargo was unavailable locally. Running the examples against regenerated bindings and compiling the direct header probes remain outstanding. Native device gates are unchanged.

## M7 · Soak memory audit

The [memory audit](stress-diagnostics.md#memory-audit) covers transfer ownership, worker teardown, SDK request expiry, relay request age and workload accounting. The launchers can sample live Rust allocation bytes and record completed versus scheduled cycles. The local Linux checks passed 14 simulator tests on Node 24 and the mocked stress-core launcher sequence. Rust and SDK verification runs in the PR workflows. Full TCP and QUIC comparisons at constant workload, retained allocation profiles and a measured steady-state budget remain outstanding. M7 stays open.

## M7 · Local capacity planning

The simulator now separates virtual directory tiers, live worker settings and projected host limits. Script presets cover both runners and both transports. Linux with Node.js 24 passed all 13 tests in `node --test tools/swarm-simulator/simulator.test.mjs`. Browser checks confirmed the TCP swarm and QUIC SDK commands. The local CSV inspector reports process RSS growth from sample 5, window minima and workload counters separately from model outputs. M7 remains open pending full transport traces, heap evidence for sustained growth and calibrated host costs.

The [swarm simulator](../tools/swarm-simulator/README.md) separates single-node and whole-host estimates from the live workload. Linux with Node.js 24 passed `node --test tools/swarm-simulator/simulator.test.mjs` (8 tests). Browser checks covered peer navigation, 60,000 virtual peers, command generation, the 80% stop, stats export and review. Loopback service used the 8080 fallback because port 80 was restricted. These are simulator checks only. M7 still requires measured TCP and QUIC runs, resource calibration and recovery evidence.

## M7 · Signed route publication and mobile admission

Branch `fix/signed-discovery-admission` from `035a95adb0b9`. Desktop and TUI wait for a route. The mobile Rust worker, Android and Swift via UniFFI use [signed admission](matrix-peer-discovery.md#route-publication-and-mobile-admission) to exchange keys without a route. Rebuild matching SDK artifacts before testing. The old receiver accepts normal routes and withdrawals but ignores admissions until upgraded.

On Linux x86_64 with Rust 1.96.0, `cargo test --locked --no-default-features --features stress-core --lib discovery` passed 23 tests at `52a93e9`. [PR #197](https://github.com/jordanlegare/TheMatrix/pull/197) adds the route-count method to the required SDK export list after the initial host binding check rejected it. All five `python3 -B -m unittest scripts/mobile/test_exports.py` checks passed locally. See the PR for the generated binding and stress-core ABI results. [Mixed-room and device acceptance](mobile-sdk-local.md#mobile-discovery-diagnostics) remains open, including loss and recovery, older clients, native binding tests and orderly withdrawal. No mobile target builds on GitHub Actions.

## M7 shared engine inventory recovery — validation in progress

Local Linux tests passed for request deduplication across terminal events,
surviving connections, replacement dial penalties, blocked cached peers,
forced TCP and QUIC relay recovery and the 60-second suppressed-pull case.
The inventory filter passed 32 tests with swarm-stress and ignored cases enabled.
See [stress diagnostics](stress-diagnostics.md). The 256-node TCP and QUIC
soaks, SDK parity and mixed-device acceptance remain open.

## M5 Android network parity

Android device workers now run asynchronous public IPv4 discovery and TCP/UDP UPnP mapping. They use desktop Kademlia promotion triggers. Rust regression tests cover platform isolation, address filtering and signed direct routes alongside relay circuits. Physical IGD, AutoNAT, network changes and Android builds remain unverified here because the Android toolchain and device are unavailable. See [local checks](mobile-sdk-local.md).

## M5 Android listening port

The start screen and Network settings share one persistent P2P port preference, defaulting to 4001. Each engine takes the saved value at construction through the existing UniFFI port argument. Active listeners stay on their original port until reconnect. Unit tests cover input bounds. The Android network test changes the port during a session, checks the next TCP listener on loopback and resets the preference. Run `bash scripts/mobile/validate-android-app.sh` on a provisioned Android host. Verify Matrix and biometric reconnect, QUIC reachability and occupied-port handling on device. Native gates remain open without the local Android SDK.

## M5 Android release compilation follow-up

The biometric lock persistence helper now has a distinct JVM name from the generated setter for `required`. The release launcher captures Gradle output in `target/mobile/assemble-release.*.log` and repeats Kotlin error locations after the stack trace on failure. Run `bash scripts/mobile/build-android.sh --build-only` on a provisioned host to verify release and debug compilation. Native verification remains open because this environment lacks the Android SDK.

## M5 biometric unlock and reconnect

Android now gates profile access on the foreground biometric prompt when enabled. Successful connection metadata is separate from login drafts. The additive UniFFI RestoreRoom action verifies existing encrypted membership without joining. The existing Keystore envelope remains compatible. Local script tests passed (40). The Android build stopped at missing ANDROID_HOME. Native compilation, biometric device checks and live Matrix restoration remain open. See [device checks](mobile-sdk-local.md#android-biometric-unlock).

## M5 explicit Android room exit

Android’s confirmed Quit and leave room action performs a membership leave and, for the sole joined creator, an account-scoped forget. It never walks the timeline. Test a private encrypted room with a long history and two accounts. Verify that the owner leaving first preserves the second account’s membership, a non-owner never requests forget, and the final creator leaving alone requests forget after leave. Check that the quit path makes no messages or redaction calls, a membership timeout still allows leave, and ordinary backgrounding preserves membership. Live homeserver and device checks remain open.

## M5 Android relay controls and launch screen

Settings → Network now controls Circuit Relay v2 on the running mobile worker. A fresh worker defaults to off. The app shows digital rain while loading preferences and starting the network. The existing foreground shutdown policy still applies.

Local checks passed for the 40 mobile script tests and whitespace. Host binding tests cover live role changes, stable identity and reset after suspension. Android session and device tests cover offline control and restart. Native acceptance remains open because this environment lacks Cargo and the Android SDK. Run `bash scripts/mobile/validate-android-app.sh` locally. On a reachable Android device verify a second authorized peer sees signed capacity appear and disappear, can reserve only while enabled, and keeps ordinary file access. Check cold launch, reduced motion and disconnect during startup.

M5 launcher artwork: the maintainer-approved Android icon is bundled in the main app resources for both build variants, with a manifest/adaptive drawable regression test. See [Android launcher artwork](android-launcher-icon.md) for local resource compilation and device acceptance. Native verification remains open.

## M0 — baseline and architecture (design review pending)

Baseline: [main at 95f6ccc](https://github.com/jordanlegare/TheMatrix/commit/95f6ccc13af1c29abc9d44fa565868a7ce8333d6), package 1.1.2. The latest merged release was [PR 147](https://github.com/jordanlegare/TheMatrix/pull/147). No implementation PR was open at initial inspection. This milestone centralizes the existing local data path used by Iced, Ratatui, terminal logging and the offline service. Choosing a different root would strand identities, sessions and provider snapshots. The resolver tests cover the OS root, the lowercase directory name and the temporary-directory fallback.

### Parity checklist for extraction

Each row is an existing workflow that a shared engine must preserve. The symbols identify where to begin following an operation from presentation to the production worker.

| Workflow | Current entry and owner | Observable contract |
| --- | --- | --- |
| Launch and authentication | `main.rs` dispatches Iced or Ratatui. `app::update` and `TuiApp` drive `MatrixController::connect` | Restore the Matrix session and crypto store or authenticate. Retain CLI help, feature errors and mutually exclusive modes. |
| Room and chat | `matrix.rs` create/join encrypted room, room snapshot, authorize/invite, send chat and leave with notice | Apply authoritative membership, local authorization and block decisions to the attached DHT. Preserve encrypted discovery and withdrawal. |
| Share and receive | Frontends select files and offers. `MatrixController::share_file_p2p`, `dht.rs`, `transfer.rs`, `crypto.rs`, `pqc.rs` own the data path | Keep v2/v3 readers and v4 device envelopes, authenticated 24 KiB chunks and final integrity checks. Matrix fallback remains bounded and recipient-scoped for v4. |
| Transfer lifecycle | Frontends track progress, retries and seeding. `DhtHandle` handles provider discovery, download cancellation and stop-seeding. `resume_store.rs`, `download_store.rs`, `provider_store.rs` persist results | Preserve committed verified chunks, collision-safe export and reseeding. Continue on a working authorized provider connection between batches, including beyond the first 96 KiB. |
| Torrent intake | Both frontends invoke `TorrentManager` in `torrent.rs` | Preserve desktop intake and explicit sharing decisions. Separate optional mobile intake in a later dependency audit. |
| Relays, discovery and blocks | `discovery.rs`, `peer_manager.rs`, `dht.rs`, `relay_directory.rs` and the network settings UI | Direct-first by default. Relay-only permits direct upstream reservation connections. Advertise accepted routes, honor withdrawals and local blocks, retain authenticated directory exchange over Yamux. |
| Offline transitions and service | `MatrixController::pause_for_offline` and `attach_dht`; headless `run_offline_service` calls `dht::start_offline` | Retain the live swarm across Matrix detach, cached trust while offline, authoritative refresh on reattach, and worker shutdown on Ctrl+C. |
| Diagnostics and load | `run_process_test_worker`, `tests/p2p_process.rs` and feature-gated `stress::run` | Keep production worker entry points, request/connection IDs, bounded counters and the vendored request-response handler instrumentation. |

### Storage, protocol and build inventory

- `config.rs` resolves executable-adjacent TOML, installs an `AppConfig` in a process-wide `OnceLock` and maintains an atomic relay-only override. The logging subscriber is also process-wide. DHT verification slots and the discovery-sequence lock currently span workers. Consider cross-engine coordination before moving these into instance state.
- Under the OS local-data root, `matrix-store`, `matrix-session.json`, authorization preferences, libp2p and PQC private identities, discovery sequence, peer directory, directory tombstones, encrypted snapshots, provider catalogue and pending seed/fallback journals must survive upgrades. The pending seed journal can contain unwrapped secrets. Keep ownership, permissions and atomic replacement behavior. User downloads follow OS Downloads, then home/Downloads, then data-dir/Downloads, each with the TheMatrix subdirectory. Resume v2 stores a compact verified-chunk bitmap and reads v1 records.
- Preserve signed `THEMATRIX_DISCOVERY/1` and legacy bootstrap readers, Identify `/thematrix/1.0.0`, file-transfer protocols 2/3/4, and existing inventory, progress and relay-directory negotiation. TCP/Noise/Yamux, QUIC, Kademlia, AutoNAT, DCUtR and Circuit Relay v2 share the production swarm. See [discovery](matrix-peer-discovery.md) and [resilience](network-resilience.md) for admission and routing contracts.
- Cargo currently builds one binary (edition 2024, Rust 1.96 minimum). Default features select Iced/rfd and Ratatui/crossterm. TUI-only excludes desktop. Process workers and the stress runner are opt-in. Disabling GUI features still retains matrix-sdk E2EE and bundled SQLite, vendored OpenSSL, Tokio, libp2p, igd-next and librqbit. Native C toolchains and desktop windowing/file-picker dependencies need separate target checks before M3.

### Proposed architecture decisions for review

| Decision | Reason and consequence | Verification before adoption |
| --- | --- | --- |
| M1: introduce a library facade in the existing package, then split workspace crates incrementally | Both frontends already share protocol modules but own controller lifetimes and transfer state separately. Preserve the binary and CLI while moving one workflow at a time. | Build each feature set, run process/NAT and stress regressions and inspect the headless dependency tree. |
| M1/M2: one engine owns a bounded runtime, worker cancellation and joined shutdown | Phone processes can die without a final callback. Treat durable checkpoints as the restore boundary. Expose immutable snapshots and bounded event streams with resync after lag. | Exercise repeated start/stop, lag, abrupt restart and membership changes. |
| M3: typed, versioned UniFFI surface, subject to a target-build proof | Swift and Kotlin can use the same commands and opaque handles. Keep keys, mutable protocol handles and file contents on the Rust side. | Verify generated bindings, error mapping, cancellation and disposal on simulator and emulator. |
| M2/M4: explicit mobile, full-node and infrastructure roles | Existing offline-server default serves desktop operators. A mobile profile needs relay-server opt-out by default, policy-aware resource limits and restoration after handoff. | Measure active transfers and reservation recovery under network/power changes before setting mobile budgets. |
| M2: inject platform paths and a secret-wrapping adapter | Preserve desktop TOML and existing identities. Mobile platforms provide sandbox paths and Keychain/Keystore wrapping. Implement migration, deletion and backup semantics before enabling mobile storage. | Test upgrade and interrupted replacement, revoked access, storage exhaustion and identity continuity. |

### Verification and next gate

[Baseline Rust CI on Ubuntu](https://github.com/jordanlegare/TheMatrix/actions/runs/48865922041) passed all steps on the baseline SHA, including the Docker process/NAT run. Reproduce using [.github/workflows/ci.yml](../.github/workflows/ci.yml), including both Docker image builds and the two image environment variables before the integration test.

```sh
rustfmt --edition 2024 --check src/atomic_file.rs src/matrix_fragments.rs
cargo check --locked --all-targets --features process-test
cargo check --locked --no-default-features --features tui --all-targets
cargo check --locked --no-default-features --features swarm-stress --all-targets
cargo test --locked --no-default-features --features swarm-stress --bin thematrix stress::tests
cargo test --locked --features process-test --bins
cargo clippy --locked --all-targets --features process-test -- -D warnings
```

The path regressions run in the binary unit suite. To isolate them, run `cargo test --locked --features process-test --bin thematrix paths::tests`. The editing environment has no Cargo or rustc. Windows atomic-replacement verification belongs to the release workflow. The eight-hour TCP/QUIC soaks, a dedicated 600 MB transfer and physical mobile runs are separate evidence; see [stress coverage](large-swarm-stress.md) and [diagnostics](stress-diagnostics.md).

[PR #148](https://github.com/jordanlegare/TheMatrix/pull/148) implementation commit `a08c772` passed [Ubuntu Rust CI](https://github.com/jordanlegare/TheMatrix/actions/runs/48871479144), including the binary unit suite, focused stress tests, Docker process/NAT integration and Clippy.

## Maintainer roadmap decision

M0–M4 are administratively completed per the maintainer's explicit direction; M5 (Native Android) is the next roadmap milestone. This status does not certify unverified implementation or acceptance evidence. The stacked migration PRs [#149](https://github.com/jordanlegare/TheMatrix/pull/149) through [#153](https://github.com/jordanlegare/TheMatrix/pull/153) were merged into intermediate feature branches, not collectively into main. Integrate the implementation stack before relying on its APIs. The M1 online orchestration and M2 platform/lifecycle gaps, local Android/iOS native validation (M3), and physical-device transfer/handoff and resource verification (M4) remain outstanding wherever evidence is absent. Preserve all production safety and release gates. Mobile SDK compilation and native tests remain developer-local, not GitHub Actions. No new test result is asserted by this documentation change.

## M1 — shared Rust engine (in progress)

The package now exposes a Rust library and retains the existing CLI binary. The first public workflow is the cached offline service. Iced, TUI and headless startup select the same production port, data directory and offline relay policy. The process-test worker uses that startup path with an explicit downloads directory. The stress feature retains its loopback worker configuration and runs against the same library modules. Both frontends use one session shutdown routine. It stops torrent intake, gives the P2P worker time to withdraw and then attempts Matrix cleanup even after a timeout. Matrix sessions, online transfer orchestration and UI state still have frontend-specific ownership.

`OfflineEngine::start` requires a live Tokio runtime and a data directory owned by the caller. Supply a dedicated directory per active identity. Startup returns after identity and cached-room initialization; listener binding happens asynchronously. The snapshot reports local identity, cached room and relay configuration. The bootstrap-address subscription retains one latest value. Dropping the engine requests shutdown; await `shutdown()` before reusing its data root, port or destroying the runtime. Start and shutdown errors preserve their underlying causes. Global desktop configuration and runtime injection are still transitional.

| Gate | Coverage on this branch |
| --- | --- |
| Headless build | `cargo check --locked --no-default-features --lib`; CI inspects the normal dependency tree for Iced, rfd, Ratatui and crossterm. |
| Start/stop and persistence | `cargo test --locked --features process-test --test offline_engine` exercises a rejected startup and two real worker lifetimes with one identity and port, observing subscription closure after owner drop and after explicit shutdown. |
| Existing tests after the target move | CI selects `--lib --bins` for unit tests and `--lib stress::tests` for focused stress tests. Developer stress scripts and release atomic-file tests also select the library. Docker process/NAT tests still launch the binary. |


[PR #149](https://github.com/jordanlegare/TheMatrix/pull/149) implementation `99c118d` passed headless and frontend checks, offline lifecycle tests, focused swarm tests and all 11 Docker/process integration cases in [Rust CI](https://github.com/jordanlegare/TheMatrix/actions/runs/48873037446). Clippy flagged a leftover Iced import; the follow-up removes it.

Next M1 work: extract Matrix attach/detach and transfer command ownership from both frontends, then verify bounded subscriptions and cancellation across those transitions. Mobile role profiles, FFI and device acceptance remain later gates.

## M2 — platform storage and offline lifecycle (in progress)

The library now accepts explicit private-state and verified-download roots through `StoragePaths`. Matrix session startup receives the resolved paths from its caller. Desktop and terminal callers keep their existing OS directories. The offline engine accepts the same path pair through `OfflineOptions::with_paths`.

Only an absent saved Matrix session permits fresh login. Malformed credentials and read failures surface as restore errors. First login writes the existing JSON format to a private temporary file, syncs its contents, publishes it without replacing an existing session and syncs the parent directory on Unix. A competing install leaves the winner intact. Existing credentials stay in their original location.

`OfflineLifecycle` serializes foreground resume and suspend using exclusive access. Repeated signals reuse the current worker or remain suspended. Cancellation during shutdown retains the outstanding join so a following resume waits for cleanup. Startup restores the existing durable network identity and provider state through the production worker. This API requires the host to keep the runtime alive through shutdown.

Regression locations: `session_restore_tests`, `atomic_file::create_tests`, and the public `offline_engine` integration suite. Remaining M2 gates include platform-backed secret wrapping, role and network/power policy, storage exhaustion and physical process-kill recovery. M1 review and its remaining Matrix/transfer ownership work are tracked independently.

## M3 — Rust core and SDK audit

[PR #156](https://github.com/jordanlegare/TheMatrix/pull/156) targets main at `27b1be7`. The [integration commit](https://github.com/jordanlegare/TheMatrix/commit/bb25915eb97bbb2a904c72411025b5b2eed2dbb5) carries #149–#153 and #155 and preserves the #154 roadmap. [Core revision f68effc](https://github.com/jordanlegare/TheMatrix/commit/f68effc9a0d359f63eb944cdbd9ae3cb8506fd54) introduces the [v2 contract](mobile-sdk-local.md#sdk-lifecycle-contract-v2). This supersedes the historical v1 notes below. No application version, wire, manifest or credential format change.

| Audit finding | Implementation and check |
| --- | --- |
| Startup could return before required sockets bound | Shared engine waits for initialization. The public offline integration test occupies TCP and UDP in turn, then retries with the same identity. |
| Desktop network policy leaked into the mobile role | Android now opts into UPnP, public-IP lookup and Kademlia promotion. iOS and isolated mobile workers retain client policy. Relay client and transfer code stay shared. Physical network validation remains open. |
| Duplicate handles, silent worker death and overloaded lifecycle queue | Storage locks, bounded runtimes and cancellable status waits, terminal failure reporting and separate shutdown signal. Generated Python smoke exercises real binding failures, observer saturation, retries and concurrent close. |
| SDK release archive and target graphs lacked direct checks | Standalone release AAR consumer, generated declaration checks, device/simulator XCFramework metadata verification and artifact checksums. Native tests remain local. |

Linux x86-64 checks passed for `git diff --check`, `bash -n` on each mobile script and `python3 scripts/mobile/test_exports.py` (three tests). Temporary XCFramework metadata fixtures accepted the expected layout and rejected duplicate variants and a missing module map. See [head-specific CI evidence](https://github.com/jordanlegare/TheMatrix/pull/156/checks) for the Rust suites, host binding smoke and desktop builds. This environment lacks local Cargo, Gradle and native SDKs.

`bash scripts/mobile/validate-local.sh android` stopped at `ANDROID_HOME: Set ANDROID_HOME to the local Android SDK`. The iOS command stopped at `iOS validation requires an Apple-silicon Mac with Xcode.` Next run both [local procedures](mobile-sdk-local.md), record commit, tools, tests and hashes, then verify physical handoff and process recovery. Native acceptance is outstanding irrespective of administrative completion.

### M3 build dependencies

Both existing frontends select torrent intake. The no-default-features engine, process worker and stress build omit librqbit and its torrent stack. Cargo.lock remains shared so desktop and TUI resolve their existing pinned packages. Run `python3 scripts/check-engine-dependencies.py` from the repository root to check the Linux normal/build dependency graph across the SDK, headless, desktop-only and TUI-only feature sets. The local scripts repeat the SDK check with each Rust target. CI also compiles those production modules through its existing feature builds.

| Dependency | Cross-build consideration |
| --- | --- |
| matrix-sdk, Matrix crypto, SQLite | E2EE and the bundled SQLite C build remain required. Verify storage, linking and session restore per target. |
| libp2p, request-response patch, igd-next | Keep TCP/QUIC, Noise, Yamux, relay and Kademlia. Audit UPnP capability and interface discovery on devices independently of the wire protocol. |
| Tokio | The offline host supplies a runtime. CLI signal handling remains a platform integration point for target builds. |
| Vendored OpenSSL | Native code needs a working cross compiler and target linker. A host dependency graph provides no target-link evidence. |
| librqbit, rfd, Iced and Ratatui | Frontend builds retain intake. The headless engine excludes these packages. |

The dependency audit is independent of the outstanding M1/M2 lifecycle gates. Next M3 acceptance work is to prove the UniFFI toolchain and perform target builds, packaging and native emulator/simulator binding calls. No SDK artifact or device validation is recorded here.

### Historical M3 binding proof (v1)

The private workspace member `thematrix-ffi` depends on the headless engine. The original package remains the default workspace member. UniFFI 0.33.0 generates Swift and Kotlin interfaces from the same contract as the host smoke binding. Version 1 exposes an opaque offline Engine, async resume/suspend/shutdown, a local status snapshot and typed errors. The host provides absolute private-state and download paths and a port. Relay serving starts disabled. The current mobile API supports explicit opt-in during a running session.

Each live handle owns one runtime with two async worker threads and up to four blocking threads. A queue of eight serializes commands and reports Busy when full. After acceptance a command runs to completion if its caller cancels the wait. A later suspend or resume reconciles state. Shutdown rejects subsequent requests and acknowledges after shutdown and runtime disposal. Dropping the last native reference also initiates cleanup. Await shutdown before disposing the handle or reusing the port and storage. The API carries local peer identity and configured relay status; raw credentials, key material and file buffers remain inside Rust.

[Host binding workflow](../.github/workflows/ffi.yml) builds the native library, generates Swift/Kotlin/Python source, and exercises the generated Python interface through a real offline restart and typed error paths. Host evidence is recorded separately from Android emulator and iOS simulator calls. Cross-linking, SDK packaging and device interoperability remain open.

Local Linux x86-64 evidence: Rust 1.100.1 built a UniFFI 0.33.0 scaffolding probe. `cargo check -p thematrix-ffi --lib` then passed against the actual headless engine. The headless build reported 58 warnings, including transfer and UI-facing functions unused in this feature set.

### M3 target builds and SDK smoke tests — local developer acceptance

Per maintainer direction, Android and iOS cross-compilation, SDK packaging, native emulator/simulator tests and mobile artifact creation are local-only. GitHub Actions retains the host Rust and UniFFI regression tests; mobile toolchains and mobile artifacts are not installed, compiled or uploaded by CI. This policy also applies to future mobile milestones. See [local mobile SDK installation and validation](mobile-sdk-local.md) for prerequisites and commands.

| Gate | Current evidence / next action |
| --- | --- |
| Host Rust and UniFFI bindings | Existing CI evidence below; verify new host-only PR checks. |
| Android arm64/x86-64, NDK 28.2.13676358/API 26, Gradle 8.10.2 | Run `bash scripts/mobile/validate-local.sh android` on a Linux x86-64 developer machine with Android SDK 35 and an emulator. Local results pending. |
| Android AAR architecture, API symbols and instrumentation | Mandatory in the local script; artifact copied to a validated output directory only after tests pass. Local results pending. |
| iOS arm64 device and simulator, Xcode 16.4 | Run `bash scripts/mobile/validate-local.sh ios` on an Apple-silicon Mac with a selected iOS simulator. Local results pending. |
| iOS XCFramework architecture, API symbols and XCTest | Mandatory in the local script; archive created only after tests pass. Local results pending. |

The Android and iOS tests exercise the generated API against the actual offline engine, including suspension, persisted peer identity restoration and shutdown. No tests or architecture checks are waived. M3 native acceptance remains pending until both local native smoke tests have evidence; a green host CI run is not mobile acceptance. Physical-device handoff and mixed-peer transfer evidence belong to M4; native applications and distribution remain later milestones.

#### PR #153 CI evidence and corrections

[Engine bindings run 48875727534](https://github.com/jordanlegare/TheMatrix/actions/runs/48875727534) on `068f6cf`: host bindings and both iOS Rust target builds passed. Both Android target jobs failed before Cargo with `sdkmanager: command not found` (exit 127); Android smoke was skipped. iOS packaging failed with `lipo: unknown architecture specification flag` because the archive path followed the architecture list; simulator tests were skipped. Rust CI passed separately in [run 48875727538](https://github.com/jordanlegare/TheMatrix/actions/runs/48875727538).

Follow-ups `f173a6b` and `bb99926` attempted Android SDK provisioning and corrected iOS archive verification. [Subsequent Engine bindings run](https://github.com/jordanlegare/TheMatrix/actions/runs/48881136149) remained red; [Rust CI](https://github.com/jordanlegare/TheMatrix/actions/runs/48881136162) passed. The maintainer subsequently moved all native mobile validation to local machines, not a waiver of native acceptance. Record the exact local commit, tool versions, commands, outputs and artifact checksums before closing M3.

## M5 — native Android (partial)

[PR #155](https://github.com/jordanlegare/TheMatrix/pull/155) follows the maintainer sequencing decision in [#154](https://github.com/jordanlegare/TheMatrix/pull/154). It builds on [#153](https://github.com/jordanlegare/TheMatrix/pull/153) at `ae8288a`. Main at `57a3df4` contains M0 only. Integrate the SDK stack before relying on this app on main. Earlier evidence gaps remain open, including local M3 and physical M4 validation.

[Implementation 40b6835](https://github.com/jordanlegare/TheMatrix/commit/40b68353fc35ecbfa1ef16c772910d02273ad595) adds a Compose launcher, explicit offline start/stop, private application paths, local diagnostics, serialized cleanup, session regressions and an emulator test against the Rust worker. UniFFI Kotlin output retains its package directories. No changes to Rust protocols, authorization, encryption, transfers or relay policy in this increment.

| Evidence | Result |
| --- | --- |
| Linux x86-64, `git diff --check` and `bash -n` for each mobile script | Passed. Temporary shell fixtures accepted nested Kotlin and dual-ABI archive entries, rejected a wrong package and missing x86-64 JNA. Source manifests parsed with backup disabled and INTERNET as the sole declared permission. |
| GitHub host checks | [Rust CI](https://github.com/jordanlegare/TheMatrix/actions/runs/48914662801) and [bindings](https://github.com/jordanlegare/TheMatrix/actions/runs/48914662806) started on the implementation commit. Consult the PR checks for the latest head. Neither job builds Android. |
| Linux, `bash scripts/mobile/validate-android-app.sh` | Stopped at `ANDROID_HOME: Set ANDROID_HOME to the local Android SDK`. No Gradle, adb or Rust tools available here. Kotlin tests, SDK, APK, emulator and physical-device gates unverified. |

Next run the [local Android procedure](mobile-sdk-local.md#android-foreground-app-m5-partial) and record results, including accessibility and process restart. Extend the shared API for secure login and device verification, rooms, messaging and transfers. Keystore wrapping, URI import/export, notifications, permitted transfer lifecycle, relay settings and end-to-end exchange with desktop and relay peers remain open.

### M5 Android swarm and transfer diagnostics — partial

[PR #163](https://github.com/jordanlegare/TheMatrix/pull/163) builds on main at `9819a67`. [Implementation ba3019a](https://github.com/jordanlegare/TheMatrix/commit/ba3019a683be1901a727e6b3bf5f43f7cd73e411) uses Network v1 for foreground counts, peer refresh, 64-entry pages and selected transfer status. One inspection runs at a time. The session cancels and joins it before shutdown. Rust retains authorization and completion decisions. No protocol, storage or relay changes.

| Platform and command | Evidence |
| --- | --- |
| Linux, `git diff --check main..HEAD` and `bash -n` for each `scripts/mobile/*.sh` | Passed on the implementation tree. [PR checks](https://github.com/jordanlegare/TheMatrix/pull/163/checks) cover Rust and host bindings only. |
| Linux, `bash scripts/mobile/validate-android-app.sh` | Blocked before build by missing ANDROID_HOME. No Android SDK, Gradle or Cargo available. SessionTest and NetworkTest changes remain unexecuted. |

Next run the [local Android checks](mobile-sdk-local.md#android-foreground-app-m5-partial), including the [inventory procedure](mobile-sdk-local.md#inspect-a-foreground-worker). Record APK hash, emulator and physical desktop/relay exchange, accessibility and lifecycle results. A fresh profile lacks trusted rooms. Secure sign-in, verification, room/chat UI, transfer actions, file access, protected secrets, relay controls and notifications remain open. M5 stays incomplete.

### M3 host stress coverage and M7 load evidence

[PR #157](https://github.com/jordanlegare/TheMatrix/pull/157) adds the [native stress-core runner](large-swarm-stress.md#stress-core-through-uniffi). [Host CI on 7f81ced](https://github.com/jordanlegare/TheMatrix/actions/runs/48943984462) passed the production binding smoke test and the opt-in UniFFI two-peer checks on TCP and QUIC with Rust core v1.1.2 and SDK API 2. Each verified one encrypted download, preserved the SDK participant's identity and recovered 1/1 links. The launcher also includes the shared focused regressions. The four opt-in socket tests, 256-worker overnight runs, mobile target acceptance and device evidence remain local validation gates. No release or mobile acceptance status changes.

### Network SDK contract under test in PR #157

Engine API v2 adds asynchronous `network()` after resume. Regenerate all language bindings together. Network API v1 supplies connection/role snapshots, inventory refresh, pages of up to 64 transfer IDs, seed metadata, digest/provider-checked download, incoming progress, peer state and block/unblock. A Network belongs to one worker generation. Discard it after suspension and reacquire after resume. Each handle admits eight concurrent async commands. Cancellation stops waiting and may leave an accepted command in flight, so consult snapshots before retrying. No keys, file capabilities, file paths or plaintext payloads cross this interface. Offline workers still require trusted room state.

The [failure guide](large-swarm-stress.md#locating-sdk-failures) describes independent SDK and core checks. [Host bindings at 3ca5343](https://github.com/jordanlegare/TheMatrix/actions/runs/48945267184) and [Rust CI](https://github.com/jordanlegare/TheMatrix/actions/runs/48945267160) passed. Six native regressions passed, four opt-in tests were ignored. TCP and QUIC verified inventory, wrong-digest rejection, encrypted download, receipt, stale-handle rejection, rejoin and block/unblock. Subsequent changes add provider lookup, cancellation, seeding, relay state and [per-sample SDK calls](large-swarm-stress.md#sdk-coverage-during-the-soak). Track the expanded checks separately on [PR #157](https://github.com/jordanlegare/TheMatrix/pull/157/checks). Local SDK regeneration, device tests and overnight evidence remain pending.

[Network soak smoke on 1e0fb9b](https://github.com/jordanlegare/TheMatrix/actions/runs/48946110687) passed seven tests and both short transport runs. Each logged one repeat download with matching receipt, successful seed removal on both peers and one SDK sample covering both workers. Four opt-in cases were excluded on that revision. The subsequent host workflow explicitly includes all bounded socket cases, including a 15 MiB in-flight cancellation and retry before Kademlia publication checks. The 256-worker profile assigns seven of eight downloads to mobile clients. Long runs remain local.

### M5 dependency — production SDK call coverage in [PR #163](https://github.com/jordanlegare/TheMatrix/pull/163)

The [22-call SDK contract](sdk.md#production-call-coverage) now includes Android and iOS Network smoke cases, generated Python ABI invocation checks and a stress-core Engine.network checkpoint. On Linux, `python3 scripts/mobile/test_exports.py` passed five tests and `python3 -m py_compile crates/thematrix-ffi/tests/bindings_smoke.py` passed. Source checks alone cannot verify native calls. [Host CI](https://github.com/jordanlegare/TheMatrix/pull/163/checks) runs the real binding and stress client. Android validation remains blocked by missing ANDROID_HOME and `bash scripts/mobile/validate-local.sh ios` requires an Apple-silicon Mac with Xcode. Run both locally and record results before native acceptance. M5 remains open.

### M5 Android transfer controls and routing — partial

[PR #164](https://github.com/jordanlegare/TheMatrix/pull/164) follows the merged [#163 host checks](https://github.com/jordanlegare/TheMatrix/pull/163/checks). [29f9fa9](https://github.com/jordanlegare/TheMatrix/commit/29f9fa9b8a0c483f5a6e6e1fd2a6760810c9b397) passed the [host binding and stress workflow](https://github.com/jordanlegare/TheMatrix/actions/runs/48973351521) for suspended-engine relay configuration. The next change adds blockedPeers, bringing the [SDK](sdk.md#production-call-coverage) to 24 production calls. See [current checks](https://github.com/jordanlegare/TheMatrix/pull/164/checks) for that revision.

| Capability | Implementation and remaining gate |
| --- | --- |
| Routing | Engine-specific relay-only before resume, direct-first by default. Verify signed circuits and relay control on physical devices. |
| Transfers and peer policy | Android discovery, selected provider download, retry, cancellation, seeding removal and block list. Requires existing room trust and a current offer. Pause, durable independent task listing and export remain open. |
| Handoff | Android foreground network observation and unmetered refresh. Adaptive Rust policy, metered budgets and verified handoff remain open. |
| Matrix and security | No new login path. Desktop session-file persistence cannot serve as the mobile secret adapter. Next implement protected storage and session ownership before sign-in, verification, rooms, invitations, chat and outbound sharing. |
| Background | Foreground shutdown retained. Notifications, permitted scheduled work and background transfer lifecycle remain open. |

Linux checks passed for `git diff --check` and `python3 scripts/mobile/test_exports.py` (five tests). `bash scripts/mobile/validate-android-app.sh` stopped at missing ANDROID_HOME. `bash scripts/mobile/validate-local.sh ios` requires an Apple-silicon Mac with Xcode. Run the [local procedure](mobile-sdk-local.md#android-routing-transfers-and-local-blocks), record Kotlin unit and Compose results, APK checksum, accessibility, emulator and physical-device desktop/relay exchange. No native acceptance claimed.

### M5 Android identity protection — partial

[PR #165](https://github.com/jordanlegare/TheMatrix/pull/165) follows merged #164. The [initial engine change](https://github.com/jordanlegare/TheMatrix/commit/a5e1016d1b52fad32321dee0fe387ea5940915bf) adds authenticated storage for the existing libp2p and hybrid identities. The Android adapter wraps the profile key in Keystore before networking. The first successful upgrade is one-way. Read the [migration and recovery instructions](mobile-sdk-local.md#android-identity-migration) before testing. Matrix session storage, login, verification, rooms, chat, file import/export, notifications and background execution remain open.

| Platform | Evidence and next action |
| --- | --- |
| Linux host | [Initial bindings run](https://github.com/jordanlegare/TheMatrix/actions/runs/48981846681) invoked all 25 production calls and passed 15 stress-core tests. The short checkpoint then rejected a malformed empty vector in the native runner. The follow-up uses UniFFI Lower for the negative test. [Head checks](https://github.com/jordanlegare/TheMatrix/pull/165/checks) cover migration, identity continuity, tamper rejection, host bindings, TCP/QUIC and desktop regression suites. |
| Local Linux | `git diff --check`, `bash -n` on each mobile script and `python3 scripts/mobile/test_exports.py` (five tests) passed. No local Cargo or Gradle. |
| Android | `bash scripts/mobile/validate-android-app.sh` stopped at missing ANDROID_HOME. Run the Keystore migration, key-loss, tamper and restart tests against the SDK and standalone AAR. Record the APK hash, accessibility, process-death recovery and physical desktop/relay exchange with pre-upgrade encrypted content. |
| iOS | `bash scripts/mobile/validate-local.sh ios` requires Apple silicon and Xcode. The disposable Swift test key exercises the new binding only. Production Keychain work remains M6. |

No native acceptance or full secure-storage parity is claimed.

### M5 Android local transfers — partial

[PR #168](https://github.com/jordanlegare/TheMatrix/pull/168) adds a Compose view over [two new UniFFI reads](https://github.com/jordanlegare/TheMatrix/commit/9ca1504b6697edac16466139d6dfb9020843fe8e). It shows retained incoming status and current seeds even after a remote offer disappears. Confirmed cancellation and stopping a seed use the existing Rust commands. Retry still requires a current authorized offer. Provider availability no longer hides Download. The bounded worker cache can lose history after eviction or restart. See the [SDK contract](sdk.md#manage-local-transfers).

| Platform | Evidence and remaining gates |
| --- | --- |
| Linux host | The [engine bindings run](https://github.com/jordanlegare/TheMatrix/actions/runs/48984899761) generated Kotlin, Swift and Python, invoked all 27 production calls through Python, passed 15 stress-core tests and both TCP and QUIC checks. The native runner compared local pages and individual rows against real source seeds and verified downloads. [PR checks](https://github.com/jordanlegare/TheMatrix/pull/168/checks) track the final bindings and Rust suites including the local paging regression. |
| Local Linux | Passed `git diff --check`, `bash -n` for each mobile script, `python3 scripts/mobile/test_exports.py` (5) and `python3 scripts/mobile/test_prerequisites.py` (6). Cargo and Gradle unavailable locally. |
| Android | `bash scripts/mobile/validate-android-app.sh` stopped at missing ANDROID_HOME. Run the Kotlin and Compose tests, record the debug APK hash and follow the [withdrawal, restart and accessibility checks](mobile-sdk-local.md#android-routing-transfers-and-local-blocks) on an emulator and physical device with desktop and relay. |
| iOS | `bash scripts/mobile/validate-local.sh ios` requires an Apple-silicon Mac and Xcode. Swift smoke coverage added, execution pending. |

M5 remains open. Matrix session protection, sign-in and verification, rooms and chat, file import/export and outbound sharing, notifications and user-initiated background transfers still require implementation and device evidence.

### M5 Android transfer filters and provider selection — partial

Following [merged #168](https://github.com/jordanlegare/TheMatrix/pull/168), the Android UI filters a single local page without extra network reads. Users can review a current offer from a failed transfer, browse advertised providers in groups of eight and see which peers appeared in discovery. Rust remains responsible for membership and transfer authorization. The existing 27-call SDK contract is unchanged. [PR #169 checks](https://github.com/jordanlegare/TheMatrix/pull/169/checks) for the [Android implementation](https://github.com/jordanlegare/TheMatrix/commit/c94cf094321764378ddd73978c9789bcacab787a) cover host regressions only.

On Linux, Python 3.12.16 passed all five export tests and six prerequisite tests. Bash 5.2.37 passed syntax checks on the mobile scripts. `git diff --check` passed. `bash scripts/mobile/validate-android-app.sh` stopped at missing ANDROID_HOME. Gradle and Kotlin compilation were unavailable. Run the [Android procedure](mobile-sdk-local.md#android-routing-transfers-and-local-blocks) with the new session and Compose tests, then record APK checksum, accessibility, lifecycle and emulator and physical-device results against desktop and relay. M5 remains open.

### M5 local Android APK build — partial

The [one-command launcher](mobile-sdk-local.md#build-and-run-the-debug-apk) runs the existing SDK and app gates before exporting and opening a debug APK. Linux checks passed for `python3 scripts/mobile/test_android_build.py` (five simulated launcher tests), `python3 scripts/mobile/test_prerequisites.py` (six tests), `python3 scripts/mobile/test_exports.py` (five tests), shell syntax and `git diff --check`. Running `bash scripts/mobile/build-android.sh` on this host stopped at the prerequisite audit. Android SDK, Gradle, Rust and KVM are unavailable here. Run on a configured Linux workstation and record the APK checksum, emulator tests, physical desktop/relay exchange, accessibility and lifecycle results before closing M5.

### M5 Android build/export separation — partial
The launcher now prepares the generated SDK and assembles the app from `apps/android` before contacting the emulator. `bash scripts/mobile/build-android.sh --build-only` exports a checked debug APK without a device; the default also installs and opens it on the selected disposable emulator. Full local SDK and app validation remains available via `bash scripts/mobile/validate-android-app.sh` and is required for M5 acceptance. The regression harness covers Gradle's working directory, actual assembly invocation, export before device access, and preserving previous exports on failed builds. Native APK assembly, emulator and physical-device tests remain unverified in this environment. M5 stays open.

### M5 Android JVM target alignment — partial
The maintainer reported `:engine:compileDebugKotlin` failing because Java targeted 1.8 and Kotlin targeted 17. The app, SDK and standalone AAR consumer now explicitly use Java/Kotlin JVM 17 and the JDK 17 toolchain, with Gradle target validation retained. The [local compile regression](mobile-sdk-local.md#java-and-kotlin-jvm-target) and full native validation remain to be executed on the developer workstation. No Android APK, emulator or physical-device acceptance is claimed; M5 remains open.

### M5 Android generated binding annotation dependency — partial
The maintainer's local build reached `:engine:compileDebugKotlin` after the JVM target fix. The reported run completed native SDK preparation and verified 111 generated declarations against the x86_64 export list, but Kotlin could not resolve `RequiresApi`. The SDK now declares AndroidX Annotation 1.9.1 as an API dependency and the standalone file-based AAR consumer declares it explicitly. The [local compile regression](mobile-sdk-local.md#java-and-kotlin-jvm-target) exercises the generated binding compilation; full validation additionally exercises the standalone AAR. Rebuild locally to verify this correction. Native APK and device acceptance remain open.

### M5 — Matrix-connected Android room workflow (implementation pending validation)

The maintainer reports the previous APK starts on the emulator. This increment adds an additive UniFFI Matrix command surface, protected Matrix session storage, authenticated room selection before worker startup, chat, member search/authorization/invitations and auto-download, reusing the existing MatrixController and signed room-membership bridge. Offline mode remains explicit. Disconnect/background shutdown keeps room membership. Added Rust envelope/URL tests, generated host and native rejection smoke coverage, and Android session lifecycle tests. No local Rust/Android/iOS build or live homeserver test has been executed for this change. M5 remains partial: record the local workflow results and mixed desktop/mobile E2EE and transfer evidence; account registration, cross-signing/device verification, outbound document import, full room administration and remaining desktop parity are open. Do not treat host checks as native acceptance.

### M5 — cross-client room controls and document exchange (partial)

PR #175 adds Android document selection, confirmation, private streaming import, encrypted P2P offers, verified copy export, named inventory pages, roster exchange, live routing, bootstrap entry, redacted diagnostic export and explicit Matrix-to-offline swarm handoff. Iced and TUI now offer known rooms, aliases, trust sorting and provider choice. TUI exposes relay-only policy separately from relay serving. No protocol version bump. Android startup removes orphaned imports after acquiring the profile lease.

Local host checks passed 30 mobile script tests. Added Rust confinement and desktop regressions, Android picker and stream tests, generated Python binding checks and both native SDK smoke call sites. [Mixed-client acceptance](mobile-sdk-local.md#cross-client-file-and-room-checks) and native builds remain open. Keep M5 partial pending these gates and the remaining differences listed there. No account registration or cross-signing claim.

### M5 — Android keyboard and action handling (partial)

The maintainer reported a successful build of #175 and inconsistent keyboard display on Matrix username. All nine Compose editors now use shared keyboard handling, focus navigation and IME actions. Added login navigation, invalid submission and system keyboard visibility regressions. The [keyboard checks](mobile-sdk-local.md#android-keyboard-checks) still require a local Android build and device run. No change to Rust, UniFFI or transfer protocols.

### M5 — Android Matrix startup and Keystore consent (partial)

Following #176, the maintainer reported a generic startup failure. The Android Matrix HTTP stack lacked the platform verifier’s JVM initialization and runtime dependency. The SDK now provides both, checks the JNI export and fails closed if initialization is missing. First-use app consent, stage-specific redacted errors and preserved retry fields replace the generic failure flow. Existing keys and encrypted sessions remain in place.

30 host mobile script tests passed. Native Gradle builds, Keystore instrumentation, live HTTPS sign-in and restore remain [local acceptance gates](mobile-sdk-local.md#android-keystore-consent-and-matrix-sign-in). The reported device failure has not been reproduced here.

### M5 — debug APK packaging recovery (partial)

The maintainer reported `:packageDebug` failing after 117 declarations were verified. The follow-up stack trace confirmed `java.lang.OutOfMemoryError: Java heap space`. The app now skips redundant Gradle stripping of Cargo's release library, sets a 4 GiB Gradle heap limit with two workers, records stack traces and retries eligible packaging failures once without incremental state. Export compares both Rust binaries with the staged inputs. All 35 mobile script tests passed, including simulated heap exhaustion, persistent and recoverable failures and stale native payloads. [Real APK validation](mobile-sdk-local.md#diagnose-debug-apk-packaging) remains open on the Android workstation.

### M5 — Android first profile publication (partial)

The Android SDK now moves the synced encrypted profile into place without a hard link. A prior failed install can reuse its Keystore alias. Missing keys, missing or malformed profile files and storage failures have separate guidance. [Emulator verification](mobile-sdk-local.md#android-first-profile-retry) of the new alias-only retry regression, in-place upgrade and live sign-in remains open.

### M5 — Chat, downloads and connected peers (partial)

Following #179, Android opens the room timeline with a bottom composer, task pages and persisted choices. Automatic offers can use a live signed sender or an exact inventory entry before Kademlia lookup. The shared worker rechecks the requester's connection before Matrix fallback sends. Android 10+ supports explicit verified export through MediaStore. All 35 host script tests passed. [Native Compose, download and two-device acceptance](mobile-sdk-local.md#chat-and-p2p-verification) remains open.

### M5 — Android system navigation (partial)

Replaces fixed parent Back navigation with bounded, saved route history and delegates root Back to Android. Native Home/Recents remain system-owned; configuration recreation no longer stops the application-owned session, and native engine exit observers use the IO dispatcher. Existing true-background shutdown and protected session storage remain unchanged. Added local Compose/UI Automator system-button regressions and [device checks](mobile-sdk-local.md#android-system-navigation-checks). Native compilation and emulator/physical-device evidence remain open; M5 is not complete.

### M5 — Signed physical-device APK build (partial)

The local Android launcher assembles and verifies a non-debuggable signed release APK before assembling the emulator debug APK. Local signing credentials remain outside the repository, are reused across builds, and are checked against the previous release certificate. Added offline launcher regression cases and a documented sideload workflow. Actual APK signing, native compilation, emulator or physical-device installation remain unverified; M5 remains open.

### M5 — Android release signing password EOF (partial)

The maintainer reported apksigner exhausting the single-line password file after successful PKCS12 creation. The launcher now supplies the store password only and lets apksigner reuse it for the key, with stdin closed. The offline signing fixture models sequential password-file reads and tests reuse after a failed first signing attempt. Existing signing identity, certificate verification and exports are preserved. Actual Android signing and device validation remain local acceptance gates.

### M5 — Android chat attachments (partial)

On `fix/android-remove-camera` (base `2ca4f55`), direct capture was removed after a reported crash. File keeps the document picker and encrypted confirmation for existing photos and files. Location still adds coordinates to the draft. First-run setup requests only foreground location access. Existing photos are untouched.

Manifest and menu source checks passed. Gradle is unavailable here. Run `gradle -p apps/android connectedDebugAndroidTest` locally. Verify the two menu items on clean install and upgrade, skip or deny location, send an existing photo via File, and check precise and approximate location drafts before sending.

### M5 — Android location links

Branch `feat/android-map-links` from `9373e0a`. The Android composer sends a standard HTTPS Google Maps search URL in an ordinary encrypted message. Existing coordinate-only messages also open from the timeline. File attachments keep their own actions. No Maps SDK, API key, new permissions or Rust changes are required.

Host verification with Kotlin 2.1.10 and JUnit 4.13.2 passed all seven ChatAttachmentsTest cases with a French Canadian locale. LocationLinks.kt and LocationMessage.kt compiled together using the Compose compiler, Compose UI 1.7.8, Material 3 1.3.1 and Android 15 android-all classes. This isolated check does not build the APK.

Gradle and device testing remain open. Run `gradle -p apps/android testDebugUnitTest connectedDebugAndroidTest` locally. In a disposable room test sent and received locations, older coordinate messages and approximate permission. Verify Cancel stays in chat, Maps and Browser use the same pin, and disabled Maps goes to the browser. Repeat with no default browser, with Maps disabled after the prompt appears and with no compatible browser.

### Desktop compatibility · chat selection

Branch `feat/desktop-chat-selection` from `69ba60c`. Read-only Iced selection is scoped to one message or shared filename and follows its row in the bounded timeline. The draft remains independently editable. No changes to Matrix events, mobile bindings or storage.

An isolated Linux Iced 0.14 harness using Rust 1.96.0 passed three history tests and a simulated drag and Ctrl+C against an in-memory clipboard. Run `cargo test --locked --features process-test --lib app::history` for the repository tests. Native clipboard and window-focus validation remain open. Check copying part of a wrapped message, pasting in the composer and another application, incoming messages, scrolling and room changes.

### Qt desktop direct routing and refresh correction

The Qt client explicitly selects the protected desktop worker instead of the Linux mobile profile. Desktop public-IP discovery, UPnP and Kademlia promotion are enabled; Android/iOS/stress defaults and wire formats are unchanged. The Qt refresh path now uses stable keyed models, independent scalar updates and bounded background polling. Ordinary disconnect/window close preserves the protected session and room membership; explicit QuitRoom withdraws membership. Failed shutdown is surfaced as unconfirmed and reconnect is gated until restart. Added real C++ TCP/QUIC-bootstrap direct/reconnect checks and offscreen model/draft/provider regression checks. Source and CI gates added; physical NAT/Matrix interoperability and local visual/runtime verification remain pending.

### Qt workspace usability pass

Reorganized the native Qt UI into a compact navigation shell, conversation-first room and optional participant panes, contextual room/participant dialogs, distinct offer/local/recipient transfer views, live swarm peer inspector and responsive settings cards. Kept the complete existing 34 UI command paths, 29 C++ string-returning SDK method references, native desktop constructor and 18 Matrix action variants. The smoke harness exercises named viewport/control bounds and persistent input/provider state at three window sizes. Source coverage confirmed; Qt compilation, rendered review and native interactive acceptance remain pending. No protocol, identity or SDK changes.

### Native Qt Windows release (replacement for reverted #208)

The standalone MXE experiment was reverted from main; this replacement uses precompiled Qt 6 MSVC on a native Windows GitHub Actions runner, dynamically links the production Rust C ABI DLL, deploys the required Qt/QML/MSVC libraries, and creates a compressed Inno Setup installer with per-user shortcuts. Windows Credential Manager protects the profile key; Linux Secret Service is unchanged. Debian can request an exact pushed commit and download its checksum-verified installer without local cross-compilation. Existing tag publishing includes the installer. Source integration and test gates are present; native build, staged/installed smoke, installer sizes, Windows credential restoration and real interoperability remain to be verified in CI/local use. No protocol or mobile SDK API changes.

#### Windows native SDK export verification follow-up

Native Windows job 152202509531 completed the optimized MSVC Rust engine build (21m18s), then stopped at the text-based `dumpbin` export check for `tm_c_sdk_version`. The replacement verifies every C header function through Windows native library symbol resolution and calls all three API version functions, retaining the raw export table in diagnostics. Compiled dependency caching is enabled even if a subsequent packaging check fails. C++ GUI compilation, staged/installed smoke, installer generation and Windows interoperability remain pending until CI demonstrates them.

#### Windows GUI smoke environment follow-up

Windows job 152226987642 completed the optimized Rust build (13m31s), verified all 38 native C ABI exports and three API versions, validated the ten panda icon frames, compiled the native resource and linked/deployed the Qt executable. The staged GUI smoke returned 1, but its uploaded stdout/stderr files were empty. Qt 6.8.3's Windows offscreen platform uses FreeType (defaulting to a Qt lib/fonts directory rather than Windows system fonts), and its Windows logging normally routes GUI messages to the debugger without a console. Both staged and installed smoke runs now explicitly use the host Windows Fonts directory, a temporary deterministic 2560x1440/96-DPI offscreen display, and forced stderr logging. Font availability and the existing icon/layout/QML checks must pass; both completion markers are required. No runtime font redistribution, production UI behavior change, or relaxation of acceptance checks. The original exact failing assertion remains unknown until a diagnostic run; installer generation and installed smoke remain pending.

### M3 SDK and core memory follow-up — validation pending

The 256-node QUIC swarm run grew by 121.26 MiB of tracked live allocations after hour one.
It exercised the Rust swarm directly. The exact allocation owners and SDK/device behavior remain unverified.

Network sessions now weakly reference their original worker generation. An in-flight call can
finish against that generation. After suspend, reacquire the network from the resumed engine.
Catalogue projection is limited to 64 rows and individual seed/provider lookups copy only matches.
A minute sweep removes obsolete recipient authorization and progress together, preserving
authorized peers across transport disconnects. Active recipient state still scales with authorized peers.

Run both `THEMATRIX_STRESS_HEAP=1 bash scripts/stress-60000.sh` and
`THEMATRIX_STRESS_HEAP=1 bash scripts/stress-core.sh` with matched TCP and QUIC parameters.
Join the new `[STRESS RETENTION]` run.log lines to live-soak.csv by sample.
Recipient and progress pairs are aggregate transfer/peer counts, progress capacity is map slots,
and runtime tasks cover the sampling runtime. These counters do not measure transport buffer bytes.
Compare post-warm-up growth and shutdown checkpoints, then verify retained old handles across
repeated suspend/resume on developer-owned mobile devices. No soak or device gate is closed by this change.

### M5 Android call interruption recovery — device verification pending

Foreground grants restart the Compose restoration effect even after a quick background/return.
After confirmed cleanup the user can explicitly resume an interrupted online session.
Known joined rooms use the account-bound RestoreRoom action. A rejected pre-selection restore
returns to the signed-in picker for manual refresh. Invitations, new joins, post-selection
failures and unconfirmed shutdown retain their separate handling.

Added SessionTest cases for delayed shutdown, room verification retry and invitation acceptance.
Run the Android unit and instrumentation suites locally. On a phone test short and long calls,
Wi-Fi to cellular transitions, automatic reconnect enabled and disabled, and process replacement.
Confirm the same account, peer identity and room, delivery of a new encrypted message, and no
automatic join after membership withdrawal. No physical-device pass has been recorded.
