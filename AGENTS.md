# AGENTS.md — TheMatrix engineering instructions

## Running AI-CORE from chat

When the user asks to run or launch AI-CORE, follow [.agents/skills/ai-core/SKILL.md](.agents/skills/ai-core/SKILL.md) from the repository root. For example, “Run AI-CORE with two agents and report” is a run request. Start isolated offline profiles unless live operation is explicit. Keep credentials out of chat. This section applies to runtime requests only.

## 1. Mission and scope

Evolve TheMatrix from an encrypted Matrix/libp2p desktop application into a portable, mobile-first Rust engine with native iOS and Android applications, while preserving decentralized interoperability, headless relay/full-node operation and production resilience.

The architectural target is TheMatrix 2.0. This is a planning target, not authorization to bump the version, publish a release, remove working frontends or weaken security. Implement in independently reviewable milestones. Unless the maintainer explicitly requests otherwise, use a feature branch and PR for implementation; do not commit implementation directly to main or merge PRs without authorization.

These instructions apply repository-wide. More specific nested AGENTS.md files may add local guidance. Inspect the current repository and open PRs before acting: the baseline below is historical, not a substitute for actual code.

## 2. Starting point

Baseline at creation: main, package version 1.1.2, Rust edition 2024, rust-version 1.96.

- Cargo.toml: optional desktop (Iced/rfd) and tui (Ratatui/crossterm), process-test and opt-in swarm-stress features; no independent core library yet.
- src/main.rs: startup, configuration, logging, runtime, headless offline service and process-test worker.
- src/app.rs and src/tui.rs: presentation plus orchestration of MatrixController, DhtHandle, torrent jobs, room state and transfers.
- src/dht.rs, discovery.rs, peer_manager.rs, relay_directory.rs, provider_store.rs: libp2p TCP/QUIC, Noise, Yamux, Kademlia, Circuit Relay v2, signed discovery, peer trust and inventory.
- src/matrix.rs, matrix_fragments.rs: Matrix E2EE, room coordination and discovery announcements.
- src/crypto.rs, pqc.rs, transfer.rs, resume_store.rs, download_store.rs, atomic_file.rs: encrypted transfers, post-quantum key distribution and durable storage.
- src/config.rs: executable-adjacent TOML and process-global configuration; current relay-only mode defaults false.
- src/torrent.rs: librqbit-based intake; optional in the target architecture.
- src/stress.rs, tests/p2p_process.rs, scripts/, docs/: production-path validation and operational diagnostics.
- .github/workflows/ci.yml and release.yml: existing desktop/TUI, process/NAT tests, opt-in stress compilation, Linux/Windows builds.

Read README.md, CHANGELOG.md, config.toml, docs/network-resilience.md, docs/matrix-peer-discovery.md, docs/large-swarm-stress.md and docs/stress-diagnostics.md before relevant modifications.

## 3. Target architecture

Use a Cargo workspace, migrating incrementally rather than moving every file at once:

    crates/thematrix-core/    Shared Rust engine and protocol implementation
    crates/thematrix-ffi/     UniFFI bindings; typed Swift/Kotlin API
    crates/thematrix-relay/   Headless relay/full-node executable
    crates/thematrix-cli/     Administration and diagnostics
    crates/thematrix-stress/  Production-path stress and soak harness
    apps/ios/                 Swift + SwiftUI
    apps/android/             Kotlin + Jetpack Compose
    apps/desktop/             Transitional optional Iced frontend
    tests/                   Cross-platform interoperability tests
    docs/                    Architecture, migration and operations

Names/layout are proposed; preserve compatibility of existing commands and binaries during migration. Prefer first extracting a library facade in the current package if it makes migration safer. Keep one implementation of all wire protocols and business logic. Rust owns crypto, authorization, transfer bytes, provider discovery, retries and persistence. Native frontends own presentation, file pickers/export, permission prompts, lifecycle signals, OS-protected secrets and notifications. No mandatory loopback HTTP server or separate daemon on phones. No mandatory centralized file server.

Use UniFFI as the default binding strategy; prove compatibility with selected toolchain and target dependencies before committing to its version. Maintain explicit, versioned API contracts: typed records/enums/errors, opaque engine handles, async commands and bounded event streams with snapshots for resynchronization. Never pass raw keys, passwords, unverified chunks, internal mutable state or libp2p handles to UI code. Transfer files via controlled paths/streams, not whole-file buffers through FFI. Avoid callbacks while holding Rust locks; document threading, cancellation, disposal, error mapping and backpressure. No panic may unwind across FFI.

Engine responsibilities: create/start/stop; login/restore/logout; create/join/select rooms; send messages; invite/authorize/block peers; share/download/pause/resume/retry/cancel/stop seeding; provider lookup; relay configuration; diagnostics; suspend/resume; network/power/storage changes; immutable status snapshots and events. The API names are design goals, not assertions that methods already exist.

## 4. Non-negotiable production invariants

- Preserve existing Matrix room authorization, signed discovery, peer identity, local blocks, membership withdrawal, E2EE, ML-KEM/X25519 and authenticated chunk verification. Never bypass these controls to make a test pass. Recheck authorization when restoring or reconnecting; preserve documented offline trust semantics explicitly and review any changes.
- Preserve existing wire/manifest compatibility (including supported v2/v3/v4 formats), protocol IDs, persisted identity and resume formats unless a reviewed migration with compatibility tests is provided. Never reuse cryptographic nonces with different plaintext/key combinations. Do not invent crypto primitives or reduce verification.
- Verified chunks survive recoverable failure, network changes, suspension and process death. Persist progress consistently with durable file writes; recover after interrupted atomic replacements. Never mark a file complete without required verification.
- Preserve direct-first and explicit relay-only modes, with relay-only default false. On direct failure recover through valid signed relay routes when available; direct transport to upstream relay servers is allowed even in relay-only mode. Do not advertise an unaccepted/expired reservation or fabricate relay reachability. A circuit relay is not an offline mailbox or file store.
- Provider publication must not gate every chunk of an already authorized active transfer. Use the existing connected authorized provider while healthy, bounded retries, and rediscover on genuine route/provider failure. Protect the 96 KiB chunk-stall / 600 MB regression; do not change chunk size just to conceal stalls. Retain request-response handler instrumentation and the vendor patch unless an upstream replacement is tested.
- Bound connection pools, queues, event buffers, retries, DHT storage, inventory probes, file descriptors, active jobs and memory. Prefer cancellation, backoff with jitter and fair scheduling. No busy loops, unbounded task spawning, per-chunk full-file buffering or hidden background workers.
- Retain meaningful diagnostics: lifecycle stage, request/connection ID, elapsed time, route, provider, bounded counters and error cause; redact credentials, secrets, plaintext, sensitive room metadata and private paths where appropriate.
- Keep desktop, TUI, CLI/headless and Linux/Windows releases working until explicitly approved retirement after mobile parity. Stress and tests must exercise production code rather than a divergent mock network.

## 5. Mobile architecture and constraints

### Lifecycle and roles

The phone is an intermittent peer, not a permanently reachable server. Use one owned, bounded Tokio runtime per engine, coordinated shutdown and cancellation, durable checkpoints, idempotent lifecycle transitions and restoration after abrupt OS termination. Never assume a suspension callback runs before process death.

Define mobile, full-node and infrastructure capability profiles. Mobile defaults: relay server disabled (including offline server), Kademlia client mode where supported, bounded connections, opportunistic seeding only while permitted. Full nodes may seed continuously and participate in routing; infrastructure nodes provide bootstrap and Circuit Relay v2. Signed capability advertising must reflect actual availability. Do not add a mandatory store-and-forward service; any optional encrypted persistent replica service requires separate threat model and approval.

Use platform signals for Wi-Fi/cellular handoff, metered networks, low power, thermal pressure, connectivity and storage. Initial tuning hypotheses (connections / active downloads / inventory probes / upstream reservations / refresh seconds): battery 8/1/2/1/120; cellular 12/2/4/2/60; Wi-Fi 24/3/8/2/30. Measure before making these defaults; allow policy/user overrides, hysteresis and safe adaptation. Idle limits must not evict active transfers indiscriminately.

iOS: native SwiftUI, Keychain, document picker/share sheet, NWPathMonitor, APNs and eligible background task APIs. Arbitrary long-lived libp2p activity is not guaranteed in background; checkpoint before expiration and recover on foreground. BG task and notification delivery are opportunistic; HTTP URLSession background transfer is not equivalent to libp2p.

Android: native Jetpack Compose, Android Keystore-backed secret wrapping, Storage Access Framework/content URIs, ConnectivityManager and permitted foreground service/user-initiated transfer mechanisms. Respect OS/version limits, notification requirements, Doze, power policies and user cancellation. FCM is optional for notification/wake hints; never assume delivery or use push to bypass background limits.

Check current official Apple/Google documentation, SDK target requirements and store policies before implementing platform-specific behavior. No fake background modes, misleading permissions or evasion of platform restrictions.

### Storage and security

Inject validated config and platform-provided data/cache/download paths; do not depend on executable-adjacent files, desktop home directories or process-global mutable configuration on mobile. Migrate existing config and identities without losing user data. Separate secrets from public config; use Keychain/Keystore-backed wrapping for Rust key material, not an assumption that hardware directly supports ML-KEM. Use bounded encrypted/authenticated storage where needed, atomic writes, recovery, explicit key deletion/logout semantics, backup policy and migration tests. Never log or commit secrets or signing material.

Support sandboxed file imports, URI/security-scoped access, streaming and explicit exports. Check free space and handle permission revocation. Avoid unnecessary duplicate plaintext/encrypted snapshots; preserve safe ownership and deletion semantics. Keep native clipboard/share/notification behavior privacy-conscious.

## 6. Milestones and acceptance gates

Work in dependency order, parallelizing only independent tasks. M0–M4 are marked completed for roadmap sequencing by explicit maintainer decision. This administrative status is not a claim that every implementation or acceptance test has been verified; retain outstanding evidence and production-safety gates in docs/mobile-migration.md. For M5 onward, mark an item complete only with code, tests and linked evidence unless explicitly directed otherwise by the maintainer. Maintain progress in docs/mobile-migration.md. Track commit/PR, platform, test commands, results, outstanding blockers and next action.

### M0 — P0: Baseline and architecture — Completed (maintainer decision)
- [x] Inventory UI orchestration, storage paths, global state, dependency features and native build dependencies. Record current protocol, storage and public behavior contracts.
- [x] Establish ADRs for workspace, FFI, engine lifecycle, mobile networking and secret storage; document existing CI and test baseline.
- [x] Identify all code paths for login, room management, transfer, relay and offline operation; map parity checklist.
Gate: reviewed design, reproducible baseline or explicit pre-existing failures; no behavioral changes.

### M1 — P0: Extract shared Rust engine (feat/portable-mobile-core) — Completed (maintainer decision)
- [x] Extract library facade and common orchestration from main.rs, app.rs and tui.rs; migrate toward workspace while preserving CLI and current features.
- [x] Define engine ownership, typed errors/commands/snapshots, bounded subscriptions, cancellation and deterministic shutdown.
- [x] Route existing desktop/TUI/headless and stress paths through shared production implementation; eliminate duplicated business rules.
Gate: headless core compiles without GUI dependencies, existing frontend and process/NAT/stress regression tests pass, no wire/storage regression.

### M2 — P0: Platform abstraction and durable lifecycle — Completed (maintainer decision)
- [x] Inject storage/config/secret/logging/network policy adapters; migrate process-global state carefully; preserve desktop TOML behavior.
- [x] Add lifecycle state machine and durable recovery for verified downloads, identities, room state and provider metadata.
- [x] Implement role profiles, suspend/resume, network changes, metered/low-power policy and clean worker shutdown.
Gate: repeated start/stop, crash restart, interrupted write, storage exhaustion and authorization-change tests pass; bounded resource use.

### M3 — P0: UniFFI and local mobile cross-compilation — Completed (maintainer decision)
- [x] Introduce FFI crate and generate Swift/Kotlin interfaces from one Rust API; version API and test error/callback/cancellation handling.
- [x] Audit matrix-sdk, libp2p, vendored OpenSSL, bundled SQLite, Tokio, igd-next, librqbit and other transitive dependencies. Make desktop-only/optional facilities feature-gated; retain security and required protocols.
- [x] Document pinned local Android NDK/Gradle and macOS/Xcode installations and developer build commands; support aarch64-linux-android and x86_64-linux-android, aarch64-apple-ios and aarch64-apple-ios-sim (additional targets only if needed).
- [x] Package Android AAR with JNI libraries/Kotlin bindings, iOS XCFramework with static library/headers/module map and Swift bindings; verify architectures and symbol/link consistency.
Gate: reproducible local target builds plus actual binding smoke tests on a local Android emulator and iOS simulator, not merely cargo check. The maintainer provisions SDKs and runs these commands on developer-owned hardware (Android on Linux or supported local hosts; iOS on an Apple-silicon Mac with Xcode). GitHub Actions must not cross-compile Android/iOS targets, run mobile emulators/simulators, package/upload mobile SDKs or require these jobs for PR CI. Retain host-side Rust and UniFFI regression checks. Record the exact local commands, commit, toolchain versions, results and blockers; native gates remain open without evidence. Apply the local-only mobile build policy to subsequent milestones unless the maintainer explicitly changes it.

### M4 — P0: Mobile networking resilience — Completed (maintainer decision)
- [x] Support Wi-Fi/cellular transitions, IPv4/IPv6, CGNAT, valid relay reservation recovery, direct-first/relay-only semantics and DHT client profiles.
- [x] Implement foreground/background execution budgets, checkpoint-and-resume, stale route handling and bounded provider refresh.
- [x] Test 600 MB encrypted transfer, 96 KiB progress-stall regression, cancellation, alternate providers, disconnect/restart, room withdrawal and blocked peers over TCP/QUIC/direct/relay.
Gate: verified transfer integrity and resume across process kill and handoff on representative physical devices; no unauthorized access or uncontrolled resource growth.

### M5 — P1: Native Android
- [ ] Compose app with login/device verification, room picker, chat, file import/export/share, transfers, swarm/network, relay settings and diagnostics.
- [ ] Implement Android permissions, secret storage, URI access, notifications and allowed user-initiated transfer lifecycle.
Gate: installable debug APK, emulator plus physical-device end-to-end exchange with desktop/relay, accessibility and lifecycle tests.

### M6 — P1: Native iOS
- [ ] SwiftUI parity with Android, secure storage, native file access, notifications, network changes and eligible background execution.
- [ ] Document suspension limitations and user-visible paused/recovering state; resume when foregrounded.
Gate: simulator plus physical-device exchange with desktop, Android and relay; signing/TestFlight prerequisites documented. Do not claim store readiness from simulator tests alone.

### M7 — P0: Mixed-network validation and performance
- [ ] Extend existing production harness for intermittent mobile roles, OS termination, churn, relay expiration, storage failures, low-memory and authorization races.
- [ ] Measure throughput, first-byte time, stalled time, p50/p95 recovery, RSS, CPU, open FDs, active tasks, relay overhead, disk usage, data and battery consumption.
- [ ] Retain staged 10/100/1000/10000 logical peer tests and separately report actual live peers; do not present simulated peers as physical devices.
- [ ] Run targeted CI regression and documented developer soak tests (TCP and QUIC, 8-hour restart cycles, mixed-role workloads); keep long load tests opt-in.
Gate: zero integrity/security violations; no lost committed verified chunks; bounded steady-state resource usage and documented quantitative budgets measured against baseline. Distinguish failures, environmental constraints and regressions.

### M8 — P1: Release and retirement
- [ ] Preserve Linux/Windows headless/desktop artifacts and checksums; add locally built SDK artifacts, Android APK/AAB and signed iOS distribution where credentials/authorization exist; do not compile mobile artifacts on GitHub Actions.
- [ ] Update release metadata for workspace versions, lockfile, paths, triggers, packaging and tags; prefer structured Cargo metadata over fragile first-version-line parsing.
- [ ] Review encryption export compliance, privacy/data disclosures, third-party licensing, torrent intake, copyright policy and app store requirements. Keep torrent intake optional/off on mobile until evaluated; no automatic content sharing without authorization.
- [ ] Update README, CHANGELOG, migration guides, supported capabilities and known limitations. Document rollout/rollback and data migration. Retire Iced/Ratatui only after maintainer approval and demonstrated parity.
Gate: green required CI, verified artifacts from intended commit, compatibility and rollback demonstrated, store distribution explicitly authorized; version/tag changes only on request.

## 7. CI and testing instructions

Inspect actual workflows before running commands; adapt paths/package flags once the workspace changes. Current baseline commands include:

    cargo check --locked --all-targets --features process-test
    cargo check --locked --no-default-features --features tui --all-targets
    cargo check --locked --no-default-features --features swarm-stress --all-targets
    cargo test --locked --no-default-features --features swarm-stress --bin thematrix stress::tests
    cargo test --locked --features process-test --bins
    cargo clippy --locked --all-targets --features process-test -- -D warnings

Run relevant rustfmt checks (existing CI checks atomic_file.rs and matrix_fragments.rs); expand formatting checks for migrated code without unrelated mass reformatting. Preserve Docker process/NAT integration and Windows atomic replacement testing. After extraction, add locked workspace/core tests, no-GUI feature checks, generated bindings consistency in CI, and mobile target builds on developer-owned machines only. Inspect feature trees to confirm mobile does not pull Iced/Ratatui. Test real network failures; deterministic tests should use bounded timeouts, ephemeral ports, explicit readiness and reproducible seeds where feasible. Do not hide regressions by increasing timeout, disabling tests, reducing stress coverage, suppressing warnings globally or swallowing errors.

Developer soak baseline (not a mandatory CI workload):

    THEMATRIX_STRESS_LIVE_NODES=256 \
    THEMATRIX_STRESS_FANOUT=8 \
    THEMATRIX_STRESS_TRANSPORT=tcp \
    THEMATRIX_STRESS_TRANSFER_CLIENTS=8 \
    THEMATRIX_STRESS_FILE_MIB=15 \
    THEMATRIX_STRESS_HOURS=8 \
    THEMATRIX_STRESS_SAMPLE_SECS=30 \
    THEMATRIX_STRESS_RESTART_EVERY_SECS=7200 \
    cargo run --release --no-default-features --features swarm-stress -- --swarm-stress

Repeat for QUIC; use dedicated large-file regression separately. Record exact parameters, logs, peer counts and resource limits. Never claim an overnight run completed without evidence. Investigate root causes for inventory stalls, connection-closed requests, expired reservations, startup bind failures and worker death rather than treating all as DHT failures.

## 8. Agent workflow and definition of done

1. Read this file and nested instructions, inspect main, current branch, open PRs, recent commits, CI logs and relevant code. Avoid reimplementing merged fixes.
2. Select earliest incomplete milestone applicable to the maintainer's request. Record a focused scope, dependency assumptions, tests and compatibility risks. Ask only when a decision truly requires maintainer input; otherwise use reversible, documented choices.
3. Implement production code and regression tests together. Keep patches reviewable and avoid unrelated changes to versions, vendor code, release pipelines or protocol behavior.
4. Run relevant checks if a shell/build environment is available; otherwise use CI evidence and state that local checks were not run. Never fabricate command output, test results, approvals, commits, PRs or releases.
5. Review diffs for security, compatibility, bounded resources, lifecycle races, platform constraints, generated bindings and docs. Update migration tracker with evidence and remaining issues.
6. Open/update the requested PR, link milestone/acceptance criteria, explain changes, tests and known blockers; do not merge automatically. For red CI inspect exact failing job/log and fix root cause. Distinguish queued, running, green and failed.
7. Report verified status, commit/PR links, exact commands and results, limitations and next milestone. A partial implementation remains partial; no checkbox marked complete merely because scaffolding compiles.

If agent tooling cannot compile, access a target, sign, execute device tests or modify files, report the precise limitation and leave corresponding gates open. Never embed credentials, publish releases, change access controls or delete user data without authorization. Prefer official platform/crate documentation for changing requirements and document any departures from this architecture.

The governing principle: one secure, resilient Rust engine, multiple native interfaces, no regression in production protocol behavior.
