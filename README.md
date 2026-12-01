# TheMatrix

TheMatrix is an experimental Rust desktop application for distributing files through encrypted Matrix rooms. The desktop UI is built with Iced. Matrix login, sync, and room encryption use the Matrix Rust SDK. The application adds per-chunk AES-256-GCM encryption and an optional libp2p Kademlia discovery overlay.

> **Status: alpha prototype, not a security-audited release.** The current implementation is useful as a codebase and protocol prototype. It has not yet had multi-device interoperability testing or an independent security review. Do not rely on it for high-value or highly sensitive data.

## Features

- Matrix username/password login with local Matrix SDK session and SQLite crypto-store persistence.
- Create an encrypted Matrix room or join an existing room and enable end-to-end encryption.
- Live room window with joined/invited member list, recent room history, and Matrix-synced chat.
- Separate sign-in, room selection, and dedicated chat windows; operation failures appear in an alert window instead of a routine status log.
- Newly joined room members are added automatically to the local sender allow-list; pending invitees are not trusted until they join.
- Explicit invitation confirmation for users who are not yet in the room.
- Confirmation modal before a file is sent.
- Files split into 24 KiB chunks and encrypted individually using AES-256-GCM.
- Opt-in automatic downloads controlled by an **Auto-download files shared in this room** checkbox (off by default).
- Receiver-side chunk authentication, sequence/nonce validation, final SHA-256 verification, and safe basename-only output naming.
- Asynchronous file operations, Matrix sync, and DHT worker using Tokio tasks.
- Optional libp2p Kademlia provider announcements keyed by the file SHA-256 digest.
- Five-minute fallback: if no configured bootstrap peer connects, the node changes to Kademlia server mode and can publish a configured public multiaddress into the selected encrypted Matrix room.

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

**Kademlia is a discovery overlay, not the file data plane.** It maps a SHA-256 identifier to provider peer IDs. In this version, the file bytes still travel as Matrix room messages. Provider lookup results are written to the application log; the application does not yet open libp2p streams to download from those providers.

## Requirements

- Rust toolchain 1.96 or newer, including Cargo.
- A Matrix account on a homeserver that supports end-to-end encrypted rooms.
- A desktop environment supported by Iced and the native file picker.
- For public DHT hosting: a reachable TCP port and a public IP address or DNS name. A router/firewall port-forward may be required.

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
6. Use the chat window for room conversation, member review and invitations, file sharing, automatic downloads, and Kademlia discovery. The automatic-download checkbox is in the chat window and is off by default.
7. Routine operation messages are kept out of the interface. If an operation fails, TheMatrix opens an alert window with the error details.

The Matrix password field is cleared after a successful login. The SDK session is saved locally and restored at the next launch. When restoring an existing session, the application still requires you to select the room by creating or joining it in the current session.

### Authorization model

The local allow-list is stored in the application's data directory and is not synchronized between clients. Newly joined users are automatically added to it by each connected TheMatrix client; invitees remain untrusted until their membership changes to joined. This makes room membership the effective application-level approval step.

Before a send or DHT bootstrap announcement, the sender checks that every joined member is in the local allow-list. A receiver processes file-packet events only when automatic downloads are enabled and the sending Matrix user is allow-listed on that receiver.

This is not a strong per-user security boundary. Every joined room member is automatically trusted as a file sender, and every joined user's eligible devices may receive encrypted room events. Keep room membership restricted to people you intend to trust with file contents and manifest keys. The download checkbox controls local file processing; it does not prevent Matrix from syncing encrypted room events to joined devices.

## Sending and receiving files

1. Ensure all intended participants have joined the same encrypted Matrix room.
2. On each receiving installation, enable **Auto-download files shared in this room** if automatic saving is desired. Only joined room members are accepted as senders.
3. Choose **Browse…** or enter a local file path.
4. Select **Share file (confirm)** and review the confirmation modal.
5. Select **Encrypt and share** to start the transfer.
6. A receiving TheMatrix instance that is online, joined to the selected room, and configured to trust the sender processes the manifest and chunks.
7. After every chunk authenticates and the final SHA-256 matches, the receiver saves the file beneath **Downloads/TheMatrix**. If the OS does not provide a Downloads directory, the application uses a Downloads folder beneath its app data directory.

The current maximum file size is **512 MiB**. The sender reads the complete source file into memory. The receiver also retains the chunks in memory until the file is complete. Transfers are sequential and cannot currently resume after an interruption.

Incoming transfers are saved automatically after verification; there is no receive-side consent modal in this prototype. Review room membership and sender authorization before using it.

If a file with the same output name already exists, the receiver appends a digest fragment to the new filename instead of overwriting the existing file.

## DHT discovery

The DHT is optional. Start it after connecting to Matrix and selecting an encrypted room.

- **Bootstrap multiaddresses** accepts one address per line (semicolons and commas also work). Each address must identify a peer and end with a /p2p/<peer-id> component.
- **TCP listen port** defaults to 4001.
- **Public address / DNS** is optional. Enter the public transport address without its peer-ID suffix. The application appends its current peer ID when publishing an announcement.

Example bootstrap address (documentation placeholder, not a live peer):

~~~text
/ip4/198.51.100.20/tcp/4001/p2p/12D3KooWExamplePeerId
~~~

The Kademlia provider key is:

~~~text
thematrix:file:<lowercase SHA-256 hex digest>
~~~

When a file is shared while the DHT worker is active, the application asks Kademlia to advertise the digest as a provider. Select the same file on another client and choose **Find providers for selected file** to start a provider query. Provider peer IDs are currently shown in the application log.

### Five-minute server fallback

The DHT worker initially uses Kademlia client mode and attempts to connect to configured bootstrap peers. If no configured bootstrap peer has connected after **300 seconds**, the worker:

1. changes its Kademlia behaviour to server mode;
2. attempts to publish queued provider records; and
3. if a public address was configured, publishes that address and its current peer ID to the selected encrypted Matrix room using the versioned announcement prefix THEMATRIX_DHT_BOOTSTRAP/1.

Other online TheMatrix clients in that room accept bootstrap announcements only when the announcing Matrix user is in their local allow-list. They then attempt to dial that peer address. A client must have already started its DHT worker to process these announcements.

For example, the public transport address can be entered as:

~~~text
/ip4/203.0.113.10/tcp/4001
~~~

Replace documentation-only IP addresses with the actual public address. Forward the configured TCP port to the host running TheMatrix and allow inbound connections through the host firewall. A DNS address can also be used, for example:

~~~text
/dns4/dht.example.org/tcp/4001
~~~

**A DHT cannot bootstrap from literally zero known peers.** Switching to Kademlia server mode only makes this process willing to serve Kademlia requests; it does not automatically connect it to a global peer network. The initial address must be delivered out-of-band. This implementation uses the already-established encrypted Matrix room as that announcement channel. A new client needs either a configured bootstrap address or access to the room containing an approved peer's announcement. Without a public address or reachable port, the fallback node may be listening only on a private/local interface and cannot function as an internet-reachable bootstrap point.

The libp2p identity is currently generated when the DHT worker starts. Restarting the worker creates a new peer ID; the advertised multiaddress must be announced again. Persistent DHT identity is a future improvement.

## Cryptographic packet format

Room message bodies use a versioned prefix followed by JSON:

- THEMATRIX/1 — a transfer manifest or encrypted file chunk.
- THEMATRIX_DHT_BOOTSTRAP/1 — a DHT bootstrap multiaddress announcement.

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
- The DHT connection currently discovers provider identities; file bytes are not downloaded over libp2p.
- No NAT traversal or relay service is configured.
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
- A UI panel for provider results and a libp2p data plane for direct peer-to-peer file retrieval.
- NAT traversal, relay support, and a managed/bootstrap node deployment guide.
- Hardening around Matrix membership changes, event-size limits, malformed input, rate limits, and local secret storage.

## License

No license has been selected for this repository. Unless a license is added, ordinary copyright restrictions apply; do not assume that the code is available under an open-source license.
