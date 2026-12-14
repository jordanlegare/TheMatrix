# Network resilience and peer operations

This document describes the network-management work layered on the signed Matrix discovery protocol.

## Discovery and recovery model

Matrix encrypted-room events remain the rendezvous/control plane. libp2p remains the P2P transport and Kademlia remains the provider/routing protocol.

The DHT worker keeps a local `peer-directory.json` cache containing:
- validated Peer IDs and full libp2p multiaddresses;
- first/last-seen and announcement-expiry timestamps;
- last successful connection time and observed connection-establishment latency;
- consecutive connection failures and the next retry time;
- local trust state (`unknown`, `room_trusted`, `trusted`, or `blocked`).

The cache is bounded to 2,000 peer records and 16 addresses per peer. Address records must parse as libp2p multiaddresses and end with the Peer ID they claim to identify. Cache writes use a temporary file followed by an atomic rename; Unix permissions are restricted to owner read/write.

The DHT worker restores unexpired addresses when it starts. While the worker remains running, loss of Matrix sync does not stop the libp2p swarm: existing connections and cached peer retries continue independently. When Matrix sync resumes, signed announcements refresh addresses and signed withdrawals remove unblocked peers. A blocked peer's policy record is retained across withdrawals and restarts.

Each production peer announcement receives a strictly increasing per-device sequence from the fsynced append-only discovery-sequence journal in the application data directory. The next revision is greater than both the prior persisted value and the current wall-clock nanosecond value, so a wall-clock rollback or process restart cannot make a later announcement appear older. The complete sequence is included in the origin's signed announcement before it is published.

The Kademlia routing table is explicitly refreshed on a five-minute timer when bootstrap peers are known. Locally published content keys use the bounded `network.max_kademlia_provided_keys` MemoryStore limit (default 16,384); the encrypted provider catalogue and snapshots remain persistent on disk. Large-room live seed inventory uses a configurable `network.max_concurrent_room_inventory_probes` limit (default 16, maximum 256) rather than a fixed four-peer probe window.

A signed announcement from a sender who is currently joined in the selected room and authorized on this installation is recorded locally as **room-trusted**. This is the automatic trust applied to invitees after they join and publish a valid peer announcement. It allows automatic dialing without a manual bootstrap entry, but is not a permanent local bootstrap override: it remains bounded by the signed room lease and current membership. Room switches, membership withdrawals, and lease expiry revoke room-scoped routes; a local block always overrides room trust. Only a manually added bootstrap peer is trusted independently of room membership.

**Offline startup:** the sign-in window offers **Start offline P2P**. It starts the persistent libp2p identity, restores the cached peer directory and provider snapshots, and reconnects to cached peers without Matrix credentials or a selected room. Offline startup enables a bounded Circuit Relay v2 server by default (`relay.offline_server_enabled = true`), allowing peers that already know this node's address to reserve it as a relay even while Matrix is unavailable. The Network window can be used to add a copied bootstrap multiaddress.

When `relay.require_room_members = true`, offline relay admission is limited to manually trusted bootstrap peers and room peers whose last signed Matrix discovery announcement is still within its validity lease. Unknown peers and expired room-trust records are not admitted. A local block always wins. Since Matrix membership changes cannot be observed offline, a user removed from the room may retain access until that signed lease expires; reconnecting to Matrix refreshes the current membership and revokes stale routes. This deliberately bounded cache policy avoids turning offline relay mode into an unauthenticated public relay.

Offline startup cannot discover new room members, receive new Matrix file offers, or use Matrix fallback. After signing in and selecting a room, the running swarm attaches the room event handlers, replays authorized discovery history, and publishes its current address without requiring a P2P restart. If the worker was started as an offline relay, it keeps serving as a relay after attachment and its signed announcement advertises that capability. Matrix remains the rendezvous/control plane; offline mode is a cache-recovery path, not a replacement public bootstrap service.

## Reconnection and multi-peer bootstrap

Disconnected peers are retried with bounded exponential backoff (starting at five seconds and capped at five minutes), plus deterministic per-peer jitter. A successful dial is temporarily marked in-flight to prevent repeated dials on every retry tick. Outgoing dial errors and final connection closures update the retry schedule.

### Direct-first failover and relay-only routing

With `relay.only_mode = false` (the default), a failed direct dial or loss of the final established direct session triggers an immediate second dial using the peer's known signed Circuit Relay v2 routes. The peer's room authorization and directory record are retained; only its transport path changes. This fast path is attempted only while the peer remains authorized, disconnected, and has at least one signed circuit route. It does not manufacture a route or assume that an unaccepted/expired reservation can carry a circuit.

A circuit fallback is tracked while its dial is in flight. If that circuit attempt itself fails, TheMatrix does not recursively launch another identical dial from the resulting error event; the peer returns to the normal bounded reconnect/backoff schedule. This avoids a tight retry loop while preserving the next recovery attempt.

With `relay.only_mode = true`, ordinary room-peer dials are filtered to signed circuit addresses, and existing direct room-peer sessions are closed so the worker can reconnect over an available circuit. Direct connections to known upstream relay servers remain allowed as Relay v2 HOP control connections used to establish and maintain reservations. Switching this setting from the Iced Network panel applies to the running worker and persists to the executable-adjacent `config.toml` without restarting TheMatrix. A peer with no valid signed circuit route remains disconnected until a route becomes available.

The swarm retains connections for admitted peers while their authorization remains valid. Its idle timeout is set to one year as a safety ceiling; room switches, membership withdrawals, announcement lease expiry, and local blocks explicitly revoke and close those connections rather than relying on idle expiry.

The libp2p application-level ping protocol (/ipfs/ping/1.0.0, not ICMP) sends a health check every 15 seconds and waits up to 20 seconds for a response. Two consecutive reported ping failures close the affected connection, after which the existing bounded reconnect schedule attempts recovery. The ping handler suppresses its first consecutive failure event, so the application threshold allows more than one missed exchange before closing. Older peers that do not implement the ping protocol are reported as **ping unsupported** but are not disconnected solely for that reason; transport-level close events still update the UI and reconnect schedule.

The worker also sends standard **Identify Push** messages to connected peers every four seconds. This is real libp2p stream traffic and keeps older builds using the default 10-second idle timeout from closing an otherwise quiet connection. Ping streams cannot serve this role because libp2p deliberately excludes them from connection keep-alive accounting. Inbound-first peers' advertised Identify listen addresses are inserted explicitly into Kademlia; the Kademlia behaviour automatically triggers bootstrap when a new routing-table peer is inserted, so the worker no longer calls bootstrap blindly on connection-close events.

Admitted bootstrap candidates are retained independently from in-flight dial attempts. A transport close or failed dial therefore no longer removes the peer from the bootstrap candidate set; the retry timer uses a separate in-flight set plus the peer directory's bounded backoff. Explicit revocation, lease expiry, room replacement, and local blocking still remove both candidate and in-flight state. Matrix event handlers are generation-scoped and invalidated when a DHT worker exits, preventing late sync callbacks from sending updates to a stopped worker. The Network window displays live connection state, route, and latest ping result/RTT. Connection-close events include endpoint and libp2p close cause in Activity diagnostics.

All active room-announced peers can be added to the Kademlia address book. Each successful connection to a discovered bootstrap candidate triggers a Kademlia bootstrap query. The Network window also accepts a pasted multiaddress so an operator can manually add a bootstrap peer. The local advertised multiaddress remains selectable for sharing.

The application does not hard-code a public bootstrap service. A room member is a candidate; Kademlia server mode and provider publication continue to depend on the existing AutoNAT/relay reachability rules.

## Peer trust and Network window

The Network window lists peers announced in the active encrypted room, their Matrix sender, authenticated capabilities, and whether a libp2p connection is active. It provides:
- a selectable local advertised multiaddress;
- a selectable Peer ID field;
- manual bootstrap multiaddress entry;
- local block/unblock controls.

Blocking a peer persists the decision, removes its addresses from the Kademlia routing candidates, clears relay reservation state for that peer, and closes any current connection. Subsequent room announcements from that Peer ID are ignored by the DHT worker. Unblocking removes the policy restriction; a fresh announcement is required to repopulate its address.

This is a local network policy, not a global Matrix-room ban. It does not remove the Matrix user from the room or prevent that user from sending Matrix messages.

## Capability reporting

Signed discovery announcements advertise capabilities. The client authenticates the envelope first, then intersects the remote list with its locally supported capability set. Unknown optional capability names are ignored. Kademlia support remains mandatory for a discovery announcement to be accepted.

The Network window and exported diagnostics report the negotiated intersection. This is capability reporting/negotiation at the discovery layer; it does not yet dynamically switch every transfer behavior based on optional capabilities. The file-transfer protocol itself continues to use its explicit libp2p protocol version.

## Upstream Circuit Relay reservation recovery

A peer advertising Circuit Relay v2 HOP support is only a candidate; it may still
reject a reservation because its reservation or circuit limits are full. A fresh
signed capacity snapshot helps avoid known-full relays, but it is advisory and can
be missing, stale, or out of date by the time the request arrives.

When an upstream reservation listener closes unexpectedly, TheMatrix applies a
per-peer exponential retry delay starting at 60 seconds and capped at 30 minutes.
During that delay the peer is skipped by room-announcement, Identify, and periodic
reservation paths, while other eligible relay candidates remain available. An
accepted reservation clears that peer's retry history. This avoids rapid repeated
requests to a saturated relay and preserves independent standby-relay selection.

## Diagnostics export

The Activity log offers an explicit diagnostics export. The report contains the application version, DHT state, peer counts, peer IDs, Matrix sender IDs, advertised address, negotiated capabilities, and recent application log entries. It excludes Matrix passwords, access tokens, session files, and private libp2p keys.

The report may still contain identifying metadata such as Matrix IDs, Peer IDs, IP addresses, and room-related log messages. Review it before sharing.

## Persistent file providers and transfer v3

The DHT worker maintains a local `provider-catalog.json` alongside the immutable encrypted files in `shared-files/`. Each catalog entry stores the P2P offer, a safe snapshot filename, and the SHA-256 digest of the encrypted snapshot. Catalog writes use a temporary file and rename; Unix permissions are restricted to owner read/write because the offer contains transfer key material and a provider capability.

At worker startup, the catalog is loaded and each snapshot is checked against both the manifest's encrypted length and its recorded ciphertext digest. Missing or modified snapshots are pruned from the catalog and are not re-advertised. Valid entries are restored into the provider registry and queued for Kademlia re-advertisement when the node enters server mode. Kademlia's own provider record store remains in-memory; the local catalog is the durable source used to republish those records after restart.

New P2P shares use transfer protocol v3. The sender computes the plaintext SHA-256 in a streaming pass, then encrypts the source in bounded 24 KiB chunks to an immutable encrypted snapshot. Every chunk uses AES-256-GCM with a unique nonce formed from a random per-file four-byte prefix and the chunk index. Authenticated additional data binds the chunk to the transfer ID, total plaintext length, chunk count, whole-file SHA-256, chunk index, and chunk plaintext length. Each ciphertext chunk includes its own 16-byte authentication tag.

Receivers authenticate individual chunks before writing plaintext into a mode-0600 partial download. A sidecar resume record stores the transfer identity and completed-chunk bitmap. After restart, matching resume state is reloaded and only missing chunks are requested. After all chunks arrive, the client computes the full SHA-256 from disk, verifies the expected digest and length, then renames the partial file into Downloads. A corrupt or mismatched resume record is not trusted. The v2 P2P receive path remains available for older offers and retains its whole-file buffering behavior; new Matrix-message transfers remain v2.

Provider discovery can return multiple providers. The scheduler maintains up to four concurrent request batches per transfer, with each active batch assigned to a different provider and containing at most four chunks. Requests are assigned only to missing, non-in-flight chunks. A failed provider is removed from that transfer's candidate list; outstanding requests to that peer are ignored and their chunks are reassigned to remaining providers. Already authenticated chunks remain on disk.

## P2P-to-Matrix fallback

When the receiver exhausts provider discovery retries or all providers fail, it posts a `THEMATRIX_P2P_FALLBACK/1 REQUEST <transfer-id>` control message to the encrypted Matrix room. The control message is accepted only from a locally authorized room member and is hidden from the ordinary chat timeline. Requests are replayed from room history so a sender that was offline can respond after reconnecting.

A sender fulfills a request only when its local provider registry still contains that transfer ID and encrypted snapshot. The sender reconstructs plaintext into a temporary owner-only directory, authenticates each v3 chunk (or authenticates the legacy v2 whole-file ciphertext), verifies the complete plaintext SHA-256, and then re-encrypts it using the existing Matrix v2 transfer format. The Matrix manifest reuses the original transfer ID so the receiver's normal Matrix packet receiver can complete the fallback without creating a second logical transfer.

Legacy v2/v3 Matrix media fallback remains capped at 512 MiB. The receiver does not request Matrix fallback for larger legacy files, and the sender checks the cap again before reconstructing plaintext. A fallback handoff is recorded locally so room-history replay does not restart a failed P2P attempt after a restart. The transfer can only be fulfilled while the sender retains the original provider snapshot; otherwise the sender reports a local fallback failure.

P2P v4 also supports Matrix recovery up to the same 512 MiB ceiling, but does not reconstruct plaintext or downgrade to shared room keys. The sender forwards the original recipient-encrypted v4 manifest and original authenticated ciphertext chunks in bounded 16-chunk Matrix batches. A recipient must unwrap the envelope addressed to its own libp2p Peer ID before accepting any recovery chunk; a device without an envelope is not authorized to recover the transfer.

## Relay service resource policy

Relay-client behavior is always available. Circuit Relay v2 server behavior is independently configured for Matrix-connected and offline startup. Matrix-connected relay serving is disabled by default; offline P2P relay serving is enabled by default. To adjust either mode, edit the executable-adjacent `config.toml`:

```toml
[relay]
server_enabled = true
offline_server_enabled = true
require_room_members = true
```

The `server_enabled` setting controls whether relay requests are accepted during Matrix-connected P2P sessions; `offline_server_enabled` pre-arms bounded Relay v2 capacity so an existing worker can transition offline without rebuilding its Swarm or dropping established connections. A runtime admission gate refuses reservation and circuit requests while Matrix is attached if `server_enabled` is false, then enables the pre-armed behaviour after the offline transition. The same `[relay]` table controls reservations, circuits, duration, byte budgets, and per-peer request rates. Its generated comments document each field and default. Current defaults are 128 reservations total, one reservation per peer, 32 simultaneous circuits total, four circuits per peer, a one-hour maximum circuit duration, a 64 GiB per-circuit byte budget, and 30-per-minute application reservation and circuit rate guards. The application rate guards are layered on top of libp2p's built-in peer/IP limiters; the 30-per-minute defaults do not tighten the library's built-in 30-per-two-minutes peer ceiling. A zero reservation/circuit count disables that capacity; a zero `max_circuit_bytes` disables the per-circuit byte counter. The application validates the configuration at startup.

Circuit Relay v2 still has no Matrix-specific per-reservation authorization callback, so an allow-list connection behaviour is installed for the lifetime of the Swarm. In Matrix-connected mode it is reconciled from the freshly verified selected-room membership snapshot and explicit locally added bootstrap peers. In offline mode it reuses explicit bootstraps and previously verified members of the cached selected room even after their signed announcement leases expire. This override preserves availability but cannot detect a member who left while the node was offline; the next Matrix snapshot reconciles that state. Local blocks remain authoritative in both modes.

A local `ReservationReqDenied { status: ResourceLimitExceeded }` event is generated when libp2p rejects an inbound reservation because the per-peer reservation threshold, global reservation count, or a reservation rate limiter is exceeded. The event does not identify which of those limits fired. TheMatrix now logs the configured limits and observed active-reservation count beside this event to make that distinction easier to investigate. A remote `Reservation(ResourceLimitExceeded)` listener close is the upstream server refusing this node's reservation; the client applies per-relay exponential backoff rather than rapidly retrying it.

## Offline P2P transition and service operation

Switching an authenticated session to offline P2P detaches Matrix synchronization from the existing DHT worker; it does not create a second Swarm or intentionally close established peer connections and upstream relay reservations. Matrix shutdown runs outside the libp2p event loop so SDK store/crypto cleanup cannot pause network event processing. The selected room ID, previously verified peer identities, encrypted provider catalogue, and local block decisions remain in the peer directory. On Matrix reconnection, the new controller attaches to the existing worker and applies a fresh authoritative room snapshot; peers no longer present are revoked.

Cached room membership deliberately outlives the signed announcement lease while Matrix is detached. This is a local offline availability rule, not a claim that remote membership remains current. An offline node cannot observe remote departures or signed withdrawals until it reconnects. Local block decisions always win.

Cached peer startup and inventory-probe dials share the configured `network.max_idle_room_peer_connections` working-set limit. Peers outside the current working set remain in the persistent directory and are eligible for fair, backoff-controlled reconnection when a slot is available. A direct address is not sufficient evidence that a peer is a relay: cached relay announcements are used only as a candidate hint, and the remote Identify protocol list must also advertise the Circuit Relay v2 HOP protocol before the peer is enrolled as an upstream relay.

Live room seed inventory is requested over authenticated libp2p request-response from currently authorized peers. A file registered in the local provider catalogue is reported immediately when it is locally servable; Kademlia provider publication is an additional swarm-wide discovery mechanism, not a prerequisite for a directly connected room member to see the live seed.

To operate a machine as a node without keeping the desktop/TUI open, start `thematrix --offline-service`. It restores the cached selected room and provider snapshots, serves as a relay when `relay.offline_server_enabled` is true, and continues automatic seeding until it receives Ctrl+C. Desktop and TUI shutdown still stops the local worker when their last UI session closes.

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
| `GET` | `/v1/relay-directory?since={revision}` | Retrieve the full paginated authoritative snapshot; the legacy scalar hint is accepted but not used to filter independent origins |
| `POST` | `/v1/relay-directory/sync` | Request the full room-scoped paginated snapshot with JSON `room_id` and an optional legacy scalar hint |

The client requests paginated snapshots from connected authorized room peers and follows each page using a content-derived snapshot ID. If the directory changes mid-pagination, the server returns HTTP 409 and the client restarts from the first page rather than mixing different revisions. Each origin announcement carries a signed per-device sequence token; the receiver compares it only with the locally retained revision for that origin. Signed withdrawals are persisted as bounded room-scoped tombstones, forwarded in later directory pages, and applied only after validating the origin signature and matching the origin Peer ID and Matrix user ID against the receiver's own selected-room membership mapping. Kademlia routing-table refresh runs periodically when bootstrap peers are known.

A scalar `since` timestamp cannot represent independent sequence watermarks from hundreds or thousands of origin peers. The API accepts it for compatibility but returns the authoritative full paginated snapshot; clients perform idempotent per-origin revision comparisons. Health measurements remain local observations and are not trusted merely because a forwarding peer reports them.

The directory is bounded to 16,384 live relay records and 16,384 retained tombstones per room, served in pages of at most 64 records and 64 tombstones. HTTP request and response sizes, stream concurrency, and request timeouts remain bounded. The local Kademlia provider-key cache is independently bounded by `network.max_kademlia_provided_keys`; durable provider metadata and direct room inventory remain separate. Expired records and tombstones are pruned. Offline mode can use the existing locally cached room authorization, but it does not turn stale cached announcements into fresh signed directory entries. Matrix reconnect reconciles the cache against current membership.

Example HTTP request message sent inside a libp2p stream:

```http
GET /v1/relay-directory HTTP/1.1
Host: thematrix-p2p
Connection: close
Content-Length: 0
```

This is HTTP/1.1 carried inside a private libp2p protocol, not a conventional browser-facing HTTP service. Applications that need a local management endpoint should use a separately authenticated localhost adapter rather than exposing the peer transport.

## Distributed relay topology

Relay serving and relay use are separate roles. A peer advertises the signed `relay` capability only when its local Circuit Relay v2 server is enabled. Matrix-attached clients use that capability to identify eligible upstream relays; ordinary room peers are not repeatedly probed for reservations when they have not opted into relay serving. Explicitly added bootstrap peers can still be enrolled through the operator-managed manual direct-address path.

Each client can hold up to four upstream reservations by default (`relay.max_client_reservations`) and publishes up to three accepted relay routes in its signed Matrix discovery announcement (`relay.max_announced_relays`). Both settings accept 0..=16; the advertised-route limit cannot exceed the reservation limit. Setting either to zero disables that part of the topology. Reservations are made to distinct authorized room peers. A peer that accepts a reservation becomes one of the routes other members can use to reach this client.

The route list is ordered primary-first and contains full Circuit Relay v2 multiaddresses in the form `/p2p/<relay-peer-id>/p2p-circuit/p2p/<destination-peer-id>`. The list is carried inside the existing signed discovery envelope, so no new Matrix event format or protocol-version change is required. Its addresses are covered by the peer signature and remain subject to the existing room-membership, sender-binding, lease-expiry, block, and multiaddress validation rules.

Relay balancing keeps reachability health as its first gate, then ranks eligible relays by signed capacity pressure, a locally observed relayed-transfer throughput sample, RTT, and finally Peer ID. Capacity pressure combines active reservations and active circuits, weighting circuits more heavily because they represent current forwarding work. A fresh report that shows no remaining reservation or circuit capacity prevents a new upstream reservation from being requested; it does not invalidate a reservation already in use. Older, missing, malformed, or stale reports are ignored and the previous health/RTT selection remains available.

Relay servers include an optional capacity snapshot as a versioned entry in the existing signed v1 capabilities list. It advertises configured reservation/circuit limits, observed active counters, and its sample time; it is refreshed every 60 seconds when relay serving is enabled. Keeping the telemetry inside the existing capabilities field preserves the original signed payload shape, so older v1 verifiers can authenticate the announcement and ignore the unknown capability. Updated clients decode the snapshot separately from negotiated application capabilities. Counters are event-observed lower bounds, not an authoritative accounting interface: libp2p does not report aggregate forwarded bytes, and event delivery can be incomplete. The peer signature authenticates who made the claim, not whether a remote operator is honest. Snapshots are discarded for balancing after 120 seconds.

Successful file-transfer responses received over a known relayed connection update a five-minute exponentially smoothed throughput sample for that relay path. This is end-to-end throughput observed by the client, not a relay server's global bandwidth or per-circuit byte counter. It supplements the relay's reservation/circuit pressure rather than replacing it. Peer health, RTT, and Peer ID continue to provide deterministic fallback ordering whenever a sample is unavailable.

Desktop keeps the initial public IPv4 dial candidate during relay reconciliation until AutoNAT verifies a direct route or reports Private. The candidate is a possible route, not proof of reachability. When no candidate, unexpired direct fallback or accepted relay circuit remains, Desktop pauses signed discovery announcements, including periodic and invitation refreshes. Publication resumes when a route becomes available. Previous signed routes may remain cached until their lease expires. A private peer without a route may have to wait for a relay before other devices learn its identity and PQC key.

An empty address list is still valid for a signed shutdown withdrawal. Temporary route loss does not withdraw room membership. Mobile peers send [signed admission](matrix-peer-discovery.md#route-publication-and-mobile-admission) with the PQC key and no address field. Receivers also verify historical signed empty announcements.

The worker refreshes this ordering periodically and immediately reconciles after a reservation is accepted, expires, closes, or AutoNAT changes the local reachability classification. Loss of the primary therefore promotes an already-reserved standby and republishes the new ordered route set without requiring a restart. Direct addresses remain preferred: peers attempt ordinary TCP/QUIC connectivity first, and DCUtR can upgrade an established relay circuit to a direct path. Relay routes are transport fallbacks, not file replicas.

## Process-level transport integration tests

The `tests/p2p_process.rs` integration suite starts its helper peers as separate child OS processes. Each process creates its own Tokio runtime, libp2p identity, TCP/QUIC listeners, relay client, AutoNAT, Identify, and DCUtR behaviours. The parent test coordinates peers through line-delimited JSON on their standard input/output; no shared in-memory Swarm instances are used.

The suite currently verifies:

- **Direct QUIC:** one process dials another process using its UDP `/quic-v1` listener and verifies the established connection used the QUIC multiaddress.
- **IPv6 QUIC:** independent processes bind `::1` and establish a direct QUIC session over IPv6.
- **Multi-chunk authenticated request/response:** the QUIC process test exchanges three AES-256-GCM chunks using the v3 nonce and associated-data layout, decrypts them in the receiving process, checks the complete plaintext SHA-256, and verifies that modified ciphertext is rejected. The process fixture validates the v3 wire/crypto contract but does not invoke the desktop application's production file-offer and disk-resume orchestration end to end.
- **Provider restart:** a separate provider process is stopped and restarted with the same persisted test identity; a new process discovers the re-announced Kademlia provider record.
- **Relay reservations:** a separate relay-server process accepts a Circuit Relay v2 reservation from a private peer process.
- **Relayed connectivity:** a third process dials the reserved peer through the relay address and verifies the established connection is relayed.
- **Relayed data path:** a third process dials the reserved peer through the relay and completes a file-transfer request/response over the circuit. This loopback test does not require an AutoNAT server to be discoverable; DCUtR direct-upgrade is exercised separately in the dual-LAN cone-NAT scenario.

A second CI scenario builds Linux router and peer images and creates three isolated Docker bridge networks: a shared WAN plus two separate private LANs. Each private LAN has its own router container with IP forwarding, stateful forwarding rules, and outbound masquerading. Two peer containers use their respective router as the default gateway, reserve through a third relay-server process on the WAN, and are initially connected through the relay circuit. A separate WAN-side checker and an unconnected direct-probe process verify that each private peer advertises its private-LAN listener address and that a fresh WAN dial to that private address fails. The probe process installs explicit routes for each private subnet through the corresponding router's WAN interface, so the checks traverse the NAT routers rather than Docker host routes. After that isolation assertion, the fixture installs narrow TCP DNAT pinholes for the WAN ports observed on each peer's outbound connections, forwarding only those candidate ports to the corresponding private TCP listener. This models endpoint-independent cone-NAT mapping/filtering for the DCUtR exercise; it is not a claim that plain Linux MASQUERADE alone implements a full-cone NAT. The test verifies relay reservations and relayed connectivity, then checks that DCUtR upgrades the connection to a direct transport and that a /thematrix/file-transfer/3 request/response succeeds over the upgraded path. AutoNAT behaviours are enabled and exercised, but AutoNAT v1's inferred status is not treated as the authoritative NAT-isolation assertion.

This is an actual multi-network router/firewall topology inside the CI runner, not just loopback, with explicit test-fixture pinholes for a cone-NAT policy. A second NAT test deliberately omits inbound mappings and verifies that direct upgrade is not assumed to succeed and the existing relay path still carries a request/response. This exercises restrictive filtering, not a standards-complete symmetric-NAT emulator. The suite still does not model real carrier-grade NAT, every endpoint-dependent/symmetric mapping algorithm, IPv6 firewall policy, consumer-router quirks, or ISP-level filtering; those require external-network or additional topology coverage.

The existing three-swarm TCP test still exercises the application's authenticated chunk request/response handling and multi-provider reconstruction in one process. The new process tests intentionally focus on transport interoperability rather than duplicating the file-transfer fixture.

## Remaining transport verification

The current automated transport suite covers independent OS processes, IPv4 and IPv6 QUIC connectivity, multi-chunk QUIC request/response, Circuit Relay v2 reservation and relayed dialing, provider re-announcement with a stable identity after process restart, WAN-side private-address reachability rejection, a cone-NAT DCUtR upgrade, restrictive-NAT relay fallback, and the existing three-swarm authenticated TCP chunk-transfer test. A full production v3 encrypted file transfer across separate OS processes and QUIC remains release verification, as do true symmetric-NAT/CGNAT/consumer-router combinations. The manual topology verification matrix below remains required before release.

## Automated tests and multi-node verification

The unit tests cover:
- malformed multiaddress rejection;
- bounded exponential retry delay;
- durable block decisions and suppression of re-announced blocked peers;
- a three-peer peer-directory topology with multiple bootstrap candidates;
- cache persistence across reload;
- signed announcement capability intersection and sender binding.

The peer-directory unit tests exercise policy and cache logic. The separate integration suite covers real sockets, child processes, a Linux NAT topology, relay reservations, and DCUtR. Before release, run the following additional manual multi-node matrix with at least three independent TheMatrix installations in the same encrypted room:

1. Start three nodes and verify that each discovers the other two and Kademlia bootstraps through more than one candidate.
2. Disconnect Matrix sync on one already-running node while leaving libp2p networking available; verify existing P2P connections and transfers continue.
3. Restart a node with its `libp2p-identity.key` and `peer-directory.json`; verify its Peer ID remains stable and cached peers are redialed.
4. Block one peer, restart the client, and verify it remains blocked even after the room history is replayed.
5. Test direct TCP/QUIC, relay fallback, and DCUtR on separate NAT topologies; verify that an unavailable peer does not prevent connections through other bootstrap peers.
6. Withdraw one peer and confirm other peers remove its stale address while retaining other routing candidates.

The existing GitHub CI pipeline runs formatting, all-target compilation, unit tests, and Clippy. The manual topology checks above remain necessary for transport-level validation.


## Offline room-seed inventory

When Matrix is unavailable, offline P2P restores the last selected room and the peer identities whose signed Matrix announcements were previously verified for that room. In this mode, cached membership remains usable beyond the announcement's 15-minute lease so peers can continue browsing actually served libp2p seeds, discovering Kademlia providers, downloading from multiple seeders, and automatically seeding completed downloads.

This is a deliberate offline availability override, not a lease renewal: the cached record retains its original signed issue and expiry times. The override applies only to the persisted selected room and its previously verified peer identities. A local block always wins and prevents inventory access and file transfer immediately. When Matrix reconnects, the selected-room membership snapshot becomes authoritative again; peers no longer in that room are removed, and fresh announcements renew leases. Selecting a different room does not carry the previous room's cached membership forward.

The inventory contains files currently registered as libp2p providers and exposed by the live seed-inventory protocol, not files merely mentioned in Matrix room history. Inventory responses are paginated; downloads can combine multiple room seeders and continue using Kademlia provider discovery. Verified completed downloads remain registered for automatic seeding.

For compatibility, peer-cache entries written before the room ID, Matrix sender, and signed room-expiry fields existed cannot safely be treated as members of a selected room. They remain fail-closed for offline room inventory until a Matrix-connected room snapshot repopulates their verified room binding.


## Large-swarm protocol state

The relay directory is room-scoped, capped at 16,384 live records and returned in pages of up to 64 records. Peer-originated announcement revisions are carried inside the original signed discovery envelope at nanosecond resolution. Signed withdrawals are retained as bounded tombstones so other authorized peers can remove stale relay routes even when their pages are fetched later. The receiver verifies the origin signature and matches the Peer ID and Matrix user ID against its own current selected-room membership before applying either an announcement or withdrawal. The normal CI suite tests directory pagination beyond 256 entries; the opt-in local load test also measures synthetic 4K+ page serialization.
