# TheMatrix

TheMatrix is an experimental Rust desktop application for distributing files through encrypted Matrix rooms. The desktop UI is built with Iced. Matrix login, sync, and room encryption use the Matrix Rust SDK. The application adds per-chunk AES-256-GCM encryption and an optional libp2p Kademlia discovery overlay.

> **Status: alpha prototype, not a security-audited release.** The current implementation is useful as a codebase and protocol prototype. It has not yet had multi-device interoperability testing or an independent security review. Do not rely on it for high-value or highly sensitive data.

## Features

- Matrix username/password login with local Matrix SDK session and SQLite crypto-store persistence.
- Create an encrypted Matrix room or join an existing room and enable end-to-end encryption.
- Live room window with joined/invited member list, recent room history, and Matrix-synced chat.
- Separate sign-in, room selection, and dedicated chat windows; operation failures appear in an alert window instead of a routine status log.
- Newly joined room members are added automatically to the local sender allow-list; pending invitees are not trusted until they join.
- Explicit invitation confirmation for users who are not yet in the room; already-invited and already-joined users are detected without sending duplicate invitations.
- Incoming Matrix invitations are recognized from stripped membership events, automatically accepted with bounded retry/backoff, and opened in the chat once the invited room is fully synced; failed joins are surfaced to the user.
- Invitations do not automatically share pre-invitation encrypted history, so sending an invite does not depend on this device being verified; future room messages remain end-to-end encrypted.
- Confirmation modal before a file is sent.
- Files split into 24 KiB chunks and encrypted individually using AES-256-GCM.
- Opt-in automatic downloads controlled by an **Auto-download files shared in this room** checkbox (off by default).
- Receiver-side chunk authentication, sequence/nonce validation, final SHA-256 verification, and safe basename-only output naming.
- Asynchronous file operations, Matrix sync, and DHT worker using Tokio tasks.
- Automatic libp2p Kademlia startup after joining an encrypted Matrix room.
- Automatic NAT reachability detection with libp2p AutoNAT; public-IP lookup alone is never treated as proof of reachability.
- Circuit Relay v2 reservations through reachable room peers, with relay multiaddresses distributed through the encrypted room.
- DCUtR hole punching upgrades relayed connections to direct TCP/QUIC connections whenever the NAT mappings allow it.
- New clients replay room history to discover current direct and relayed peers without manual configuration.
- Direct or relayed libp2p request-response file delivery; encrypted Matrix file transfer remains the fallback.
- A selectable bootstrap-address field in the chat window for diagnostics and manual copying.

## Architecture

~~~text
                         Iced desktop UI
                               |
                    Tokio asynchronous tasks
                               |
              +----------------+----------------+
              |                                 |
        Matrix Rust SDK                    libp2p Kademlia
              |                                 |
      Encrypted Matrix room             Provider discovery
              |                         (file digest -> peer IDs)
       THEMATRIX/1 packets                       |
              |                          Matrix room carries
       AES-256-GCM chunks                 bootstrap announcements
              |
      Verify / reassemble / save
~~~

**Matrix is the message transport.** The Matrix SDK encrypts room events using Matrix end-to-end encryption. The application does not implement Matrix's encryption protocol itself.

**AES-256-GCM is the file-packet encryption layer.** Each file chunk is encrypted separately with an authenticated 256-bit key. The key and nonce prefix are included in the manifest, which is sent inside the encrypted Matrix room. Therefore, eligible members and devices in that room can decrypt the file; the AES layer is not intended to hide a file from its intended Matrix-room recipients.

**Kademlia is the provider-discovery overlay.** It maps a SHA-256 identifier to provider peer IDs and provider multiaddresses. When Kademlia is running, TheMatrix opens capability-checked libp2p request-response streams to those providers and downloads encrypted chunks directly. Matrix remains the encrypted control plane: it distributes the manifest, AES key, nonce prefix, and a random per-transfer capability. If Kademlia is not running, sharing uses the existing Matrix chunk-message transport.

## Requirements

- Rust toolchain 1.96 or newer, including Cargo.
- A Matrix account on a homeserver that supports end-to-end encrypted rooms.
- A desktop environment supported by Iced and the native file picker.
- At least one peer in a Matrix room must be publicly reachable to provide a Circuit Relay v2 path. A router/firewall port-forward or public IPv6 address may be required for that relay peer. Clients behind NAT do not need inbound port forwarding.

## Build and run

The release profile is intentionally configured for moderate memory use. Matrix SDK cryptography is a large dependency; enabling thin LTO with a single code-generation unit can make `matrix-sdk-crypto` compilation exceed the RAM available on desktop systems. The project therefore uses optimization level 1, 16 code-generation units, and disables LTO.

For a first build, prefer the development profile:

~~~bash
cargo check
cargo run
~~~

To build the release binary with reduced parallel build pressure:

~~~bash
CARGO_BUILD_JOBS=1 cargo build --release
~~~

If a release build is still killed by the operating system, use `cargo build` / `cargo run` without `--release`, close other memory-intensive applications, or add swap before retrying. A `SIGKILL` while rustc is compiling a dependency usually indicates a system resource limit; it is not by itself evidence of a Rust source error.


~~~bash
git clone https://github.com/jordanlegare/TheMatrix.git
cd TheMatrix

cargo fmt --all
cargo check --all-targets
cargo test --all-targets
cargo run --release
~~~

The repository includes a GitHub Actions workflow that runs formatting, compilation, tests, and Clippy on pushes to main and pull requests.

## Matrix SDK diagnostics

The default console filter omits two noisy low-level Matrix SDK targets:

- `matrix_sdk::http_client` logs HTTP failures before higher-level SDK methods can classify recoverable responses. For example, the SDK's account-data fetch helper treats a 404 for an absent account-data event as `None` ([SDK implementation](https://github.com/matrix-org/matrix-rust-sdk/blob/matrix-sdk-0.20.0/crates/matrix-sdk/src/account.rs)).
- `matrix_sdk::latest_events::room_latest_events` can report a room as unknown when its weak room reference is no longer available; that update is abandoned by the SDK ([SDK implementation](https://github.com/matrix-org/matrix-rust-sdk/blob/matrix-sdk-0.20.0/crates/matrix-sdk/src/latest_events/room_latest_events.rs)).

This filter does not disable Matrix synchronization or suppress TheMatrix's own operation failures. Failed user actions continue to produce alert windows, and a stopped Matrix sync loop is still reported by TheMatrix.

To inspect the SDK's low-level diagnostics while troubleshooting, explicitly set `RUST_LOG`, for example:

~~~bash
RUST_LOG=debug cargo run
~~~

Setting `RUST_LOG` opts out of the quiet defaults and enables the requested tracing directives.

## First-time Matrix setup

1. Launch TheMatrix. The sign-in window opens first.
2. Enter the homeserver URL, Matrix username or user ID, and password. The default homeserver URL is https://matrix.org.
3. Select **Sign in to Matrix**. After a successful login, the sign-in window closes and the room-selection window opens.
4. In the room-selection window, create a new encrypted room or enter an existing room ID or alias and select **Join room and enable E2EE**.
5. After the room is joined and its initial timeline loads, the room-selection window closes and a dedicated chat window opens.
6. Use the chat window for room conversation, member review and invitations, file sharing, and automatic downloads. Kademlia starts in the background after the room loads. The automatic-download checkbox is in the chat window and is off by default.
7. Routine operation messages are kept out of the interface. If an operation fails, TheMatrix opens an alert window with the error details.

The Matrix password field is cleared after a successful login. The SDK session is saved locally and restored at the next launch. When restoring an existing session, the application still requires you to select the room by creating or joining it in the current session.

### Authorization model

The local allow-list is stored in the application's data directory and is not synchronized between clients. Newly joined users are automatically added to it by each connected TheMatrix client; invitees remain untrusted until their membership changes to joined. This makes room membership the effective application-level approval step.

Before a send or DHT bootstrap announcement, the sender checks that every joined member is in the local allow-list. A receiver processes file-packet events only when automatic downloads are enabled and the sending Matrix user is allow-listed on that receiver.

This is not a strong per-user security boundary. Every joined room member is automatically trusted as a file sender, and every joined user's eligible devices may receive encrypted room events. Keep room membership restricted to people you intend to trust with file contents and manifest keys. The download checkbox controls local file processing; it does not prevent Matrix from syncing encrypted room events to joined devices.

## Sending and receiving files

1. Ensure all intended participants have joined the same encrypted Matrix room.
2. Start Kademlia on the sender and receiving clients. On receiving installations, enable **Automatically download verified files**.
3. Choose **Browse…** or enter a local file path, select **Share file…**, and confirm.
4. With Kademlia running, the sender caches an immutable copy under its application data directory, advertises the SHA-256 digest, and posts the encrypted manifest and transfer capability to Matrix.
5. Receiving clients that are online, joined to the room, allow the sender, and have automatic downloads enabled query Kademlia for providers. They request chunks directly from a provider over the encrypted libp2p Noise transport.
6. Each response contains AES-256-GCM-encrypted chunks. The receiver authenticates every chunk, reassembles the file, checks its byte count and SHA-256 digest, then saves it beneath **Downloads/TheMatrix**.

When Kademlia is not running on the sender, the existing Matrix chunk-message transfer remains available. P2P recipients must have Kademlia running when the offer arrives; this prototype does not yet persist and retry offers across application restarts.

The current maximum file size is **512 MiB**. The sender reads the complete source file into memory. The receiver also retains the chunks in memory until the file is complete. Transfers are sequential and cannot currently resume after an interruption.

Incoming transfers are saved automatically after verification; there is no receive-side consent modal in this prototype. Review room membership and sender authorization before using it.

If a file with the same output name already exists, the receiver appends a digest fragment to the new filename instead of overwriting the existing file.

## NAT traversal and DHT discovery

Kademlia starts automatically after a client joins or creates an encrypted Matrix room. The transport listens on TCP and QUIC using the configured DHT port (default **4001**).

The NAT strategy combines three libp2p mechanisms:

1. **AutoNAT** probes candidate addresses through connected peers. A public address is announced only after remote peers can dial it successfully; a third-party public-IP lookup is never treated as proof of reachability.
2. **Circuit Relay v2** provides a fallback path. A publicly reachable TheMatrix peer runs a bounded relay service. Clients discover those peers through the encrypted Matrix room and request relay reservations. Accepted reservations create relayed multiaddresses that are announced to other room members.
3. **DCUtR** attempts a coordinated hole punch after peers establish a relayed connection. When NAT mappings and firewalls permit it, libp2p upgrades the connection to a direct path. If hole punching fails, the relayed path remains usable.

**Identify** exchanges observed addresses and protocol support. Those observations become AutoNAT candidates rather than unverified addresses to publish. A public-IP lookup is also posted as a versioned *candidate* announcement so a first peer can be dialed; this hint is not proof of reachability. AutoNAT-verified direct announcements supersede the candidate.

A direct bootstrap address has the form:

~~~text
/ip4/<public-ip>/tcp/4001/p2p/<libp2p-peer-id>
~~~

A relayed peer address has the form:

~~~text
/ip4/<relay-ip>/tcp/4001/p2p/<relay-peer-id>/p2p-circuit/p2p/<client-peer-id>
~~~

New clients discover peers in two ways:

1. The live Matrix sync handler processes direct and relay announcements from approved room members.
2. When Kademlia starts, the client paginates backwards through existing Matrix room history. The newest direct announcement, relay announcement, or `OFFLINE` marker for each peer ID wins.

At least one peer must be publicly reachable to bootstrap a room with no existing reachable peer. That peer can be a TheMatrix installation with a public IPv6 address or a configured inbound TCP/QUIC path. Once a reachable peer advertises itself, private clients can reserve relay capacity without configuring port forwarding on their own routers.

### Relay resource and trust model

A publicly reachable TheMatrix client also exposes a Circuit Relay v2 service. The service has bounded reservations, concurrent circuits, per-peer limits, and a hard per-circuit byte ceiling. Circuit Relay v2 itself does not authenticate Matrix room membership: **other libp2p peers that can reach the relay can request and consume its limited relay capacity**. Run a public relay only on a machine/network whose operator accepts that bandwidth and exposure. Matrix authorization controls which peers receive TheMatrix DHT and file-transfer announcements; it is not a relay-server access-control list.

### Matrix fallback

Matrix remains the encrypted control plane and the reliable file-transfer fallback. The client uses direct libp2p file transfer when a direct peer connection exists, uses Circuit Relay v2 when a direct connection is not possible, and retains the existing encrypted Matrix manifest-and-chunk transport when no libp2p provider connection can be established.

When a client exits, it publishes an `OFFLINE` marker if it previously announced a direct or relayed address, sends a human-readable shutdown notice to the room, and asks the Matrix homeserver to remove its membership. This prevents future clients from treating an old address announcement as current.

The Kademlia provider key remains:

~~~text
thematrix:file:<lowercase SHA-256 hex digest>
~~~

Provider lookup is automatic: incoming P2P manifests trigger discovery. If NAT traversal cannot establish a direct or relayed provider connection, encrypted Matrix file transfer remains available.

## Cryptographic packet format

Room message bodies use a versioned prefix followed by JSON:

- THEMATRIX/1 — a transfer manifest or encrypted file chunk.
- THEMATRIX_DHT_CANDIDATE/1 — an unverified dial candidate used to bootstrap a room with no known peers.
- THEMATRIX_DHT_BOOTSTRAP/1 — an AutoNAT-verified direct address or peer withdrawal marker.
- THEMATRIX_DHT_RELAY/1 — a Circuit Relay v2 multiaddress announcement or peer withdrawal marker.

A manifest includes a transfer ID, filename, byte count, chunk count, SHA-256 digest, a randomly generated 32-byte AES key, and a 4-byte nonce prefix. Each chunk carries its transfer ID, sequence index, nonce, and base64-encoded AES-GCM ciphertext and authentication tag.

The 12-byte AES-GCM nonce is formed from the 4-byte random transfer prefix followed by the 8-byte big-endian chunk index. Associated authenticated data binds the protocol version, transfer ID, chunk index, and expected chunk count. A chunk is accepted only if its nonce matches the manifest's prefix and expected sequence. The receiver then validates the aggregate byte count and SHA-256 digest before writing the file.

The transfer key is transmitted in the manifest, inside the encrypted Matrix room. This design relies on Matrix room/device encryption and the participant authorization process. It does not provide cryptographic per-recipient isolation within a room.

## Local application data

The application uses the operating-system data directory selected by the Rust dirs library. Common locations are:

- Linux: ~/.local/share/thematrix
- macOS: ~/Library/Application Support/thematrix
- Windows: the current user's local application data directory

Files include:

- **matrix-store/** — Matrix SDK SQLite store, including cryptographic state.
- **matrix-session.json** — serialized Matrix login/session credentials.
- **authorized-users.json** — Matrix user IDs trusted by this installation.
- **auto-download.json** — whether automatic file downloads are enabled.

On Unix, the app attempts to set matrix-session.json and authorized-users.json to mode 0600. This does not replace full-disk encryption, OS account protection, or secure backups. The SQLite store also contains sensitive state; protect the entire application data directory. Never commit or share session files, database files, access tokens, or private logs.

To log in with a different Matrix account, close the app and remove matrix-session.json from the data directory. Do not delete the SQLite store unless you understand the effect on Matrix device and encryption state.

## Security notes and limitations

- Matrix E2EE protects room events from the homeserver, but not from room members or their eligible devices.
- Joined users are automatically added to the local sender allow-list. This is convenient, but it means membership is the trust decision; newcomers are not prompted for per-user approval.
- The local allow-list checks Matrix user IDs; there is no in-app device cross-signing or SAS verification ceremony yet.
- An authorized Matrix user may have multiple devices that can read the room and its transfer key.
- DHT provider metadata is not proof that a peer is online, trustworthy, or still has the file.
- The DHT provider store is in-memory, and the libp2p identity is generated at each worker start. Cached shared-file snapshots remain on disk, but a restart changes the peer ID and requires a new bootstrap announcement and provider publication.
- Public relay peers consume bandwidth and are not authenticated against Matrix room membership. The built-in relay service has conservative resource caps, but operators must still account for public relay traffic.
- If a room has no publicly reachable peer, peers behind restrictive NATs cannot create a relay path from nothing; Matrix file-transfer fallback remains available.
- No streaming-to-disk transfer pipeline, resumable transfer state, concurrency limits, transfer progress, or cancellation has been implemented.
- When auto-download is enabled, a receiver automatically writes a successfully verified file; there is no per-transfer receive approval dialog. Disable the checkbox to ignore incoming TheMatrix file packets.
- The protocol and application have not been independently security-audited.

Do not expose a public DHT listener unless you understand the network and firewall implications.

## Development and planned work

Useful next steps include:

- Integration tests with a real Matrix homeserver and several independent clients.
- Matrix device verification and optional per-recipient key envelopes.
- Persisted libp2p identity and stable peer IDs.
- Disk-streamed chunk processing, bounded concurrent transfers, retries, cancellation, and safe resume.
- Receive-side approval, transfer history, and progress reporting.
- Persistent libp2p identities and durable provider metadata.
- A managed relay/bootstrap deployment option with explicit operator controls and usage monitoring.
- Resumable P2P transfers, parallel provider selection, and transfer cancellation/progress controls.
- Hardening around Matrix membership changes, event-size limits, malformed input, rate limits, and local secret storage.

## License

No license has been selected for this repository. Unless a license is added, ordinary copyright restrictions apply; do not assume that the code is available under an open-source license.
