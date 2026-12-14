# Matrix-carried libp2p peer discovery

The selected encrypted Matrix room is TheMatrix's rendezvous and bootstrap directory. It replaces a hard-coded public bootstrap-node list: a fresh installation joins the room, replays recent discovery announcements, and dials the libp2p peers advertised by authorized room members. Kademlia remains the peer-routing protocol after connections are established; Matrix is the discovery/control plane, not a Kademlia transport.

## Announcement envelope

New clients send ordinary encrypted Matrix room messages with this prefix:

`THEMATRIX_DISCOVERY/1 `

The suffix is a JSON `SignedAnnouncement` containing a `payload` and a base64 Ed25519 signature. The signed payload contains:

- protocol name and version;
- message kind (`announce`, `admission` or `withdraw`);
- libp2p peer ID and protobuf-encoded public key;
- the Matrix user ID of the event sender;
- advertised libp2p multiaddresses and capabilities;
- issue and expiry timestamps.

The signature is checked against the public key, and the peer ID must be derived from that key. The signed Matrix user ID must exactly match the actual Matrix event sender. Announcements with invalid signatures, unsupported versions, invalid addresses, excessive lifetimes, future timestamps, or expired timestamps are ignored. Current announcements expire after 15 minutes and are refreshed every five minutes, or every minute while serving as a relay.

On Android, a live device worker checks api4.ipify.org over HTTPS and queries a discovered UPnP gateway as a fallback. The lookup service sees the source IP. The worker requests finite TCP and UDP leases on the selected listener port. A signed announce can include both `/ip4/<public-ip>/tcp/<port>/p2p/<peer-id>` and `/ip4/<public-ip>/udp/<port>/quic-v1/p2p/<peer-id>` alongside accepted relay circuits. These candidates survive routine relay reconciliation. AutoNAT confirmation replaces them with the verified route. A private result removes unverified candidates, with the usual grace period for a previously verified route. Carrier NAT can prevent inbound connections even when the lookup succeeds.

### Route publication and mobile admission

| Signed kind | Wire representation | Effect |
| --- | --- | --- |
| `announce` | 1–16 addresses | Replace the peer's route set and refresh admission. |
| `admission` | No `addresses` field | Keep a mobile peer admitted with its signed hybrid PQC bundle. Retire obsolete room routes without advertising relay service. |
| `withdraw` | `"addresses": []` | End the lease and remove the room key mapping. |

The mobile Rust worker used by Android, UniFFI and Swift sends admission during route loss or startup without a candidate. Desktop and TUI defer publication in that state. An accepted relay circuit or direct candidate triggers normal route publication. The same rule applies to invitation and periodic refreshes. Offline workers send nothing to Matrix.

All three kinds share the existing sender check, signature, durable sequence and expiration rules. A delayed admission cannot supersede newer routes. Receivers still verify legacy signed empty announces for replay. Older v1 builds ignore the new admission kind, so they can retain an earlier route until its lease expires and cannot learn a new route-less peer's key until a normal announcement arrives. Upgrade both ends for admission before connectivity. Downgrading requires no storage conversion.

Withdrawals are signed announcements with no addresses. Live withdrawals are forwarded to the DHT worker so it can remove that peer's advertised addresses from the Kademlia routing candidates. A crashed peer cannot publish a withdrawal; its announcement simply expires.

## Persistent peer identity

The libp2p Ed25519 keypair is stored in `libp2p-identity.key` inside TheMatrix's application data directory. On Unix, the file is created with mode `0600`. Back up this file with the application data if the same libp2p peer ID must survive a reinstall or device migration. Do not share it with another device: each installation should have its own identity.

If the file is lost, the application creates a new identity and therefore a new peer ID. The Matrix account and room membership remain unchanged.

## Compatibility

New clients read the previous `THEMATRIX_DHT_BOOTSTRAP/1`, `THEMATRIX_DHT_RELAY/1`, and `THEMATRIX_DHT_CANDIDATE/1` message formats so existing room history can seed the new implementation. New clients publish only signed `THEMATRIX_DISCOVERY/1` messages. Older clients do not understand the new format and will not discover new clients until they are upgraded.

## Trust boundary

Matrix room membership and the local authorized-user allow-list remain the admission control. A valid signature proves control of the announced libp2p identity and binds the record to the Matrix sender; it does not make an address reachable or trustworthy by itself. AutoNAT continues to distinguish verified public reachability from an unverified candidate. Every received multiaddress is parsed and must end in the announced peer ID before it is dialed.

## Operational behavior

- Matrix history is replayed on room startup to seed peers that announced while this client was offline.
- Live Matrix events add or withdraw peer addresses from the DHT worker.
- Relay servers advertise the signed `relay` capability. Clients reserve through several authorized relay-capable room peers and publish an ordered primary/standby route list in the same signed announcement.
- Relay route ordering is based on live libp2p ping health and RTT; accepted standbys are promoted and re-announced when the active reservation expires or closes.
- Every discovered peer can seed another peer; no permanently operated public bootstrap server is required.
- Kademlia, AutoNAT, DCUtR, Circuit Relay v2, and libp2p file transfer continue to run over libp2p connections.
- Direct TCP/QUIC paths remain preferred; Circuit Relay routes provide fallback connectivity and DCUtR may upgrade a relayed path to direct.
- Existing established P2P connections can continue during a Matrix outage. Matrix is needed again for fresh room-based discovery and announcement refreshes.
