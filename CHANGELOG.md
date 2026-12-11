# Changelog

All notable changes to TheMatrix are documented here. Versions follow the repository's Cargo package version.

## [1.1.2] — 2026-12-11

- After a provider delivers a verified batch, subsequent requests prefer that same connection. This addresses downloads that advanced in 96 KiB steps and repeatedly fell back to provider discovery.
- Slow responses stay active while bytes are arriving. When a batch stalls, the worker can retry missing chunks on a surviving connection and probe the last connected seeder before starting discovery again.
- Iced and TUI track uploads and downloads separately. Published offers leave the active transfer list, Matrix recovery uploads report completion or failure, and swarm counts include a matching local seed after registration.

## [1.1.1] — 2026-12-11

- Large encrypted Matrix file offers can span several events. Recipients need 1.1.1 to read fragmented manifests. Failed publications roll back the local seed registration.
- File verification runs outside the network loop. Seed catalogs, download progress and configuration use atomic writes, and unreadable catalogs are preserved for recovery.
- Room history refreshes resume from a room-specific checkpoint. Torrent imports skip duplicate downloads and track which rooms have already received an offer.
- Live stress peers reserve a fresh TCP/UDP port on restart, keep their identity and wait for the replacement listener before publishing the signed route. This addresses the QUIC port collision seen at peer 128.
- Relay directory reads reuse a versioned snapshot. Oversized snapshots return an explicit capacity error. Linux and Windows packages are built from the committed dependency lockfile.

## [1.1.0] — 2026-12-11

Minor release following v1.0.5, incorporating merged PRs #127–#132.

### Desktop and terminal workflows

- Apply a Tokyo Night palette to Iced, make sign-in and room selection scrollable, and provide a labeled wrapping chat toolbar and contextual empty states (#131).
- Adapt TUI menus and member sidebar to terminal width, highlight senders, show context-sensitive shortcuts, and cover chat rendering at 56, 80 and 132 columns (#131).

### Provider discovery and live room inventory

- Track Kademlia publication separately from local seed registration; retire stale queries, bound retries, coalesce periodic/topology-driven republication and retry standalone provider lookups without discarding partial positive results (#127).
- Audit sparse authorized routes and scope provider failures to the relevant content/transfer/provider. Preserve actual remote Kademlia provider assertions (#127).
- Correlate request-response negotiation with exact request and connection IDs; validate signed alternate routes before tearing down existing connections when feasible (#128).
- Add independent provider-initiated, bounded paginated inventory snapshots, preserving the existing pull protocol, room authorization and recipient filtering (#128).

### Encrypted download lifecycle and file-stream liveness

- Prevent delayed retries from restarting active downloads or reviving cancelled intent. Retire superseded Kademlia queries (#129).
- Reuse exact authorized live seeds for eligible room-bound manual retries; retain the generic Kademlia path when no usable direct candidate exists. Bound and deduplicate retry dispatch with cancellation and stale-token rejection (#130).
- Limit concurrent tracked file requests to eight per provider across worker downloads, 24 per transfer and 64 per worker; rotate provider selection and periodically refill blocked work (#132).
- Instrument the production file codec, limit concurrent negotiations per connection, retire queued requests and abort negotiated request/response futures on cancellation, supersession or failed-provider retirement where possible (#132). Keep the existing wire protocol, cryptographic checks and room authorization.
- Negotiations already underway remain bounded by their timeout; retired disconnected-dial messages may remain queued until resolution. Lower request windows can reduce peak high-bandwidth/high-latency throughput.

### Diagnostics, testing and distribution

- Add per-key publication/discovery diagnostics, exact transfer failure and retry state, request/connection/codec stage telemetry, isolated stress-run state, and deterministic and targeted live TCP regressions (#127–#132).
- Retain the existing stress success criteria and 240-second initial transfer deadline; a successful overnight large-swarm soak and resolution of the original intermittent stalls are not established by these changes.
- Build native Linux and Windows x86-64 packages containing both interfaces, documentation, license, changelog and SHA-256 verification manifest.
- The project has not received an independent security audit. The 10,000-peer milestone is virtual; the live harness supports up to 256 in-process workers, not 10,000 simultaneous machines.

## [1.0.5] — 2026-12-10

Production patch release following v1.0.2; includes merged recovery and stress improvements through PR #125.

### Relay routing and reconnect lifecycle

- Add production relay-only mode (disabled by default) and automatic signed Circuit Relay v2 fallback on direct connection failure or loss.
- Enforce strict route policy before application protocol handlers attach; reject incompatible autonomous direct dials and DCUtR upgrades, retaining required direct upstream relay-control connections.
- Track outstanding dial attempts by libp2p connection ID; preserve required circuit recovery when competing attempts fail and avoid treating intentional policy rejection as transport failure.
- Prioritize required circuit reconnects ahead of idle overlay expansion using a bounded eight-peer budget, authorization rechecks and per-route backoff capped at eight seconds.
- Keep accepted connection metadata separate from rejected routes and avoid closing an already recovered circuit during concurrent fixture teardown.

### Live seed-inventory liveness

- Separate admission waiting, negotiated request progress and response deadlines while retaining bounded wire-request accounting.
- Scan stalled inventory every two seconds; use a 15-second negotiation/write watchdog with jitter, a separate 30-second response window and adaptive backoff capped at eight seconds.
- Preserve refresh intent across reconnects; reject obsolete logical connection generations and try verified alternative routes before closing old connections when feasible, protecting active transfers.
- Retain previously validated inventory through transient failures; publish complete paginated snapshots and maintain room authorization and recipient validation.
- Record protocol negotiation and codec progress without changing the existing JSON wire format, plus worker event-loop delay diagnostics.

### Stress testing and resource reliability

- Audit worker resource retention and expose per-worker memory, connection, request and transfer indicators.
- Exercise signed room membership withdrawal, block/unblock, cancellation and retry of active transfers, restart recovery, and actual seed discovery.
- Add exact relay-side circuit outcome counters, local reservation acceptance age, per-route backoff and pending connection IDs to failure diagnostics.
- Validate fresh seed inventory over the forced relay circuit and provide an opt-in three-node regression for TCP and QUIC advertised topologies.
- Preserve the existing 90-second circuit reconnect and 120-second inventory validation windows; the overnight live soak remains opt-in and is not certified by ordinary CI.

### Packaging and security notes

- Build native Linux x86-64 and Windows x86-64 release archives with both desktop and terminal interfaces, documentation, changelog, license and SHA-256 checksums.
- The latest recovery changes have not been independently security-audited or verified by a completed overnight large-swarm run. Keep separate backups and treat observed relay reservation acceptance as distinct from successful circuit establishment.

## [1.0.2] — 2026-12-10

Production patch release following v1.0.1.

### Large-room discovery, relay directory, and PQC scale

- Raised hybrid PQC recipient-envelope capacity from 16 to 256 devices. Live seed-inventory replies now return only the requesting device's envelope rather than the complete recipient envelope set.
- Paginated room-scoped relay directories in bounded 64-record pages up to a 16,384-record room limit. Signed per-origin revision tokens, snapshot IDs, and durable expiring withdrawal tombstones protect against stale pages, replayed withdrawals, and partial directory updates.
- Persisted each device's discovery sequence before publishing signed announcements, while retaining the existing extensible announcement capability format for v1 signature compatibility.
- Added periodic Kademlia routing-table refresh, a bounded in-memory provider-key store, and configurable live inventory probe concurrency.
- Kept incoming Matrix invitations pending by default; automatic joining is an explicit `config.toml` setting.
- Added P2P v4 Matrix recovery that relays the original recipient-encrypted manifest and authenticated ciphertext in bounded batches without downgrading to shared room keys.

### Fair scheduling and peer-cache persistence

- Changed room-peer seed-inventory refresh scheduling to oldest-first: never-refreshed peers and the stalest inventories receive bounded probe slots before recently serviced peers.
- Changed relay-directory synchronization to oldest-last-sync-first so peers beyond one in-flight batch do not remain starved.
- Added validated `config.toml` controls for reconnect batch size, in-flight relay-directory requests, seed-inventory refresh interval, relay-directory sync interval, and peer-directory snapshot coalescing.
- Coalesced non-critical peer-directory writes while preserving immediate persistence for selected-room changes and trust/block decisions; pending cache mutations are flushed during worker shutdown.
- Added fairness regression coverage across 10,000 virtual peer IDs without turning the production overlay into an all-to-all mesh.

### Live large-swarm test reliability

- Added the opt-in `swarm-stress` runner with 10, 100, 1,000, and 10,000 **virtual** room-peer milestones, complete bounded directory-page traversal, sparse-topology checks, and resource reporting.
- Added a separate live stage configurable up to 256 real libp2p workers in one process. It verifies signed room snapshots, actual live seed inventory, encrypted transfer bytes, identity-preserving restart recovery, and configurable overnight sampling/restarts.
- Started live workers in batches of eight, skipped WAN address discovery and UPnP for loopback-only workers, probed readiness concurrently, and improved worker-index diagnostics on startup failure.
- Made explicit seed-inventory refreshes supersede stale in-flight requests and retry missing direct-neighbor inventory after restart.
- Aligned stress-worker relay behavior with the configured offline relay policy instead of hardcoding relay serving off.
- Reserved matching IPv4 TCP and UDP listener ports during worker initialization, then released them immediately before libp2p binds; bind failures now report the exact address.

### Security, compatibility, and scale notes

- Existing P2P v2/v3 offers remain readable; new v4 offers require a matching per-device envelope and do not silently downgrade.
- The 10,000-peer stress milestone measures virtual directory/topology behavior, not 10,000 simultaneous machines or libp2p sockets. The separate live test supports up to 256 in-process workers.
- The multi-hour live soak is opt-in and is not run by normal CI. Loopback results are not an Internet, CGNAT, or arbitrary-home-router performance guarantee.
- ML-KEM-768 provides hybrid file-key establishment; it does not make TheMatrix a FIPS 140-3 validated cryptographic module. The project has not received an independent security audit.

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
