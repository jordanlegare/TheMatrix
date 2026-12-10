# Changelog

All notable changes to TheMatrix are documented here. Versions follow the repository's Cargo package version.

## [1.0.2] — 2026-12-10

Production patch release following v1.0.1.

### Large-room discovery, relay directory, and PQC scale

- Increase hybrid PQC recipient-envelope capacity from 16 to 256 devices. Live seed-inventory replies return only the requesting device's envelope rather than the complete recipient envelope set.
- Paginate room-scoped relay directories in bounded 64-record pages up to a 16,384-record room limit. Signed per-origin revision tokens, snapshot IDs, and durable expiring withdrawal tombstones prevent stale pages, replayed withdrawals, and partial directory updates from silently replacing newer state.
- Persist each device's discovery sequence before publishing signed announcements, while retaining the existing extensible announcement capability format for v1 signature compatibility.
- Refresh known Kademlia routing tables periodically, bound the in-memory provider-key store, and make live inventory probe concurrency configurable.
- Keep incoming Matrix invitations pending by default; automatic joining is an explicit `config.toml` setting.
- Support P2P v4 Matrix recovery by relaying the original recipient-encrypted manifest and authenticated ciphertext in bounded batches without downgrading to shared room keys.

### Fair scheduling and peer-cache persistence

- Schedule room-peer seed-inventory refreshes oldest-first: never-refreshed peers and the stalest inventories receive bounded probe slots before recently serviced peers.
- Schedule relay-directory synchronization by oldest last-sync time so peers beyond one in-flight batch do not remain starved.
- Add validated `config.toml` controls for reconnect batch size, in-flight relay-directory requests, seed-inventory refresh interval, relay-directory sync interval, and peer-directory snapshot coalescing.
- Coalesce non-critical peer-directory writes while preserving immediate persistence for selected-room changes and trust/block decisions; flush pending cache mutations during worker shutdown.
- Exercise fairness across 10,000 virtual peer IDs without turning the production overlay into an all-to-all mesh.

### Live large-swarm test reliability

- Add the opt-in `swarm-stress` runner with 10, 100, 1,000, and 10,000 **virtual** room-peer milestones, complete bounded directory-page traversal, sparse-topology checks, and resource reporting.
- Keep the separate live stage configurable up to 256 real libp2p workers in one process. It verifies signed room snapshots, actual live seed inventory, encrypted transfer bytes, identity-preserving restart recovery, and configurable overnight sampling/restarts.
- Start live workers in batches of eight, skip WAN address discovery and UPnP for loopback-only workers, probe readiness concurrently, and report worker indexes when startup fails.
- Make explicit seed-inventory refreshes supersede stale in-flight requests and retry missing direct-neighbor inventory after restart.
- Make the stress relay worker honor the configured offline relay policy instead of hardcoding relay serving off.
- Reserve matching IPv4 TCP and UDP listener ports during worker initialization, then release them immediately before libp2p binds; report the exact address on bind failures.

### Linux and Windows release packaging

- Build native x86-64 Linux (`.tar.gz`) and Windows (`.zip`) release packages from the version in `Cargo.toml`.
- Include the executable, README, changelog, license, and platform documentation in each package, and publish a `SHA256SUMS.txt` manifest for archive verification.
- Validate both platform builds on pull requests; publish or update the versioned GitHub Release only from `main` or an explicit workflow dispatch.

### Security, compatibility, and scale notes

- Existing P2P v2/v3 offers remain readable; new v4 offers require a matching per-device envelope and do not silently downgrade.
- The 10,000-peer stress milestone measures virtual directory/topology behavior, not 10,000 simultaneous machines or libp2p sockets. The separate live test supports up to 256 in-process workers.
- The multi-hour live soak is opt-in and is not run by normal CI. Loopback results are not an Internet, CGNAT, or arbitrary-home-router performance guarantee.
- ML-KEM-768 provides hybrid file-key establishment; it does not make TheMatrix a FIPS 140-3 validated cryptographic module. The project has not received an independent security audit.


### Large-room discovery and PQC scale

- Raise hybrid PQC recipient capacity from 16 to 256 devices and send only the requesting device's envelope in live seed-inventory replies.
- Paginate room-scoped relay directories in bounded 64-record pages up to a 16,384-record room limit; carry signed monotonic origin revisions and durable, expiring withdrawal tombstones.
- Persist a per-device discovery-sequence journal before publishing each signed announcement, using the existing extensible capabilities array to preserve v1 signature compatibility.
- Add periodic Kademlia routing-table refresh, configurable live inventory probe concurrency, and a bounded local provider-key MemoryStore.
- Leave incoming Matrix invitations pending by default; automatic joining is opt-in in config.toml.
- Support P2P v4 Matrix recovery by relaying the original recipient-encrypted manifest and authenticated ciphertext in bounded batches without downgrading to shared room keys.

### Large-swarm validation

- Add an opt-in stress feature excluded from normal CI compilation, with 10, 100, 1,000, and 10,000 virtual-room peer milestones, complete directory-page traversal, resource metrics, and a human-readable final report.
- Add a configurable live libp2p stage for signed room snapshots, real provider inventory, encrypted transfer verification, identity-preserving restart recovery, and overnight resource/connection sampling with controlled peer restarts.

### Distributed relay directory API

- Add a bounded REST/HTTP 1.1 relay-directory API transported over dedicated libp2p request-response substreams. TCP streams use the existing Noise + Yamux connection; QUIC uses native multiplexed streams.
- Exchange selected-room relay snapshots with connected authorized peers and periodically synchronize updates.
- Forward original signed Matrix discovery announcements verbatim; verify each origin signature and bind it to the receiver's own current room-member-to-Matrix-user mapping before updating relay routes or capacity telemetry.
- Add relay list, per-peer record, route, health, full-directory, incremental-directory, and sync endpoints without opening another listener.
- Bound request/response sizes, record counts, stream concurrency, and request timeouts; reject blocked, unauthorized, expired, malformed, or mismatched-room records.

## [1.0.1] — 2026-12-09

Production patch release following v1.0.0.

### Networking and relay reliability

- Preserve the last AutoNAT-verified direct address during a transient `Public` to `Private` status change, with a five-minute recovery grace period.
- Continue advertising the verified direct route alongside accepted Circuit Relay v2 routes while relay topology recovers; expire the direct fallback after the grace period.
- Require both live Circuit Relay v2 HOP protocol support and explicit relay opt-in in the peer's signed Matrix announcement, unless the peer was explicitly added as an operator bootstrap. HOP support alone no longer enrolls an ordinary peer as an upstream relay.
- Keep direct P2P peer connectivity independent from upstream relay-reservation failures and their per-relay backoff.
- Improve relay reservation recovery and raise the documented default relay capacity limits, with reservation-denial diagnostics and per-peer exponential retry backoff.

### P2P transfer performance and continuity

- Increase the initial per-provider in-flight download window and ramp it progressively, preventing round-trip latency from trapping downloads at a single request.
- Measure encrypted binary chunk sizes rather than Base64-expanded response lengths when sampling provider throughput.
- Preserve verified direct routes and relay alternatives during transient NAT and relay recovery.

### BitTorrent intake

- Add local `.torrent` import in the Iced Downloads window and Ratatui Transfers tab.
- Download torrent payloads locally, then leave the BitTorrent session on completion and share completed files through the selected encrypted Matrix room using TheMatrix's P2P transfer protocol.
- Validate room authorization before torrent payloads are shared; skip symlinks and special files during multi-file payload collection.

### Hybrid post-quantum file-transfer protocol

- Add P2P protocol v4 using a hybrid ML-KEM-768 (FIPS 203) and ephemeral X25519 key-establishment flow.
- Wrap each file's AES-256-GCM key and P2P capability in recipient-specific envelopes derived with HKDF-SHA-256.
- Bind v4 requests to the recipient libp2p Peer ID and the recipient's envelope capability.
- Preserve compatibility with existing v2/v3 P2P offers; v4 transfers require a valid recipient envelope and do not silently downgrade.

### Room authorization and user interface

- Synchronize the selected Matrix room's authorization snapshot before exposing the P2P worker to operations such as torrent import.
- Ensure a failed room synchronization cleans up a newly created worker or restores the existing worker to offline mode.
- Reorganize the Iced chat composer so the message input and Send action occupy their own row, with secondary actions beneath it.

### Packaging and release artifacts

- Publish native x86-64 Linux (`.tar.gz`) and Windows (`.zip`) packages from the release workflow.
- Include this changelog, the README, license, and platform documentation with each package.
- Generate a `SHA256SUMS.txt` manifest for downloaded archives.

### Security and compatibility notes

- The ML-KEM implementation provides a hybrid key-establishment feature; it does not make TheMatrix a FIPS 140-3 validated cryptographic module.
- The project has not received an independent security audit.
- Existing P2P v2/v3 offers remain readable. New v4 manifests require recipients to have a matching per-device envelope.
- Room membership checks and signed peer-announcement verification remain authoritative for room-scoped P2P sharing and live swarm inventory.

## [1.0.0] — 2026-12-08

- First stable production release. See the [v1.0.0 release notes](https://github.com/jordanlegare/TheMatrix/releases/tag/v1.0.0) for the original production release contents.
