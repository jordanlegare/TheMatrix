# TheMatrix

TheMatrix is an experimental Rust desktop application for sharing files through end-to-end encrypted Matrix rooms. Its Iced desktop UI uses the Matrix Rust SDK for login, room membership, chat, synchronization, and room encryption. A libp2p overlay provides peer discovery and an optional peer-to-peer file-data path.

> **Project status: alpha prototype.** The application and its network protocol are still evolving. The repository has unit tests, but there is no automated multi-device interoperability suite or independent security audit. Do not rely on it for high-value or highly sensitive data.

## What is implemented

- Matrix username/password login, local session restoration, and the Matrix SDK SQLite crypto store.
- Creation of a private encrypted Matrix room or joining an existing room by ID or alias.
- Text chat, a room member list, and a recent-message timeline.
- Local sender authorization, a confirmation step before sending an invitation, and a confirmation step before sharing a file.
- Automatic acceptance of incoming Matrix room invitations. The client retries a failed join up to eight times with increasing delays, then switches the active chat to the newly joined room.
- Per-file AES-256-GCM encryption in one authenticated operation, followed by 24 KiB transport chunks and receiver-side integrity checks.
- An opt-in automatic-download setting. It is off on a fresh installation and the preference is saved locally.
- Automatic startup of the libp2p discovery worker after a room is selected.
- Kademlia provider discovery, TCP and QUIC transports, AutoNAT reachability checks, Circuit Relay v2, and DCUtR hole punching.
- A selectable Matrix room ID field and a selectable field showing the current libp2p bootstrap address.

The application presents one active Matrix room at a time. A restored Matrix session does not restore the selected room; select or join a room after signing in. Previous room memberships remain joined when the active room changes.

## How file sharing works

Matrix is used for room communication, transfer offers, and peer-address announcements. File bytes use one of two paths, selected when the sender shares the file.

### Matrix file transfer

When the sender's DHT worker is unavailable or has no connected libp2p peer at the time of sharing, the sender posts an encrypted manifest and ciphertext slices as Matrix room messages. The complete file is encrypted once with AES-256-GCM before it is split into 24 KiB transport packets; those packets are not independently encrypted. The receiving client reassembles the ciphertext, authenticates and decrypts the complete file once, verifies the plaintext length and SHA-256 digest, and only then writes it to Downloads. The receiving client processes those packets only when automatic downloads are enabled and the sender is in that installation's local sender allow-list. New sends use protocol v2. Matrix protocol-v1 transfers that were already in progress remain supported by the legacy receive path.

### Peer-to-peer file transfer

When the sender's DHT worker has a libp2p peer connection at the time of sharing, the sender:

1. Reads and validates the source file and computes its plaintext SHA-256 digest.
2. Encrypts the complete file in one AES-256-GCM operation. The 12-byte nonce is unique to the file; one 16-byte authentication tag is appended to the ciphertext.
3. Writes the immutable ciphertext stream into the local **shared-files** directory.
4. Advertises the plaintext digest as a Kademlia provider and posts a v2 transfer manifest to the encrypted Matrix room. The manifest carries the transfer ID, filename, plaintext and ciphertext byte counts, ciphertext chunk count, plaintext digest, AES key, file nonce, and random transfer capability.

A receiving client processes the P2P offer only when automatic downloads are enabled and the Matrix sender is authorized locally. It looks up the digest in Kademlia, then requests 24 KiB slices of the already-encrypted file from a provider over an authenticated, encrypted libp2p connection. TCP connections use Noise; QUIC uses its transport security. These transport slices are reassembled before a single AES-256-GCM authentication/decryption operation. The receiver then checks the plaintext length and SHA-256 digest, and only then saves the verified result to the operating-system Downloads directory under **TheMatrix**. The libp2p file-transfer protocol and Kademlia provider namespace are versioned for v2 so old peers cannot interpret ciphertext slices as independently encrypted chunks.

**Important routing limitation:** the choice is made when the sender shares the file. If a P2P offer is sent, TheMatrix does not automatically retransmit the file through Matrix when provider discovery or P2P delivery later fails. Provider discovery is retried when no provider is found, and the worker can try another discovered provider, but there is no P2P-to-Matrix fallback for that offer. The Matrix chunk path is used when the sender has no connected libp2p peer at share time or the DHT worker could not start.

P2P offers are replayed from the encrypted Matrix room history when a client starts its DHT worker. The client scans the most recent 25 history pages (up to 2,500 room events), accepts only v2 offers from locally authorized senders, and queues each transfer ID once per replay. Automatic downloads must be enabled for replay and processing. After a file has been authenticated and saved successfully, its transfer ID is recorded in **completed-p2p-transfers.json** in the local application-data directory; replayed offers already in that journal are skipped. The journal contains transfer IDs only, not file keys or file contents. If the app is terminated during a download, the next launch retries the offer from the beginning; partial byte-level progress is not resumed. Offers older than the scanned history window are not rediscovered.

### File format and limits

- Maximum plaintext file size: **512 MiB**.
- AES-256-GCM runs once over the complete plaintext file, producing one ciphertext stream and one 16-byte authentication tag.
- Each file has one random 12-byte nonce. The transfer-specific authenticated additional data binds the protocol version, transfer ID, plaintext and ciphertext lengths, transport chunk count, and plaintext SHA-256 digest.
- The resulting ciphertext (including its final authentication tag) is split into **24 KiB transport chunks**. Transport chunks are not separate AES-GCM messages and do not each carry a separate tag.
- The receiver reassembles the full ciphertext, authenticates/decrypts it once, checks the plaintext byte count and SHA-256 digest, and only then atomically moves the verified temporary file into Downloads.
- New Matrix and libp2p sends use protocol v2. The Matrix receive path still accepts in-flight protocol-v1 Matrix packets; new clients do not interpret old protocol-v1 P2P offers as v2 offers.
- If the destination filename already exists, the receiver appends the first 12 characters of the file digest rather than overwriting the existing file.

The sender reads the complete source file into memory and encrypts it in place before sending. A P2P provider serves ciphertext slices from the immutable encrypted disk snapshot. The receiver allocates one contiguous ciphertext buffer lazily on the first chunk and copies later transport slices directly to their final offsets; it does not retain a second vector of per-chunk buffers or flatten those buffers into another full-file allocation. Once complete, that same buffer is authenticated/decrypted in place and checked against the plaintext length and SHA-256 digest before saving. This avoids a separate AES-GCM operation for every 24 KiB transport chunk and avoids doubling receive-buffer memory, but it is not yet a streaming-to-disk pipeline: a maximum-size transfer still requires roughly one full-file receive buffer in memory. P2P transfers are requested in small sequential batches; transfers cannot currently resume after an interruption.

## Matrix rooms, members, and invitations

The sign-in window defaults to **https://matrix.org**, but the homeserver URL can be changed. After signing in, create an encrypted room or enter a room ID or alias to join an existing room. The chat window shows the active room ID, active and invited members, chat messages, and file-share summaries. The searchable, sortable client panel distinguishes Matrix membership (joined/invited), Matrix presence (online/unavailable/offline/unknown), local sender authorization, and libp2p peer connectivity. Matrix presence is shown as unknown until the server supplies presence data; it is not inferred from room membership. The P2P indicator is based on a peer address announced by that Matrix user and an active libp2p connection to that peer. The timeline loads the latest 50 room messages initially and retains up to 500 entries in the running UI.

The room-access controls have two actions:

- **Allow as sender (local)** adds a Matrix user ID to this installation's local sender allow-list. It does not invite the user to the room.
- **Allow + invite** asks for confirmation, sends an invitation when the account is neither already invited nor already joined, and adds the user to the local allow-list.

The local allow-list is not synchronized between installations. Joined room members are automatically added to each connected TheMatrix client's allow-list; invitees are not trusted by this mechanism until they join. Incoming invitations addressed to the signed-in account are automatically accepted by the application, with up to eight join attempts. A successful automatic join switches the active chat to that room. Pre-invitation encrypted history is not shared automatically; future room messages remain end-to-end encrypted.

The **Automatically download verified files** checkbox is off for a new installation and its setting persists in **auto-download.json**. When enabled, packets from locally authorized senders are processed automatically; there is no per-file receive approval dialog. Disabling it stops local file-packet processing and clears incomplete Matrix transfers, but it does not prevent the Matrix SDK from synchronizing encrypted room events to the device.

## NAT traversal and libp2p discovery

The libp2p worker starts automatically after the application creates or joins a room. It uses a room-scoped discovery overlay: Matrix room messages introduce peers and addresses, and Kademlia discovers file providers among the connected peers. The repository does not configure a separate, global public Kademlia bootstrap service.

Kademlia starts in client mode. It promotes to server mode after connecting to a peer announced in the room, after AutoNAT confirms public reachability, after a relay reservation is accepted, or after a five-minute fallback timer when no bootstrap peer connects. The mode change alone does not make a node reachable: provider records are published only when the node has a verified public address or an accepted relay route.

### Listener and firewall ports

The current application starts the worker on **port 4001** and binds IPv4 listeners:

| Transport | Listener | Purpose |
|---|---|---|
| TCP | **TCP 4001** | libp2p TCP connections |
| QUIC | **UDP 4001** | libp2p QUIC connections |

The port is currently selected by the application as a fixed default; there is no port setting in the desktop UI. The relay uses these same listeners and does not require a separate relay port.

To make a node directly reachable or allow it to act as a public relay, permit and, when behind a router, forward **both TCP 4001 and UDP 4001** to that machine. Clients using another room member's relay do not need their own inbound port forwarding. The current listeners bind IPv4 only; an IPv6-only host is not currently a supported direct listener or relay endpoint.

### Reachability and relay behavior

The NAT strategy uses several libp2p behaviours:

1. **Initial candidate:** the worker queries the IPv4 endpoint at api4.ipify.org and publishes the resulting address as an unverified dial candidate. Other room members can try it, but this lookup is not proof that the address is reachable.
2. **Identify and AutoNAT:** Identify supplies observed-address information. The worker asks AutoNAT to probe candidate addresses. Only an AutoNAT result of public reachability is announced as a verified direct address. A private result withdraws the direct announcement and allows an accepted relay address to be advertised instead.
3. **Circuit Relay v2:** each node includes relay client and relay server behaviours. A node that is reachable on its listener can accept relay reservations; a private node can request a reservation through a directly reachable room peer. Once a reservation is accepted, the client publishes its relayed multiaddress to the encrypted room.
4. **DCUtR:** after peers connect through a relay, libp2p attempts a coordinated hole punch to establish a direct connection. If that attempt fails, the relay connection remains the fallback path for that peer connection.

A direct address may use either TCP or QUIC. Example IPv4 multiaddresses:

~~~text
/ip4/<public-ip>/tcp/4001/p2p/<peer-id>
/ip4/<public-ip>/udp/4001/quic-v1/p2p/<peer-id>
~~~

A relayed address has this general form:

~~~text
/ip4/<relay-ip>/tcp/4001/p2p/<relay-peer-id>/p2p-circuit/p2p/<client-peer-id>
~~~

At least one online peer with a reachable IPv4 listener is needed to provide a relay path for other peers that cannot connect directly. If no reachable relay peer is available, direct connections may still work where the network permits them; otherwise the sender may use the Matrix file-transfer path if it has no libp2p peer connection when the file is shared.

### Relay limits and exposure

The built-in relay service has these configured limits:

- 32 reservations per relay node, with at most one reservation per remote peer.
- 8 concurrent circuits per relay node, with at most two circuits per remote peer.
- A maximum circuit duration of one hour.
- No per-circuit byte-count limit is configured. Circuits still expire after one hour.

Circuit Relay v2 does **not** enforce Matrix room membership. Any libp2p peer that can reach a public relay listener may request and consume its limited relay capacity. The relay has no per-circuit byte limit, so a connected peer may consume substantially more bandwidth than before. Matrix authorization controls which peers receive TheMatrix's room announcements and file offers; it is not an access-control list for the relay service. Operators should account for this public exposure and potentially unbounded bandwidth use before exposing a node.

### Peer announcements and history replay

Candidate, verified direct, and relay multiaddresses are announced as versioned messages in the encrypted Matrix room. On startup, a client scans up to 25 pages of 100 prior room events (up to 2,500 events) from locally authorized senders. For each peer ID, the newest recognized candidate, direct, relay, or **OFFLINE** announcement within that scan determines the address used by that client. Live room sync also processes new address announcements.

On orderly shutdown, the client attempts to post an **OFFLINE** marker for a previously announced peer and sends a room shutdown notice before leaving the active Matrix room. The marker is used by later history replays; it is not a guarantee that every already-running peer immediately drops a cached address.

The bootstrap-address field in the chat window displays the latest address reported by the local worker. It is a selectable text field for copying or pasting the multiaddress.

## Build and run

### Requirements

- Rust toolchain **1.96 or newer**, including Cargo.
- A Matrix account on a homeserver that supports end-to-end encrypted rooms.
- A desktop environment supported by Iced and the native file picker.
- For direct connectivity or relay service, IPv4 inbound reachability on TCP 4001 and/or UDP 4001. Clients using another peer's relay do not need inbound forwarding.

### Development build

~~~bash
git clone https://github.com/jordanlegare/TheMatrix.git
cd TheMatrix

cargo check
cargo run
~~~

Run the test and lint checks used by the repository's CI:

~~~bash
cargo fmt --all
cargo check --all-targets
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
~~~

### Release build

Matrix SDK cryptography is a large dependency. The release profile uses optimization level 1, 16 code-generation units, and disables LTO to reduce peak compiler memory use.

~~~bash
CARGO_BUILD_JOBS=1 cargo build --release
cargo run --release
~~~

If a release build is terminated while compiling a dependency, try the development build, reduce other memory use, or add swap before retrying.

### Logging

The default console filter suppresses two noisy low-level Matrix SDK targets: **matrix_sdk::http_client** and **matrix_sdk::latest_events::room_latest_events**. To include those diagnostics while troubleshooting:

~~~bash
RUST_LOG=debug cargo run
~~~

## Local application data

The application stores its data under the operating-system local application-data directory selected by the Rust dirs crate. Common locations include:

- Linux: **~/.local/share/thematrix**
- macOS: **~/Library/Application Support/thematrix**
- Windows: the current user's local application-data directory

The directory can contain:

- **matrix-store/** — Matrix SDK SQLite store and cryptographic state.
- **matrix-session.json** — saved Matrix session credentials.
- **authorized-users.json** — this installation's local sender allow-list.
- **auto-download.json** — persisted automatic-download preference.
- **libp2p-identity.key** — persistent libp2p node identity; back this file up securely if you need to retain the same Peer ID after reinstalling.
- **peer-directory.json** — cached peer addresses, connection health, retry state, and local trust/block decisions.
- **shared-files/** — immutable, encrypted P2P provider snapshots created when files are shared through libp2p.

Verified downloads are saved to the operating-system Downloads directory under **TheMatrix**. If the platform does not provide a Downloads directory, the application uses a Downloads directory under its application-data directory.

On Unix, the application attempts to set mode 0600 on session, allow-list, automatic-download, libp2p identity, peer directory, and cached P2P file data. This does not replace OS account protection, full-disk encryption, or secure backups. Protect the entire application-data directory; it contains sensitive Matrix session and cryptographic state.

## Security model and current limitations

- Matrix end-to-end encryption protects room events from the homeserver, not from room members or their eligible devices.
- The AES key and nonce prefix are included in the manifest inside the encrypted room. Every eligible room device that can read the manifest can obtain the transfer key; there is no per-recipient key envelope or per-device file-key isolation.
- Joined room members are automatically added to each installation's sender allow-list. Membership is therefore the main application-level trust decision; incoming invitations are also automatically accepted by the client.
- The allow-list and automatic-download preference are local to each installation and are not shared between clients.
- Automatic downloads have no per-transfer receive confirmation. The checkbox controls local processing, not whether encrypted room events synchronize to the device.
- The public-IP candidate lookup contacts api4.ipify.org. The returned address is also announced to the encrypted room as an unverified candidate.
- The libp2p Ed25519 identity is persisted in **libp2p-identity.key**. Deleting or losing this file creates a new Peer ID; back it up securely if identity continuity matters.
- The local **peer-directory.json** cache stores previously announced peer addresses and retry health so an already-running DHT worker can redial known peers after transient disconnects. Signed Matrix announcements refresh the cache and signed withdrawals remove unblocked peers. Expired peer records are pruned; explicit blocks persist until manually unblocked.
- The Network window shows room-announced Peer IDs, their authenticated advertised capabilities, current connection status, local bootstrap address, and peer block controls. The selected Peer ID and multiaddress fields are selectable for copy/paste. The Activity log can export a diagnostics report; it includes peer and Matrix identifiers and should be reviewed before sharing.
- Kademlia provider records are held in an in-memory store and are not durable across worker restarts.
- P2P offers are replayed from the most recent 2,500 Matrix room-history events, and successfully completed transfer IDs are recorded locally to prevent repeat downloads. A transfer interrupted before successful verification is retried from the beginning when its offer is replayed; chunk-level resume is not implemented. An offer older than the replay window cannot be rediscovered. A P2P offer that cannot be completed does not automatically switch to Matrix chunk delivery.
- P2P no longer has the former 512 MiB application cap or 1 GiB relay-circuit byte cap. Its current whole-file AES-256-GCM format is still bounded to 2^39 − 256 plaintext bits (just under 64 GiB) per transfer, as required by GCM, and the current sender/receiver buffer the complete file in memory. Actual usable file size therefore depends on available RAM; this is not yet a streaming, literally unlimited-size transfer. Removing those remaining practical limits requires a chunk-authenticated streaming format and disk-backed receive state. P2P offers survive offline periods through Matrix history replay, but an interrupted transfer restarts from the beginning rather than resuming individual chunks. The in-app transfer queue reports byte progress for Matrix chunk sends and receives and incoming P2P downloads; outgoing P2P entries only report successful offer publication, not the remote recipient's download progress. Transfer cancellation and chunk-level resume are not implemented.
- The listeners are IPv4-only and use TCP and UDP port 4001; there is no IPv6 listener or port configuration UI. On startup, the client attempts UPnP IGD port mappings for both protocols when a compatible router is discoverable. Application-created mappings use a one-hour lease, are refreshed every 30 minutes, and are removed on clean shutdown. Existing router rules are left unchanged. UPnP is best-effort: disabled or unsupported routers, host firewalls, double NAT/CGNAT, and ISP filtering can still prevent inbound connections; relay and Matrix connectivity remain available as fallbacks.
- The relay service is not restricted to Matrix room members. Its limits reduce resource exposure but do not make it a private relay.
- Drag-and-drop file selection uses native window file-drop events. Iced does not expose those events on Wayland, so use **Browse…** on Wayland desktops.
- The project has not had independent security review or automated multi-device NAT-traversal interoperability testing.

## License

The repository is licensed under [The Unlicense](LICENSE).