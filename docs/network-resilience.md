# Network resilience and peer operations

This document describes the network-management work layered on the signed Matrix discovery protocol.

## Discovery and recovery model

Matrix encrypted-room events remain the rendezvous/control plane. libp2p remains the P2P transport and Kademlia remains the provider/routing protocol.

The DHT worker keeps a local `peer-directory.json` cache containing:
- validated Peer IDs and full libp2p multiaddresses;
- first/last-seen and announcement-expiry timestamps;
- last successful connection time and observed connection-establishment latency;
- consecutive connection failures and the next retry time;
- local trust state (`unknown`, `trusted`, or `blocked`).

The cache is bounded to 2,000 peer records and 16 addresses per peer. Address records must parse as libp2p multiaddresses and end with the Peer ID they claim to identify. Cache writes use a temporary file followed by an atomic rename; Unix permissions are restricted to owner read/write.

The DHT worker restores unexpired addresses when it starts. While the worker remains running, loss of Matrix sync does not stop the libp2p swarm: existing connections and cached peer retries continue independently. When Matrix sync resumes, signed announcements refresh addresses and signed withdrawals remove unblocked peers. A blocked peer's policy record is retained across withdrawals and restarts.

**Startup limitation:** Matrix login and room selection are still required before the DHT worker starts. The cache does not currently provide a fully Matrix-independent cold start. If Matrix is unavailable before room selection, use a future offline/bootstrap-only startup workflow; that is not part of this change.

## Reconnection and multi-peer bootstrap

Disconnected peers are retried with bounded exponential backoff (starting at five seconds and capped at five minutes), plus deterministic per-peer jitter. A successful dial is temporarily marked in-flight to prevent repeated dials on every retry tick. Outgoing dial errors and final connection closures update the retry schedule.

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

Matrix v2 remains capped at 512 MiB. The receiver does not request Matrix fallback for larger files, and the sender checks the cap again before reconstruction. A fallback handoff is recorded locally so room-history replay does not restart the failed P2P attempt after a restart. The transfer can only be fulfilled while the sender retains the original provider snapshot; otherwise the sender reports a local fallback failure.

## Relay service resource policy

Relay-client behavior is always available. Acting as a Circuit Relay v2 server is disabled by default because the protocol does not authenticate relayed peers against Matrix room membership. Set `THEMATRIX_RELAY_SERVER=true` to enable relay serving.

Default relay-server settings are 32 reservations total, one reservation per peer, eight concurrent circuits total, two circuits per peer, a one-hour maximum circuit duration, and a 64 GiB per-circuit byte budget. The following environment variables configure those limits:

- `THEMATRIX_RELAY_MAX_RESERVATIONS`
- `THEMATRIX_RELAY_MAX_RESERVATIONS_PER_PEER`
- `THEMATRIX_RELAY_MAX_CIRCUITS`
- `THEMATRIX_RELAY_MAX_CIRCUITS_PER_PEER`
- `THEMATRIX_RELAY_MAX_CIRCUIT_SECONDS`
- `THEMATRIX_RELAY_MAX_CIRCUIT_BYTES` (zero disables the byte counter)

The byte budget applies per circuit, not to aggregate interface traffic. It is resource management, not peer authentication or a global bandwidth quota.

## Process-level transport integration tests

The `tests/p2p_process.rs` integration suite starts its helper peers as separate child OS processes. Each process creates its own Tokio runtime, libp2p identity, TCP/QUIC listeners, relay client, AutoNAT, Identify, and DCUtR behaviours. The parent test coordinates peers through line-delimited JSON on their standard input/output; no shared in-memory Swarm instances are used.

The suite currently verifies:

- **Direct QUIC:** one process dials another process using its UDP `/quic-v1` listener and verifies the established connection used the QUIC multiaddress.
- **Relay reservations:** a separate relay-server process accepts a Circuit Relay v2 reservation from a private peer process.
- **Relayed connectivity:** a third process dials the reserved peer through the relay address and verifies the established connection is relayed.
- **DCUtR negotiation:** both endpoint processes run the same DCUtR and Identify behaviours as the application and report the hole-punch result for the relay-established connection.

A second CI scenario builds Linux router and peer images and creates three isolated Docker bridge networks: a shared WAN plus two separate private LANs. Each private LAN has its own router container with IP forwarding, stateful forwarding rules, and outbound masquerading. Two peer containers use their respective router as the default gateway, reserve through a third relay-server process on the WAN, and are initially connected through the relay circuit. A separate WAN-side checker, relay, peer, and direct-probe processes verify that the private peer advertises its private-LAN listener address and that a fresh direct dial to that address from the WAN fails. The unconnected probe process installs explicit routes for each private subnet through the corresponding router's WAN interface, ensuring the probe traverses the NAT router rather than taking a host route between Docker bridges; unsolicited WAN-to-LAN traffic is rejected by the router's stateful firewall while return traffic for outbound connections is allowed. Keeping the probe process separate from the Identify checker ensures the reachability test is not short-circuited by an already-established connection. The test also verifies that relay reservations and relayed connectivity succeed and that DCUtR upgrades the connection to a direct transport. AutoNAT behaviours are enabled and exercised, but the test deliberately does not treat AutoNAT v1's inferred status as the authoritative NAT-isolation assertion. The test then sends a /thematrix/file-transfer/3 request/response over the upgraded path.

This is an actual multi-network, stateful-NAT topology inside the CI runner, not just loopback. It provides repeatable coverage of the tested Linux NAT mapping/filtering policy. It does not claim to model every consumer router, endpoint-dependent/symmetric mapping policy, carrier-grade NAT, IPv6 firewall behavior, or ISP-level filtering. Those cases still require external-network or additional NAT-matrix coverage.

The existing three-swarm TCP test still exercises the application's authenticated chunk request/response handling and multi-provider reconstruction in one process. The new process tests intentionally focus on transport interoperability rather than duplicating the file-transfer fixture.

## Remaining transport verification

The current automated transport suite covers independent OS processes, QUIC request/response negotiation, Circuit Relay v2 reservation and relayed dialing, WAN-side private-address reachability rejection, a dual-LAN stateful-NAT DCUtR upgrade, and the existing three-swarm authenticated TCP chunk-transfer test. Kademlia provider-record propagation after process restart, QUIC file transfer across separate networks, and additional symmetric-NAT/CGNAT/consumer-router combinations remain release verification items. The manual topology verification matrix below remains required before release.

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
