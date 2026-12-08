# TheMatrix — BETA

TheMatrix is a Rust application for sharing files through end-to-end encrypted Matrix rooms. It provides an Iced desktop interface by default and an optional Ratatui terminal chat interface selected at startup with `--tui`. Both frontends use the same Matrix SDK session, room and encryption runtime, libp2p overlay, transfer engine, and local configuration.

> **Project status: BETA (pre-release).** Core room, discovery, P2P transfer, recovery, and seeding workflows are implemented and covered by automated tests, but the application and its protocols are still evolving. The separate-process suite now includes a test that launches the actual TheMatrix application binary in independent OS processes and exercises production v3 provider registration, a durable partial-download checkpoint, abrupt receiver/provider termination, provider-catalogue restoration, receiver resume, automatic reseeding, and a third process downloading from that new seed. The suite also retains dedicated transport probes for IPv4/IPv6 QUIC, relay circuits, and specific Docker NAT/relay topologies. This is integration evidence for the exercised loopback topology, not exhaustive NAT coverage or a release certification. There has been no independent security audit, broad consumer-router testing, or production-readiness review. Keep independent backups and do not rely on TheMatrix as the sole copy of valuable or highly sensitive data.

## Contents

- [Implemented features](#what-is-implemented)
- [Quick start](#quick-start)
- [File sharing and transfer architecture](#how-file-sharing-works)
- [Matrix rooms and access control](#matrix-rooms-members-and-invitations)
- [NAT traversal and peer discovery](#nat-traversal-and-libp2p-discovery)
- [Build, run, and test](#build-and-run)
- [Terminal interface](docs/terminal-ui.md)
- [Local data and backups](#local-application-data)
- [Security model and limitations](#security-model-and-current-limitations)
- [Detailed architecture notes](docs/matrix-peer-discovery.md) · [Network resilience guide](docs/network-resilience.md)

## What is implemented

- Matrix username/password login, local session restoration, and the Matrix SDK SQLite crypto store.
- Creation of a private encrypted Matrix room or joining an existing room by ID or alias.
- Text chat, a room member list, and a recent-message timeline.
- Room participant rosters can be saved as portable UTF-8 `.txt` files containing Matrix user IDs and restored into another selected room. Loading a valid roster starts invitations immediately, skips the signed-in account and duplicate IDs, and reports per-account failures; already joined or invited users are not sent duplicate invites.
- Local sender authorization, a confirmation step before sending an invitation, and a confirmation step before sharing a file.
- Automatic acceptance of incoming Matrix room invitations. The client retries a failed join up to eight times with increasing delays, then switches the active chat to the newly joined room.
- Matrix message transfers use whole-file AES-256-GCM followed by 24 KiB transport packetization; new P2P v3 transfers use independently authenticated 24 KiB AES-256-GCM chunks with disk-backed resume.
- An opt-in automatic-download setting. It is off on a fresh installation and the preference is saved locally.
- Automatic startup of the libp2p discovery worker after a room is selected.
- Kademlia provider discovery, TCP and QUIC transports, AutoNAT reachability checks, Circuit Relay v2, and DCUtR hole punching.
- The signed room peer directory has no fixed 2,000-peer ceiling. To avoid an all-to-all connection mesh, each client maintains a bounded working set of up to 32 idle room-peer connections and relay reservations; additional room peers remain discoverable and are connected to on demand when selected as file providers. Reconnect work is processed in bounded batches so a large room snapshot cannot monopolize the DHT event loop. The 32-peer working set is an operational connection budget, not a room-membership limit.
- A dedicated libp2p `/thematrix/transfer-progress/1.0.0` request-response protocol reports recipient download progress directly to authenticated seeders. Reports are accepted only from peers that have successfully requested chunks for that exact shared manifest, are checked against the manifest's filename and size, throttled to one update per second per transfer/provider, and kept out of Kademlia and Matrix room events. Recipient tracking has no fixed 256-recipient ceiling; the Downloads window keeps separate progress rows per `(transfer, recipient Peer ID)`.
- Streaming P2P protocol v3 with independently authenticated 24 KiB chunks, disk-backed receive state, restart resume, and adaptive multi-provider scheduling. Every discovered provider can contribute concurrently (there is no four-seeder transfer cap); per-provider EWMA throughput controls up to eight in-flight four-chunk request windows, so faster seeders receive a larger share while slower peers retain a low-impact baseline.
- The **Downloads** window retains the room-shared offer history and Kademlia provider lookup. A separate **Browse swarm** window uses a libp2p seed-inventory request/response exchange with every peer in the selected room's verified signed-peer directory, not just the peers in the idle connection set. Each peer reports only entries in its active local provider registry whose content keys have been published to Kademlia; Matrix chat messages and room-history offers are not used to populate this page. The client merges those live inventories by transfer and lists the reporting seeder Peer IDs. The page refreshes on room joins and leaves, signed peer announcements/withdrawals, and every 15 seconds while running. Room-wide discovery uses at most four temporary inventory connections at a time, so it does not create a full mesh; successful downloads retain normal provider connections as needed. Selecting **Download via P2P** then uses the existing Kademlia provider lookup and P2P transfer path. The inventory protocol paginates responses and sends manifests only over authenticated libp2p connections to active room peers.
- Same-session recovery controls: provider searches can be repeated, failed downloads can be retried, and active P2P downloads can be cancelled. If every currently known provider becomes unreachable during a transfer, the worker retains authenticated, checkpointed chunks and performs bounded Kademlia rediscovery before reporting failure or starting the configured Matrix fallback. Cancelling removes queued work and ignores late provider responses while retaining authenticated, durably checkpointed v3 chunks for a later retry. Automatic replay suppression is bounded to the current worker session; an explicit retry starts the transfer again.
- Automatic seeding of successfully verified P2P downloads, a durable pending-seed handoff, and per-file serving controls in the Downloads window. **Stop seeding** removes a completed download's provider registration; active outgoing P2P offers can be cancelled from the transfer list. Both actions remove the encrypted serving snapshot without deleting the local plaintext source/download.
- Persistent encrypted provider snapshots with integrity-checked restoration and automatic Kademlia re-advertisement after restart. The local Kademlia store does not inherit libp2p's default 1,024-local-provider-key ceiling, so the number of files a client can seed is not capped by that default.
- Opt-in Circuit Relay v2 server mode from the login-screen checkbox, with bounded reservation/circuit budgets and room-discovery admission enabled by default.
- Signed peer announcements advertise the complete current set of direct, QUIC, and relay addresses. The active encrypted Matrix room is the authoritative peer registry: each record is bound to the actual Matrix event sender and the libp2p public key, replayed as a replaceable room snapshot, and maintained with live signed announcements and withdrawals.
- Matrix room membership changes revoke that sender's peer IDs from the active tracker. Room-learned addresses have a 15-minute lease refreshed by signed announcements; expired, withdrawn, blocked, or previous-room peers are removed from dialing and provider selection.
- Kademlia remains the file-provider index, not the membership authority. When Matrix is attached, provider results are accepted only from peers in the current room snapshot or explicit local bootstrap entries. Unsigned legacy bootstrap messages are ignored for peer admission.
- A selectable Matrix room ID field and a selectable field showing the current libp2p bootstrap address.

The application presents one active Matrix room at a time. A restored Matrix session does not restore the selected room; select or join a room after signing in. Previous Matrix memberships may remain joined, but they are not part of the selected room's libp2p peer set. Changing rooms replaces the peer tracker with a fresh snapshot from the newly selected room.

## Quick start

1. Build the application using the [development build](#development-build) instructions below. Launch the Iced desktop interface normally, or pass `--tui` to start the terminal chat interface.
2. Sign in with a Matrix account on a homeserver that supports end-to-end encrypted rooms.
3. Create a private encrypted room or join an existing room. The selected room becomes the peer-discovery scope for this client.
4. Review the room member list and local sender authorization. Joined members are automatically added to the local sender allow-list; an invitee is not treated as a joined peer until they actually join.
5. To receive files automatically from approved senders, enable **Automatically download verified files**. It is off by default. With it disabled, Matrix file packets are not processed automatically, but Matrix synchronization and room-offer visibility continue.
6. Use **Downloads** to review room-shared offers and transfer progress. Open **Browse swarm** for the separate live catalogue of files that authorized room peers have actually published as Kademlia providers. It queries the full verified room peer directory in batches; the list updates on member joins/leaves and periodically while open. It does not use Matrix room posts as its file list. Select **Download via P2P** to look up and fetch the selected seed through libp2p. A successfully verified download is automatically registered as a local seed.
7. Share a file from the chat composer. The client chooses P2P v3 when its DHT worker has a connected libp2p peer; otherwise it uses the Matrix message-transfer path. A confirmation explains that eligible room devices can obtain the transfer key.
8. Verified P2P downloads are automatically prepared as local seeds. In **Downloads → Seeding**, use **Stop seeding** on an individual card to stop serving that copy while keeping the local downloaded file.
9. Use **Network** to inspect peer connectivity, add a trusted bootstrap multiaddress, or block/unblock a peer. Use **Activity** to review recent operations and export diagnostics.

This is a pre-release workflow: provider availability, direct connectivity, and relay reachability depend on other peers and the network path. A listed provider is not a guarantee that a transfer will succeed.

## Runtime configuration

On first launch, TheMatrix creates `config.toml` in the same directory as the running executable. That file is the authoritative source for runtime settings; the desktop app no longer reads `THEMATRIX_*` or `RUST_LOG` environment variables for application configuration. Edit the documented values and restart TheMatrix.

The generated file contains comments for every setting, its purpose, default, and relevant limits. Missing keys in an older or hand-edited file inherit the program's registered defaults. Invalid TOML, unknown keys, invalid values, or an invalid tracing filter stop startup with an error rather than silently reverting to defaults or overwriting the file. Make sure the executable directory is writable on first launch so the config can be generated.

The file covers logging, IPv4/IPv6 listener settings, connection and download concurrency, relay enablement, room-member admission policy, relay capacity, circuit lifetime and bytes, and per-peer request rates. Test-only process fixture variables used by CI are not runtime application settings.

## Room and peer scalability

A Matrix room is the shared membership, authorization, and chat space; it is not implemented as a full-mesh libp2p network. A full mesh would require every client to maintain a direct connection to every other client, causing connection state and network overhead to grow approximately quadratically as membership increases. TheMatrix therefore keeps the signed peer directory for the selected room, but maintains only a bounded set of idle room-peer connections. Other peers remain eligible for Kademlia discovery and are dialed when a transfer actually needs them. This keeps room membership and chat independent from the number of simultaneously open P2P sockets.

The default idle room-peer connection and relay-reservation budget is 32 per client. Reconnect work is limited to batches of 32 candidate peers per timer pass. Peer history replay continues until the homeserver has no earlier page, so the old 2,500-event replay ceiling no longer drops older joined members' current peer state. The local Kademlia provider store also overrides libp2p's default 1,024-key limit for locally seeded files, and the durable provider catalogue no longer truncates at 10,000 shares. Room peer-state and file-offer replay paginate through the full available Matrix history. The application retains every unique offer from authorized senders in the selected room; the separate chat timeline remains bounded for UI responsiveness. These are local resource budgets, not limits on Matrix room membership, chat participants, peer announcements, or the number of providers that can contribute to a transfer. A provider can be connected on demand for an active transfer even when it is outside the idle working set.

P2P download concurrency is intentionally conservative by default and can be tuned per client in the executable-adjacent `config.toml` file. Edit `[network]`:

| TOML key | Default | Accepted range | Purpose |
| --- | ---: | ---: | --- |
| `max_idle_room_peer_connections` | 32 | 1–4,096 | Idle room-peer connections and relay reservations retained per client |
| `max_active_p2p_downloads` | 4 | 1–4,096 | Maximum active or starting P2P downloads per client |
| `max_queued_p2p_downloads` | 256 | 1–1,000,000 | Maximum waiting P2P downloads per client |

For example, set these fields to `64`, `16`, and `4096` respectively on a machine with sufficient CPU, memory, disk I/O, and network capacity. Save the file and restart TheMatrix. Increasing these values does not increase the capacity of the Matrix homeserver, the local network, or remote seeders; benchmark the target deployment before raising them substantially.

There is no literal unlimited capacity. Matrix homeserver policy and resources, peer bandwidth, operating-system socket limits, memory, disk throughput, and the local CPU remain finite. The scalable design target is to avoid arbitrary room-member ceilings and all-to-all P2P connections, while keeping per-client work bounded and configurable.

## How file sharing works

Matrix is used for room communication, transfer offers, and peer-address announcements. File bytes use one of two paths, selected when the sender shares the file.

| Path | When it is selected | Data handling | Important constraint |
| --- | --- | --- | --- |
| Matrix message transfer | The sender has no connected libp2p peer when sharing | Whole-file AES-GCM; ciphertext is packetized into Matrix messages and buffered by the receiver | 512 MiB limit; sender and receiver use whole-file memory buffers |
| P2P v3 | The sender has a connected libp2p peer when sharing | Independently authenticated chunks, immutable encrypted provider snapshot, disk-backed receive and restart resume | Bounded by the v3 chunk-count limit, available storage, and network reachability |
| Matrix fallback | An automatic P2P attempt exhausts its provider options and the transfer fits the Matrix limit | Original sender reconstructs and verifies its retained P2P snapshot, then sends the file over Matrix using the original transfer ID | 512 MiB limit; sender must still have the provider snapshot and be able to access the originating room |

The initial routing choice is made when the sender shares the file; the application does not silently migrate an already-started Matrix message transfer into P2P. Automatic P2P fallback is a separate recovery workflow described below.

### Matrix file transfer

When the sender's DHT worker is unavailable or has no connected libp2p peer at the time of sharing, the sender posts an encrypted manifest and ciphertext slices as Matrix room messages. The sender currently reads the complete file into memory and encrypts it once with AES-256-GCM before splitting the ciphertext into 24 KiB transport packets; those packets are not independently encrypted. The receiving client buffers and reassembles the complete ciphertext, authenticates and decrypts the complete file once, verifies the plaintext length and SHA-256 digest, and only then writes it to Downloads. The receiving client processes those packets only when automatic downloads are enabled and the sender is in that installation's local sender allow-list. New sends use protocol v2. Matrix protocol-v1 transfers that were already in progress remain supported by the legacy receive path.

### Peer-to-peer file transfer

When the sender has a running DHT worker, new P2P shares use protocol v3:

1. The sender hashes the source file in a streaming first pass.
2. A second pass reads one 24 KiB plaintext chunk at a time, encrypts it with AES-256-GCM using a per-file key and a per-file random four-byte nonce prefix combined with the chunk index, and writes the authenticated ciphertext chunk to an immutable snapshot in **shared-files/**.
3. The sender rechecks the source digest and length to detect a file changed during snapshot creation.
4. The sender advertises the SHA-256 provider key and posts a v3 manifest inside the encrypted Matrix room. The manifest contains the transfer ID, file lengths, chunk count and size, plaintext digest, key, nonce prefix, and random transfer capability.

After a received P2P file is verified and installed, the client automatically prepares a local encrypted provider snapshot. The seed handoff is recorded in the owner-only `pending-download-seeds.json` journal before the completion receipt is committed; the entry is removed only after the provider catalogue confirms registration. Pending jobs are recovered at application startup and matched to an installed download by filename, exact size, and SHA-256, so recovery does not depend on the original offer remaining inside the room-history replay window. A completed Matrix fallback is queued as well when its original P2P manifest is available to the running client. The journal contains the original transfer key and capability, is bounded to 10,000 entries, and is stored with owner-only permissions.

**Managing local seeds:** the Downloads window has a separate **Seeding** list that shows verified files this device currently registers as P2P providers. Use **Stop seeding** on a file's card to remove that transfer from the local provider catalogue, stop its Kademlia provider advertisement when no other local transfer needs the same content key, and delete its encrypted serving snapshot. The downloaded plaintext remains in Downloads. Kademlia provider records are distributed state, so remote peers can temporarily retain an older provider result until it expires; after stopping, this device no longer serves the removed transfer. A separate transfer of the same content can continue to be seeded independently.

Each v3 chunk has its own 16-byte AES-GCM authentication tag. Associated data binds the protocol version, transfer ID, total plaintext length, chunk count, whole-file digest, chunk index, and chunk plaintext length. A receiver authenticates a chunk before writing its plaintext to a restricted temporary file. The receiver persists a chunk-completion bitmap and can resume missing chunks after restart. After all chunks arrive, it hashes the partial file from disk and only then renames it into Downloads. The receive path does not allocate a full-file ciphertext or plaintext buffer.

The receiver searches Kademlia for providers and schedules work across every discovered provider. Each provider starts with one four-chunk request window; measured throughput then adaptively raises faster providers to as many as eight concurrent windows. If a provider fails, outstanding batches assigned to that peer are retried against remaining providers; already authenticated chunks are retained. Providers serve slices from the immutable encrypted snapshot. TCP uses Noise and QUIC uses its transport security. The file-transfer protocol and provider namespace are versioned so v2 and v3 peers do not interpret each other's chunk formats.

Existing v2 P2P offers remain readable by upgraded clients, but v2 retains its whole-file AES-GCM and memory-buffering behavior and is capped at **512 MiB per offer**, with a **512 MiB aggregate buffer budget** across active and pending v2 downloads. New P2P shares use v3 for larger files. New Matrix message transfers remain protocol v2 and retain the 512 MiB Matrix transfer limit. Existing protocol-v1 Matrix transfers in progress remain supported by the legacy receive path.

**Transport fallback:** if provider discovery is exhausted or all discovered providers fail, the receiver posts a fallback request in the encrypted room. A sender that still has the immutable encrypted provider snapshot reconstructs and verifies the plaintext, then sends a Matrix v2 transfer using the original transfer ID. Matrix fallback is limited to **512 MiB** because Matrix message transfers retain their existing cap; larger files remain P2P-only. If the original sender is offline, the request is replayed from room history when that sender reconnects.

P2P offers are replayed from the selected encrypted Matrix room history when a client selects or switches rooms, independently of the automatic-download preference. The client paginates through the available room history, accepts only currently joined and locally authorized senders, and retains every unique offer in a dedicated Downloads inventory that is separate from the bounded chat timeline. This inventory also works before the DHT worker is attached and when automatic downloads are disabled; the preference controls whether incoming transfers are scheduled, not whether offers are visible. Automatic provider lookups are limited to 32 concurrent searches, and users can manually search any listed offer. A Matrix fallback request is tracked separately in **pending-matrix-fallbacks.json** and is not treated as a completed download; only a verified, saved Matrix fallback receive is added to **completed-p2p-transfers.json**. Each received P2P offer carries its originating Matrix room ID locally, and fallback requests, file sends, and completion acknowledgements are always sent back into that same room; roomless legacy pending entries are not redirected to the currently selected room. The receiver keeps the pending entry as a durable acknowledgement outbox until it has posted the completion acknowledgement to the original sender. Completion matching includes the originating room, transfer ID, filename, exact byte length, and authenticated SHA-256. The sender stores per-recipient, per-room receipts in **completed-matrix-fallback-acks.json**, limits itself to two concurrent fallback sends and 128 queued sends, and retries an unacknowledged send after a cooldown, up to three persisted send attempts per recipient and room. On startup, pending entries are reconciled against no-clobber download filename variants by checking both exact size and SHA-256, recovering the narrow crash window after file installation but before receipt persistence; the corresponding completion acknowledgement is then replayed. Replayed Matrix manifests are also idempotent at the receiver: an already-installed file with the matching name variant, size, and digest is acknowledged as complete without allocating another receive buffer or writing a duplicate copy. Pending fallback IDs survive restarts, and a manual P2P retry explicitly overrides a pending fallback. The completed journal retains the newest 10,000 receipts to bound memory and disk usage; sufficiently old offers may become eligible again after their receipt is pruned. V3 downloads also keep their partial data and bitmap in the Downloads directory so a restart can continue missing chunks.

### File format and limits

- Matrix message transfers remain capped at **512 MiB** and use v2 whole-file AES-256-GCM. Both sender and receiver currently buffer the complete file/ciphertext in memory; the 24 KiB packetization is transport framing, not independently authenticated encryption.
- New P2P transfers use v3 with **24 KiB plaintext chunks**, each independently authenticated by AES-256-GCM and carrying its own 16-byte tag.
- The per-file AES key is generated randomly. A random four-byte nonce prefix is combined with the 64-bit chunk index to produce each 12-byte GCM nonce; the index is also bound into the chunk's associated data.
- P2P manifests use a bounded chunk count of 4,194,304 (roughly 96 GiB at 24 KiB per chunk). This keeps the in-memory resume bitmap bounded to a few MiB while exceeding the old single-invocation GCM size limit. Available disk space and filesystem limits also apply.
- P2P v3 source hashing and encryption are streamed to disk. Receiving peers authenticate each chunk before writing plaintext at its final offset. Finalization verifies the entire plaintext SHA-256 digest from disk before renaming the temporary file into Downloads.
- Every discovered provider can contribute to a transfer. Each provider is limited to **eight concurrent request windows**, with at most four chunks per response; throughput EWMA allocates more windows to faster seeders. The worker allows at most **four active P2P downloads globally**, **32 provider-discovery queries**, and **256 queued downloads**. Offers beyond the active limit wait in FIFO order and start automatically as slots become available; when the bounded queue is full, the offer is reported for manual retry. Provider failure triggers reassignment while preserving authenticated chunks.
- Existing P2P v2 offers remain supported up to **512 MiB per file**. Because v2 buffers the whole ciphertext, the worker also enforces a **512 MiB aggregate v2 buffer budget** across active and pending downloads; v3 is the streaming path for larger transfers.
- New Matrix sends remain v2; protocol-v1 Matrix packets already in progress remain supported by the legacy receive path.
- If the destination filename already exists, the receiver appends a digest suffix rather than overwriting it.

The P2P v3 sender hashes the source in one pass and encrypts it in a second pass, then checks that the second-pass digest still matches. The encrypted provider snapshot is immutable and indexed in **provider-catalog.json**; the catalog accepts up to 10,000 distinct shares and rejects further new entries rather than growing without bound. V3 receive progress is stored as a partial plaintext file plus a compact bit-packed JSON bitmap; version-1 JSON bitmaps are migrated when resumed. Each chunk is authenticated before writing. The receiver checkpoints the bitmap every 128 MiB of newly received plaintext, on completion, or after a batch error, and syncs partial-file data before committing a checkpoint. A crash can therefore cause up to roughly 128 MiB of recently written chunks to be fetched again, but cannot make unsynced bytes appear as durably completed. The final digest is checked before the partial file is promoted into Downloads. Provider snapshots are revalidated on startup by checking their recorded ciphertext digest and length.

## Matrix rooms, members, and invitations

The sign-in window defaults to **https://matrix.org**, but the homeserver URL can be changed. After signing in, create an encrypted room or enter a room ID or alias to join an existing room. The chat window shows the active room ID, active and invited members, chat messages, and file-share summaries. The **Downloads** window opens from the chat composer and consolidates live transfers, completed downloads, ETA estimates, and P2P file offers from the dedicated replay inventory, not only the visible chat timeline. It schedules up to 32 automatic Kademlia provider searches per discovery batch and starts discovery for new offers that arrive while the window is open; any listed offer can also be searched manually. Provider counts update as Kademlia returns additional records and decrease when a source fails; an advertised provider is not assumed to be currently reachable until a transfer request succeeds. The header distinguishes active libp2p connections from Matrix-announced room peer IDs, while the active-download total excludes provider-search activity. Users can start downloads manually even when automatic downloads are disabled. The window is resizable, can be maximized, and includes a full-screen mode. Failed downloads and exhausted provider lookups remain retryable from the Downloads window during the same session: **Retry download** starts a fresh P2P job and reuses authenticated, durably checkpointed v3 chunks when available. The searchable, sortable client panel distinguishes Matrix membership (joined/invited), Matrix presence (online/unavailable/offline/unknown), local sender authorization, and libp2p peer connectivity. Matrix presence is shown as unknown until the server supplies presence data; it is not inferred from room membership. The P2P indicator is based on a peer address announced by that Matrix user and an active libp2p connection to that peer. The timeline loads the latest 50 room messages initially and retains up to 500 entries in the running UI.

The sign-in window also provides **Start offline P2P**. This starts the saved libp2p identity, restores cached peer addresses and verified provider snapshots, and attempts to reconnect without Matrix login. Use the Network window to add a known bootstrap multiaddress; such a manual entry is explicitly trusted and persists across room changes. Offline mode can use its cache, but it has no Matrix membership authority and cannot discover new room members, receive new room offers, or use Matrix fallback. Signing in and selecting an encrypted room attaches Matrix discovery to the existing P2P swarm, replaces its peer set with the selected room snapshot, and then processes live room updates without restarting the swarm.

The room-access controls have two actions:

- **Allow as sender (local)** adds a Matrix user ID to this installation's local sender allow-list. It does not invite the user to the room.
- **Allow + invite** asks for confirmation, sends an invitation when the account is neither already invited nor already joined, and adds the user to the local allow-list.

The local allow-list is not synchronized between installations. Joined room members are automatically added to each connected TheMatrix client's sender allow-list; invitees are not added by this mechanism until they join. Incoming invitations addressed to the signed-in account are automatically accepted by the application, with up to eight join attempts. A successful automatic join switches the active chat to that room. Pre-invitation encrypted history is not shared automatically; future room messages remain end-to-end encrypted.

P2P trust is separate from Matrix sender authorization. When a joined, locally authorized member's signed peer announcement is validated, TheMatrix automatically records its Peer ID as **room-trusted** in the local peer directory. This permits automatic dialing without manually adding each invited peer as a bootstrap node. If an invitee joins before their announcement is processed, the app replays the selected room's signed history after the invite-to-join membership transition so an already-published announcement is not missed. Room trust is scoped to the selected room and signed announcement lease; leaving the room, switching rooms, or lease expiry removes that room-scoped route. It does not create a permanent bootstrap exception, and a local block always takes precedence.

The **Automatically download verified files** checkbox is off for a new installation and its setting persists in **auto-download.json**. When enabled, packets from locally authorized senders are processed automatically; there is no per-file receive approval dialog. Matrix packet reception is limited to eight concurrent transfers and a 512 MiB aggregate ciphertext-buffer budget. Disabling automatic downloads stops local file-packet processing, clears incomplete Matrix transfer buffers, and marks those transfers as failed in the Downloads UI; it does not prevent the Matrix SDK from synchronizing encrypted room events to the device.

## NAT traversal and libp2p discovery

The libp2p worker starts automatically after the application creates or joins a room. The selected encrypted Matrix room is the discovery control plane and room-scoped peer tracker: signed announcements bind each Peer ID and its complete set of dial addresses to the real Matrix event sender. The client builds a fresh peer snapshot from room history and then applies live signed announce/withdraw events. Only currently joined members' records are eligible. On a room switch, the client waits for the DHT worker to revoke the previous room's routes and transfer sources before replaying the new history, then waits for acknowledgement that the replacement snapshot is installed. Provider searches received during this transition are held until the new peer set is active. The libp2p connection allow-list stays enabled even when the node started offline, so peers outside the selected room are rejected before their connection is accepted. Kademlia is the data-plane index for file providers; it does not establish room membership and its provider results are filtered against the current Matrix peer set. There is no separate global public Kademlia bootstrap service.

Kademlia starts in client mode. It promotes to server mode after connecting to a peer announced in the room, after AutoNAT confirms public reachability, after a relay reservation is accepted, or after a five-minute fallback timer when no bootstrap peer connects. The mode change alone does not make a node reachable: provider records are published only when the node has a verified public address or an accepted relay route.

### Listener and firewall ports

The application starts the worker on **port 4001** by default. Configure the TCP/UDP port with `[network].listen_port` in `config.toml`. IPv4 listeners are required; IPv6 TCP and QUIC listeners are enabled by default where the host supports IPv6. Set `[network].enable_ipv6 = false` to disable them:

| Address family | Transport | Default listener |
|---|---|---|
| IPv4 | TCP | **TCP 4001** |
| IPv4 | QUIC | **UDP 4001** |
| IPv6 | TCP | **TCP 4001** |
| IPv6 | QUIC | **UDP 4001** |

The same port number is used for TCP and UDP. There is no listener-port field in the desktop UI. IPv6 is best-effort and does not prevent the application from starting on IPv4 if IPv6 is unavailable. The relay uses these same listeners and does not require a separate relay port.

To make a node directly reachable or allow it to act as a public relay, permit and, when behind a router, forward both TCP and UDP on the configured port to that machine. Clients using another room member's relay do not need their own inbound port forwarding. IPv6 reachability also depends on the host and network firewall permitting the relevant inbound TCP/UDP traffic.

### Reachability and relay behavior

The NAT strategy uses several libp2p behaviours:

1. **Initial candidate:** the worker queries the IPv4 endpoint at api4.ipify.org and publishes the resulting address as an unverified dial candidate. Other room members can try it, but this lookup is not proof that the address is reachable.
2. **Identify and AutoNAT:** Identify supplies observed-address information. The worker asks AutoNAT to probe candidate addresses. Only an AutoNAT result of public reachability is announced as a verified direct address. A private result withdraws the direct announcement and allows an accepted relay address to be advertised instead.
3. **Circuit Relay v2:** each node includes relay client and relay server behaviours. A node that is reachable on its listener can accept relay reservations; a private node can request a reservation through a directly reachable room peer. Once a reservation is accepted, the client publishes its relayed multiaddress to the encrypted room.
4. **DCUtR:** after peers connect through a relay, libp2p attempts a coordinated hole punch to establish a direct connection. If that attempt fails, the relay connection remains the fallback path for that peer connection.

Relay server mode can be enabled from the login screen before connecting or starting offline P2P, or preselected with `[relay].server_enabled = true` in `config.toml`. When enabled, the worker advertises the relay capability in its signed discovery record. By default, the relay admission gate accepts peers learned through the active Matrix room or explicitly added bootstrap entries. Setting `[relay].require_room_members = false` disables that additional relay-behaviour gate; it does not bypass the selected-room allow-list used by a Matrix-attached P2P worker or make an unannounced peer eligible for room provider tracking.

After sending a Matrix invitation, the client publishes a fresh signed peer announcement as a new encrypted room event. The recipient is not admitted merely because it was invited: the recipient must join the selected encrypted room. Once joined, the room snapshot/history replay makes the signed peer record available without relying on access to pre-invitation encrypted history.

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
- Circuit lifetime defaults to one hour.
- Relay serving is disabled by default. Relay-client behavior remains available so ordinary clients can request reservations through another node.
- The default per-circuit byte budget is 64 GiB; setting `[relay].max_circuit_bytes = 0` disables the byte counter and permits unlimited circuit bytes.

Enable public relay serving with `[relay].server_enabled = true` in `config.toml` or with the login-screen relay toggle. Tune capacity and exposure in the same `[relay]` section:
- `max_reservations` (default 32)
- `max_reservations_per_peer` (default 1)
- `max_circuits` (default 8)
- `max_circuits_per_peer` (default 2)
- `max_circuit_seconds` (default 3600)
- `max_circuit_bytes` (default 68719476736; zero means unlimited)
- `reservations_per_minute` (default 4 per peer)
- `circuits_per_minute` (default 12 per peer)
- `require_room_members = true` to require a verified room announcement or an explicit operator-added bootstrap entry before accepting a libp2p connection to this relay node

The rate limiters are keyed by remote libp2p Peer ID. Relay v2 does not expose a per-reservation Matrix-membership hook, so relay serving also uses libp2p's connection-admission behaviour. Whenever Matrix is attached, the selected-room peer allow-list is enforced for **all inbound and outbound P2P connections** even when relay serving is disabled; this is not only a relay reservation check. In offline relay-server mode, `[relay].require_room_members = true` enables the same gate using explicit local bootstrap entries because no Matrix room is attached. Admitted Matrix-mode peers come from signed announcements by currently joined members of the selected room or a multiaddress explicitly entered by the local operator. An old untrusted peer-cache entry is not enough to admit a connection after Matrix is attached. Withdrawn, expired, previous-room, and locally blocked peers are removed from the allow-list. Keep relay serving disabled unless you intend to operate a relay for a known group. The byte budget is per circuit, not a global interface bandwidth cap.

### Matrix room peer tracker and libp2p

The active encrypted Matrix room is the authoritative peer registry for the libp2p overlay. Each signed, versioned announcement binds the actual Matrix event sender, the libp2p public key and Peer ID, the full set of current multiaddresses, capabilities, and a 15-minute expiry. An announcement is accepted only when the message sender matches the signed Matrix user ID, the public key derives the advertised Peer ID, the signature verifies, every address ends in that Peer ID, and the sender is currently joined in the selected room.

When the room is selected or changed, the client paginates backward through available room history and builds a replacement snapshot. For each Peer ID, the newest valid signed announce or withdrawal determines whether it belongs to the current peer set. Live Matrix sync applies signed announcements and withdrawals after the snapshot. A membership leave/kick also withdraws every Peer ID tracked for that user, even when the sender did not get a chance to post an orderly shutdown message.

The DHT worker mirrors that snapshot into its Kademlia routing addresses and libp2p dial candidates. A room transition is an acknowledged barrier: the DHT first clears the previous room's admission set, routes, pending availability results, and in-flight download sources; only then does Matrix replay and submit the replacement snapshot. Matrix waits for the DHT acknowledgement before the room snapshot operation completes, so subsequent provider lookups cannot race against the old room. Live signed announcements and membership withdrawals are also acknowledged by the DHT before Matrix publishes the corresponding peer/member update to the UI. A later snapshot removes addresses and peers not present in the new selected room, while a live withdrawal removes the route and disconnects the peer. Expired room leases are pruned from the routing table and active transfer source lists. Connections that complete after a withdrawal are rejected by the always-installed admission behaviour and the connection-established guard. Provider records returned by Kademlia are filtered through the active Matrix peer set (plus explicit local bootstrap entries); Kademlia does not make a peer a room member by itself.

The older unsigned `THEMATRIX_DHT_BOOTSTRAP`, `THEMATRIX_DHT_RELAY`, and `THEMATRIX_DHT_CANDIDATE` message formats are no longer trusted for peer admission. They may still be hidden from the visible chat transcript for compatibility. On orderly shutdown, the client posts a signed withdrawal when Matrix is available. The 15-minute lease is a fallback for crashes or lost sync; it is refreshed by signed announcements while the peer remains active.

Manually entered bootstrap multiaddresses are an explicit local trust override. They persist across Matrix room changes and may be used for Kademlia provider discovery even when they are not members of the selected room. Cached untrusted room peers are used for offline P2P only; once Matrix is attached, only the current room snapshot can re-authorize them.

The bootstrap-address field in the chat window displays the latest address reported by the local worker. It is a selectable text field for copying or pasting the multiaddress.

## Automated verification and beta readiness

The GitHub Actions workflow currently runs:

1. `cargo fmt --all`
2. `cargo check --all-targets`
3. `cargo test --features process-test --bins`
4. Docker image builds for the separate-process P2P peer and NAT-router fixtures
5. `cargo test --features process-test --test p2p_process -- --test-threads=1 --nocapture` under a 12-minute timeout
6. `cargo clippy --all-targets --features process-test -- -D warnings`

The test layers cover different things:

- Unit tests exercise packet and manifest validation, authentication, duplicate handling, bounded receive budgets, download installation, resume metadata, provider persistence, fallback journals, and peer trust policy.
- In-process multi-swarm tests exercise the production P2P v2/v3 chunk-serving and receive logic, including more than one provider.
- Separate OS processes exercise direct IPv4/IPv6 QUIC, authenticated multi-chunk request/response, provider rediscovery after restart, relay-circuit data transfer, and specific Docker NAT/relay arrangements.
- The production-worker process test launches the actual application executable with a test-only control channel. It validates provider snapshot registration, disk-backed v3 resume after an unclean receiver restart, restoration of a provider after an unclean provider restart, automatic seeding of a completed download, and a third independent application process retrieving that seed. A smaller checkpoint threshold is enabled only by the opt-in `process-test` feature; normal builds retain the production 128 MiB checkpoint interval.

The dedicated transport probe and production-worker test are complementary: the former targets network behavior, while the latter exercises TheMatrix's real DHT worker and transfer pipeline. Automated NAT coverage remains representative, not exhaustive. A passing pipeline is a useful regression gate, not a release certification or a substitute for testing on the networks and operating systems where the client will be used.

See [`.github/workflows/ci.yml`](.github/workflows/ci.yml) for the exact pipeline and [`docs/network-resilience.md`](docs/network-resilience.md) for the remaining transport verification matrix.

## Build and run

### Requirements

- Rust toolchain **1.96 or newer**, including Cargo.
- A Matrix account on a homeserver that supports end-to-end encrypted rooms.
- A desktop environment is required only for the default Iced frontend. The Ratatui `--tui` frontend runs in a terminal without a graphical display server.
- For offline P2P recovery, cached application data containing the libp2p identity, peer directory, and retained provider snapshots.
- For direct IPv4 connectivity or IPv4 relay serving, permit inbound TCP 4001 and/or UDP 4001, depending on the transport. UPnP is attempted where a compatible gateway is available; otherwise configure forwarding manually. Direct IPv6 connectivity requires a usable public IPv6 address and matching host/network firewall rules. Clients using another peer's relay do not need their own inbound forwarding.

### Development build

~~~bash
git clone https://github.com/jordanlegare/TheMatrix.git
cd TheMatrix

cargo check
cargo run                 # Iced desktop frontend
cargo run -- --tui       # Ratatui terminal frontend
~~~

To build a terminal-only executable without compiling Iced or the desktop file picker:

~~~bash
cargo build --release --no-default-features --features tui
./target/release/thematrix --tui
~~~

Run the local Rust checks:

~~~bash
cargo fmt --all
cargo check --all-targets
cargo test --all-targets
cargo clippy --all-targets -- -D warnings
~~~

`cargo test --all-targets` is a useful local sweep, but it is not the exact GitHub Actions sequence. CI runs binary unit tests and then builds and executes the separate-process integration suite with Docker. To reproduce that network coverage on Linux, install Docker and `jq`, then run the following from the repository root:

~~~bash
cargo test --bins

test_binary="$(cargo test --test p2p_process --no-run --message-format=json | jq -r 'select(.reason == "compiler-artifact" and .target.name == "p2p_process" and .executable != null) | .executable' | tail -n 1)"
test -n "$test_binary"
mkdir -p target/p2p-process
install -m 0755 "$test_binary" target/p2p-process/p2p_process
docker build -f tests/Dockerfile.p2p-process -t thematrix-p2p-process:ci target/p2p-process
docker build -f tests/nat-router/Dockerfile -t thematrix-nat-router:ci tests/nat-router
THEMATRIX_P2P_TEST_DOCKER_IMAGE=thematrix-p2p-process:ci \
THEMATRIX_NAT_ROUTER_IMAGE=thematrix-nat-router:ci \
timeout --signal=TERM --kill-after=30s 12m cargo test --test p2p_process -- --test-threads=1 --nocapture
~~~

The workflow also runs `cargo fmt --all`, `cargo check --all-targets`, and `cargo clippy --all-targets -- -D warnings`. See [`.github/workflows/ci.yml`](.github/workflows/ci.yml) for the authoritative CI commands and timeouts.

### Release build

Matrix SDK cryptography is a large dependency. The release profile uses optimization level 1, 16 code-generation units, and disables LTO to reduce peak compiler memory use.

~~~bash
CARGO_BUILD_JOBS=1 cargo build --release
cargo run --release
~~~

If a release build is terminated while compiling a dependency, try the development build, reduce other memory use, or add swap before retrying.

### Logging

The default console filter suppresses two noisy low-level Matrix SDK targets: **matrix_sdk::http_client** and **matrix_sdk::latest_events::room_latest_events**. To enable debug logging while troubleshooting, edit `[logging].filter = "debug"` in the executable-adjacent `config.toml`, then restart TheMatrix. You can also use a module-specific tracing filter such as `info,thematrix=debug,matrix_sdk=warn,libp2p=debug`.

## Troubleshooting

- **No P2P providers appear:** confirm the offer is in the currently selected encrypted room and that the sender/peers are joined and authorized. A provider search result is an advertisement, not proof of reachability; direct TCP/QUIC can be blocked by a host firewall, router, double NAT, CGNAT, or ISP policy. A reachable relay peer may still provide a path.
- **P2P is waiting for peers:** open **Network** and inspect the announced peer list, active connections, and advertised address. A manual bootstrap address is a local trust override; enter it only when you trust the peer and can validate its multiaddress.
- **A transfer fails after making progress:** use **Retry download** while the offer remains in the room inventory. P2P v3 can reuse authenticated chunks that reached a durable resume checkpoint. Recently written chunks after the last checkpoint may need to be downloaded again.
- **A Matrix fallback is pending:** the original sender must reconnect to the originating room and still retain its encrypted provider snapshot. Matrix fallback is unavailable for files larger than 512 MiB.
- **A file does not start receiving automatically:** automatic downloads are off by default and are limited to locally authorized senders in the selected room. Enabling the setting is not a per-file approval; eligible file packets begin processing automatically.
- **A copied bootstrap address changes:** the local advertised address can change when AutoNAT or relay reachability changes. Copy the current value from the chat header or Network window rather than relying on an older address.
- **File drag-and-drop does not work on Wayland:** use **Browse…** in the file-share panel; the current Iced file-drop events are not exposed on Wayland.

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
- **peer-directory.json** — cached peer addresses, connection health, retry state, and local trust/block decisions. Room-discovered peers are leased; explicitly entered bootstrap routes are operator-trusted and persistent.
- **shared-files/** — immutable, encrypted P2P provider snapshots created when files are shared through libp2p.
- **provider-catalog.json** — owner-only index of provider manifests, snapshot filenames, and ciphertext digests used to restore and re-advertise providers after restart.
- **Downloads/.thematrix-*.part** and **Downloads/.thematrix-*.resume.json** — partial P2P v3 downloads and their authenticated-chunk completion bitmap.

Verified downloads are saved to the operating-system Downloads directory under **TheMatrix**. If the platform does not provide a Downloads directory, the application uses a Downloads directory under its application-data directory.

On Unix, the application attempts to set mode 0600 on session, allow-list, automatic-download, libp2p identity, peer directory, and cached P2P file data. This does not replace OS account protection, full-disk encryption, or secure backups. Protect the entire application-data directory; it contains sensitive Matrix session and cryptographic state.

When migrating an older **peer-directory.json**, records whose legacy trust level is **Trusted** are retained as explicit local bootstrap overrides because older versions used that state for manually entered bootstrap routes. The old format did not separately record the reason for trust, so a legacy trusted record created by a different workflow cannot be distinguished automatically; review old peer entries if that distinction matters. New Matrix-discovered peers use the expiring **Unknown** state and do not become persistent local bootstraps.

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
- Kademlia's provider record store remains in-memory, but **provider-catalog.json** persists the encrypted snapshots and their manifests. The DHT worker verifies snapshots on startup and re-advertises their provider keys when the node becomes a Kademlia server.
- P2P offers are replayed from the available Matrix room history for the selected room, and every unique offer from an authorized sender is retained in the room-scoped swarm inventory. Completed transfer IDs are recorded locally. V3 partial chunks survive restarts through the disk-backed resume bitmap; old v2 P2P downloads still restart from the beginning if interrupted.
- New P2P shares use streaming protocol v3 and do not use the legacy whole-file 512 MiB buffering limit. They are bounded by the 32-bit chunk-count representation, disk capacity, and filesystem limits. Legacy v2 P2P offers remain readable up to 512 MiB per offer, with a 512 MiB aggregate in-memory receive budget.
- The P2P worker defaults to four active downloads per client and a bounded FIFO queue of up to 256 waiting items; both limits are configurable in `[network]` within `config.toml`. Provider-discovery queries remain capped at 32. Excess offers enter the queue and start automatically as capacity becomes available. Each active transfer can use every discovered provider, with up to eight four-chunk request windows per provider, allocated according to observed throughput. Offers arriving after the configured queue is full are reported so the user can retry after capacity is available. P2P downloads retain authenticated chunks when one provider fails. If discovery or all providers fail, the receiver requests Matrix fallback and records it as pending rather than complete. The Downloads card shows that it is waiting for fallback bytes; it becomes downloaded only after the Matrix receive verifies and saves the file. Users can manually override a pending fallback and retry P2P. A sender must still have the encrypted provider snapshot available; it verifies and reconstructs the file before sending a Matrix v2 transfer under the original transfer ID. Failed fallback sends are eligible for another request. Matrix fallback is limited to 512 MiB; larger files remain P2P-only. Transport cancellation and remote recipient progress for outgoing offers are not implemented.
- Relay serving is opt-in. By default, relay resource limits (capacity, duration, byte budgets, and per-peer request-rate limits) do not authenticate room membership. Setting `[relay].require_room_members = true` enables a node-wide libp2p connection allow-list based on authenticated, authorized Matrix peer announcements and explicit local bootstrap entries. This gate applies to all inbound and outbound P2P connections on that node, not only relay reservations; it is not a per-reservation Matrix authorization callback.
- IPv4 TCP/QUIC and best-effort IPv6 TCP/QUIC listeners use `[network].listen_port` (default 4001). Set `[network].enable_ipv6 = false` to disable IPv6. On startup, the client attempts UPnP IGD port mappings for both IPv4 protocols when a compatible router is discoverable. Application-created mappings use a one-hour lease, are refreshed every 30 minutes, and are removed on clean shutdown. Existing router rules are left unchanged. UPnP is best-effort: disabled or unsupported routers, host firewalls, double NAT/CGNAT, and ISP filtering can still prevent inbound connections; relay and Matrix connectivity remain available as fallbacks.
- Drag-and-drop file selection uses native window file-drop events. Iced does not expose those events on Wayland, so use **Browse…** on Wayland desktops.
- The project has not had an independent security review. Automated NAT tests cover specific Docker-based policies and do not cover the full range of consumer routers, symmetric NAT, CGNAT, ISP filtering, or IPv6 firewall configurations.

## License

The repository is licensed under [The Unlicense](LICENSE).
