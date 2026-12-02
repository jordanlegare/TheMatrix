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

## Automated tests and multi-node verification

The unit tests cover:
- malformed multiaddress rejection;
- bounded exponential retry delay;
- durable block decisions and suppression of re-announced blocked peers;
- a three-peer peer-directory topology with multiple bootstrap candidates;
- cache persistence across reload;
- signed announcement capability intersection and sender binding.

These tests exercise peer-directory and protocol logic; they do not simulate actual socket connectivity, NAT mappings, Circuit Relay reservations, or DCUtR. Before release, run the following manual multi-node matrix with at least three independent TheMatrix installations in the same encrypted room:

1. Start three nodes and verify that each discovers the other two and Kademlia bootstraps through more than one candidate.
2. Disconnect Matrix sync on one already-running node while leaving libp2p networking available; verify existing P2P connections and transfers continue.
3. Restart a node with its `libp2p-identity.key` and `peer-directory.json`; verify its Peer ID remains stable and cached peers are redialed.
4. Block one peer, restart the client, and verify it remains blocked even after the room history is replayed.
5. Test direct TCP/QUIC, relay fallback, and DCUtR on separate NAT topologies; verify that an unavailable peer does not prevent connections through other bootstrap peers.
6. Withdraw one peer and confirm other peers remove its stale address while retaining other routing candidates.

The existing GitHub CI pipeline runs formatting, all-target compilation, unit tests, and Clippy. The manual topology checks above remain necessary for transport-level validation.
