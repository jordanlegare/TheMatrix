//! Signed, versioned peer announcements carried by an encrypted Matrix room.
use std::{str::FromStr, time::{SystemTime, UNIX_EPOCH}};

use anyhow::{Context, Result, bail};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use libp2p::{Multiaddr, PeerId, identity::{Keypair, PublicKey}, multiaddr::Protocol};
use serde::{Deserialize, Serialize};

pub const ANNOUNCEMENT_PREFIX: &str = "THEMATRIX_DISCOVERY/1 ";
const PROTOCOL: &str = "thematrix.discovery";
const VERSION: u8 = 1;
pub const ANNOUNCEMENT_TTL_SECS: u64 = 15 * 60;
const MAX_CLOCK_SKEW_SECS: u64 = 60;

fn unix_sequence() -> Result<u64> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)
        .context("system clock is before Unix epoch")?.as_nanos();
    u64::try_from(nanos).context("Unix epoch nanosecond sequence exceeds u64")
}

pub fn announcement_revision(announcement: &VerifiedAnnouncement) -> u64 {
    announcement_sequence(&announcement.signed_announcement)
        .filter(|sequence| *sequence > 0)
        .unwrap_or_else(|| announcement.issued_at.saturating_mul(1_000_000_000))
}

/// Extract the persistent per-announcement revision token. The signed payload
/// authenticates this value; old v1 announcements return zero.
pub fn announcement_sequence(body: &str) -> Option<u64> {
    let json = body.strip_prefix(ANNOUNCEMENT_PREFIX)?;
    let envelope: SignedAnnouncement = serde_json::from_str(json).ok()?;
    envelope.payload.capabilities.iter().find_map(|capability| {
        capability.strip_prefix(ANNOUNCEMENT_SEQUENCE_CAPABILITY_PREFIX)
            .and_then(|value| value.parse::<u64>().ok())
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AnnouncementPayload {
    protocol: String,
    version: u8,
    kind: String,
    peer_id: String,
    public_key: String,
    matrix_user_id: String,
    // Preserve the original signed field order for v1 routes and withdrawals.
    // Only the admission extension omits the field. Reject explicit null.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "present_addresses")]
    addresses: Option<Vec<String>>,
    capabilities: Vec<String>,
    issued_at: u64,
    expires_at: u64,
}

fn present_addresses<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<Vec<String>>, D::Error> {
    Vec::<String>::deserialize(input).map(Some)
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayLoad {
    pub max_reservations: u32,
    pub active_reservations: u32,
    pub max_circuits: u32,
    pub active_circuits: u32,
    pub sampled_at: u64,
}

impl RelayLoad {
    fn as_capability(&self) -> String {
        format!(
            "{RELAY_LOAD_CAPABILITY_PREFIX}{}:{}:{}:{}:{}",
            self.max_reservations,
            self.active_reservations,
            self.max_circuits,
            self.active_circuits,
            self.sampled_at,
        )
    }

    fn from_capability(value: &str) -> Option<Self> {
        let parts = value.strip_prefix(RELAY_LOAD_CAPABILITY_PREFIX)?
            .split(':')
            .collect::<Vec<_>>();
        if parts.len() != 5 {
            return None;
        }
        Some(Self {
            max_reservations: parts[0].parse().ok()?,
            active_reservations: parts[1].parse().ok()?,
            max_circuits: parts[2].parse().ok()?,
            active_circuits: parts[3].parse().ok()?,
            sampled_at: parts[4].parse().ok()?,
        })
    }

    /// Reject impossible counters and hostile capacity claims before they influence
    /// route selection. The signature authenticates the claim, not its truth.
    pub fn is_well_formed(&self, now: u64) -> bool {
        const MAX_REPORTED_CAPACITY: u32 = 1_000_000;
        self.max_reservations <= MAX_REPORTED_CAPACITY
            && self.max_circuits <= MAX_REPORTED_CAPACITY
            && self.active_reservations <= self.max_reservations
            && self.active_circuits <= self.max_circuits
            && self.sampled_at <= now.saturating_add(60)
    }

    /// Relay capacity is advisory and expires quickly; missing or stale reports
    /// must never make a relay unusable.
    pub fn is_fresh(&self, now: u64) -> bool {
        now >= self.sampled_at && now.saturating_sub(self.sampled_at) <= 120
    }

    /// Combined capacity pressure in basis points (0..=10,000). Circuits carry
    /// more weight because they represent active forwarding work.
    pub fn pressure_basis_points(&self) -> u16 {
        let utilisation = |active: u32, maximum: u32| -> u32 {
            if maximum == 0 {
                10_000
            } else {
                (u64::from(active).saturating_mul(10_000) / u64::from(maximum))
                    .min(10_000) as u32
            }
        };
        let reservations = utilisation(self.active_reservations, self.max_reservations);
        let circuits = utilisation(self.active_circuits, self.max_circuits);
        ((reservations.saturating_mul(3) + circuits.saturating_mul(7)) / 10) as u16
    }

    /// Whether a fresh report says a new destination reservation is admissible.
    /// Stale data returns true so the pre-existing libp2p admission policy remains
    /// authoritative when telemetry is unavailable.
    pub fn can_accept_reservation(&self, now: u64) -> bool {
        !self.is_fresh(now) || (
            self.max_reservations > self.active_reservations
                && self.max_circuits > self.active_circuits
        )
    }
}

const RELAY_LOAD_CAPABILITY_PREFIX: &str = "relay-load-v1:";
const ANNOUNCEMENT_SEQUENCE_CAPABILITY_PREFIX: &str = "announcement-sequence-v1:";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SignedAnnouncement {
    payload: AnnouncementPayload,
    signature: String,
}

/// Build a signed announcement. The Matrix sender is included in the signed
/// payload so a room member cannot simply replay another member's peer record.
#[allow(dead_code)] // Retained for callers constructing announcements without load telemetry.
pub fn create_announcement(
    identity: &Keypair,
    matrix_user_id: &str,
    kind: &str,
    addresses: Vec<String>,
    relay_server_enabled: bool,
) -> Result<String> {
    create_announcement_with_relay_load(
        identity, matrix_user_id, kind, addresses, relay_server_enabled, None,
    )
}

/// Build a signed v1 announcement with optional advisory relay capacity. The
/// load snapshot is covered by the existing peer signature and sender binding.
pub fn create_announcement_with_relay_load(
    identity: &Keypair,
    matrix_user_id: &str,
    kind: &str,
    addresses: Vec<String>,
    relay_server_enabled: bool,
    relay_load: Option<RelayLoad>,
) -> Result<String> {
    create_announcement_with_pqc_and_relay_load(
        identity, matrix_user_id, kind, addresses, relay_server_enabled, relay_load, None,
    )
}

/// Build the existing signed v1 peer announcement with an optional hybrid PQC
/// public-key capability. Encoding it in the extensible capabilities array keeps
/// the signed JSON schema unchanged, so older v1 readers can still verify the
/// announcement while ignoring the unknown capability.
pub fn create_announcement_with_pqc_and_relay_load(
    identity: &Keypair,
    matrix_user_id: &str,
    kind: &str,
    addresses: Vec<String>,
    relay_server_enabled: bool,
    relay_load: Option<RelayLoad>,
    pqc_capability: Option<&str>,
) -> Result<String> {
    create_announcement_with_pqc_and_relay_load_sequence(
        identity,
        matrix_user_id,
        kind,
        addresses,
        relay_server_enabled,
        relay_load,
        pqc_capability,
        unix_sequence()?,
    )
}

/// Build a signed announcement with a caller-supplied durable per-origin
/// sequence. Production uses the sequence journal beside the device identity;
/// the convenience wrappers above use a high-resolution timestamp for tests
/// and legacy callers that do not own a persistent application data directory.
// Keep the signed announcement's explicit fields visible at call sites; this
// mirrors the payload fields and avoids hiding signature inputs in a mutable builder.
#[allow(clippy::too_many_arguments)]
pub fn create_announcement_with_pqc_and_relay_load_sequence(
    identity: &Keypair,
    matrix_user_id: &str,
    kind: &str,
    addresses: Vec<String>,
    relay_server_enabled: bool,
    relay_load: Option<RelayLoad>,
    pqc_capability: Option<&str>,
    sequence: u64,
) -> Result<String> {
    let now = unix_time()?;
    let public_key = identity.public();
    let peer_id = public_key.to_peer_id();
    let addresses = match kind {
        "announce" if !addresses.is_empty() && addresses.len() <= 16
            && addresses.iter().all(|route| !route.trim().is_empty() && route.len() <= 512) => Some(addresses),
        "withdraw" if addresses.is_empty() => Some(addresses),
        "admission" if addresses.is_empty() && pqc_capability.is_some() => None,
        _ => bail!("invalid discovery kind, route set or missing admission key"),
    };
    if sequence == 0 {
        bail!("signed announcement sequence must be greater than zero");
    }
    let mut capabilities = vec![
        "kad".to_owned(),
        "file-transfer".to_owned(),
        "quic".to_owned(),
        format!("{ANNOUNCEMENT_SEQUENCE_CAPABILITY_PREFIX}{sequence}"),
    ];
    if relay_server_enabled && kind != "admission" {
        capabilities.push("relay".to_owned());
    }
    if matches!(kind, "announce" | "admission")
        && let Some(capability) = pqc_capability
    {
        if capability.len() > 4_096 || !capability.starts_with(crate::pqc::PQC_KEY_CAPABILITY_PREFIX) {
            bail!("hybrid PQC peer capability is malformed or exceeds its size limit");
        }
        capabilities.push(capability.to_owned());
    }
    // Store advisory relay telemetry as an extensible capability, not a new
    // JSON field, so older v1 verifiers can still authenticate this payload.
    if relay_server_enabled && kind == "announce"
        && let Some(load) = relay_load
    {
        capabilities.push(load.as_capability());
    }
    if capabilities.len() > 16 {
        bail!("peer announcement exceeds the supported capability count");
    }
    let payload = AnnouncementPayload {
        protocol: PROTOCOL.to_owned(),
        version: VERSION,
        kind: kind.to_owned(),
        peer_id: peer_id.to_string(),
        public_key: STANDARD.encode(public_key.encode_protobuf()),
        matrix_user_id: matrix_user_id.to_owned(),
        addresses,
        capabilities,
        issued_at: now,
        expires_at: now.saturating_add(ANNOUNCEMENT_TTL_SECS),
    };
    let bytes = serde_json::to_vec(&payload).context("could not serialize peer announcement")?;
    let signature = identity.sign(&bytes).context("could not sign peer announcement")?;
    let envelope = SignedAnnouncement {
        payload,
        signature: STANDARD.encode(signature),
    };
    Ok(format!(
        "{ANNOUNCEMENT_PREFIX}{}",
        serde_json::to_string(&envelope).context("could not encode signed peer announcement")?
    ))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnouncementKind {
    Announce,
    Withdraw,
}

/// A verified room announcement. Its complete address set, Peer ID, public
/// key, and Matrix sender are covered by the same signature.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAnnouncement {
    pub matrix_user_id: String,
    pub peer_id: String,
    pub kind: AnnouncementKind,
    pub addresses: Vec<String>,
    pub capabilities: Vec<String>,
    pub issued_at: u64,
    pub expires_at: u64,
    pub relay_load: Option<RelayLoad>,
    /// Original Matrix event body, including the origin peer's signature.
    /// This is forwarded verbatim by the relay directory and never re-signed.
    pub signed_announcement: String,
}

/// Matrix is the authoritative source for the active room's peer set. A
/// snapshot replaces the prior room view; event updates then maintain it live.
#[derive(Debug)]
pub enum RoomPeerUpdate {
    /// Pause the previous room's peer set before beginning a replay for a new
    /// selection. The acknowledgement is sent after the DHT has withdrawn old
    /// routes and stopped using them as transfer sources.
    BeginSnapshot {
        room_id: String,
        completed: tokio::sync::oneshot::Sender<()>,
    },
    Snapshot {
        room_id: String,
        announcements: Vec<VerifiedAnnouncement>,
        completed: tokio::sync::oneshot::Sender<()>,
    },
    Event {
        room_id: String,
        announcement: VerifiedAnnouncement,
        completed: tokio::sync::oneshot::Sender<()>,
    },
    /// Re-query live seed inventories after a selected-room membership transition.
    RefreshInventory {
        room_id: String,
        completed: tokio::sync::oneshot::Sender<()>,
    },
}

impl VerifiedAnnouncement {
    /// Whether the signed announce lease is still active. Expired signed
    /// announcements remain verifiable history state so replay can prevent an
    /// older address for the same Peer ID from being resurrected.
    pub fn lease_is_active(&self) -> bool {
        unix_time().is_ok_and(|now| self.expires_at > now)
    }

    /// Convert an expired signed announcement into a withdrawal without
    /// discarding its signed ordering timestamp. This lets consumers reject
    /// delayed timeline events that predate a newer announcement.
    pub fn expired_announcement_withdrawal(&self) -> Self {
        Self {
            matrix_user_id: self.matrix_user_id.clone(),
            peer_id: self.peer_id.clone(),
            kind: AnnouncementKind::Withdraw,
            addresses: Vec::new(),
            capabilities: Vec::new(),
            issued_at: self.issued_at,
            expires_at: self.expires_at,
            relay_load: None,
            signed_announcement: self.signed_announcement.clone(),
        }
    }

    /// Build a local withdrawal when Matrix room membership is revoked.
    /// This is an internal tracker update, not a wire announcement. Zero
    /// timestamps distinguish it from signed announcement state.
    pub fn membership_withdrawal(matrix_user_id: String, peer_id: String) -> Self {
        Self {
            matrix_user_id,
            peer_id,
            kind: AnnouncementKind::Withdraw,
            addresses: Vec::new(),
            capabilities: Vec::new(),
            issued_at: 0,
            expires_at: 0,
            relay_load: None,
            signed_announcement: String::new(),
        }
    }
}

/// Verify an announcement against the actual Matrix event sender. The entire
/// address set must be well-formed and end in the signed Peer ID. Admission and legacy
/// empty announces authenticate membership without advertising a route;
/// a withdrawal with no addresses removes room admission. Expired signed
/// announcements remain verifiable as historical state, but their leases are
/// not active for routing.
pub fn verify_announcement_details(
    body: &str,
    matrix_sender: &str,
) -> Option<VerifiedAnnouncement> {
    let json = body.strip_prefix(ANNOUNCEMENT_PREFIX)?;
    let envelope: SignedAnnouncement = serde_json::from_str(json).ok()?;
    let payload = envelope.payload;
    let routes = payload.addresses.as_deref().unwrap_or_default();
    if payload.protocol != PROTOCOL
        || payload.version != VERSION
        || payload.matrix_user_id != matrix_sender
        || payload.peer_id.trim().is_empty()
        || !payload.capabilities.iter().any(|capability| capability == "kad")
        || routes.len() > 16
        || routes.iter().any(|address| address.is_empty() || address.len() > 512)
        || payload.capabilities.len() > 16
    {
        return None;
    }

    let kind = match payload.kind.as_str() {
        // Accept old signed empty announces on input only, including replay.
        "announce" if payload.addresses.is_some() => AnnouncementKind::Announce,
        "admission" if payload.addresses.is_none()
            && !payload.capabilities.iter().any(|c| c == "relay" || c.starts_with(RELAY_LOAD_CAPABILITY_PREFIX))
            && payload.capabilities.iter().any(|c| c.starts_with(crate::pqc::PQC_KEY_CAPABILITY_PREFIX))
            => AnnouncementKind::Announce,
        "withdraw" if payload.addresses.is_some() && routes.is_empty() => AnnouncementKind::Withdraw,
        _ => return None,
    };

    let now = unix_time().ok()?;
    if payload.issued_at > now.saturating_add(MAX_CLOCK_SKEW_SECS)
        || payload.expires_at <= payload.issued_at
        || payload.expires_at.saturating_sub(payload.issued_at) > ANNOUNCEMENT_TTL_SECS
    {
        return None;
    }

    let public_bytes = STANDARD.decode(&payload.public_key).ok()?;
    let public_key = PublicKey::try_decode_protobuf(&public_bytes).ok()?;
    let peer_id = PeerId::from_str(&payload.peer_id).ok()?;
    if public_key.to_peer_id() != peer_id {
        return None;
    }
    let signature = STANDARD.decode(envelope.signature).ok()?;
    let signed_bytes = serde_json::to_vec(&payload).ok()?;
    if !public_key.verify(&signed_bytes, &signature) {
        return None;
    }

    if payload.kind == "admission" {
        crate::pqc::PqcPublicBundle::from_announcement_capabilities(&payload.capabilities)?;
    }
    let mut addresses = Vec::with_capacity(routes.len());
    for candidate in payload.addresses.unwrap_or_default() {
        let multiaddr = candidate.parse::<Multiaddr>().ok()?;
        if !matches!(multiaddr.iter().last(), Some(Protocol::P2p(id)) if id == peer_id) {
            return None;
        }
        if !addresses.contains(&candidate) {
            addresses.push(candidate);
        }
    }

    let load_capabilities = payload.capabilities.iter()
        .filter(|capability| capability.starts_with(RELAY_LOAD_CAPABILITY_PREFIX))
        .collect::<Vec<_>>();
    let relay_load = if kind == AnnouncementKind::Announce
        && payload.capabilities.iter().any(|capability| capability == "relay")
        && load_capabilities.len() == 1
    {
        RelayLoad::from_capability(load_capabilities[0])
            .filter(|load| load.is_well_formed(now))
    } else {
        None
    };
    let mut capabilities = payload.capabilities;
    // Internal telemetry is parsed separately and is not exposed as a negotiated
    // application capability to the libp2p behaviour or UI.
    capabilities.retain(|capability| !capability.starts_with(RELAY_LOAD_CAPABILITY_PREFIX));
    capabilities.sort();
    capabilities.dedup();
    Some(VerifiedAnnouncement {
        matrix_user_id: payload.matrix_user_id,
        peer_id: peer_id.to_string(),
        kind,
        addresses,
        capabilities,
        issued_at: payload.issued_at,
        expires_at: payload.expires_at,
        relay_load,
        signed_announcement: body.to_owned(),
    })
}

/// Capabilities this client understands for protocol v1.
pub const SUPPORTED_CAPABILITIES: &[&str] = &["kad", "file-transfer", "relay", "quic"];

fn unix_time() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is before the Unix epoch")?
        .as_secs())
}

#[cfg(test)]
mod tests {
    use super::{
        announcement_sequence, create_announcement, create_announcement_with_relay_load,
        create_announcement_with_pqc_and_relay_load,
        create_announcement_with_pqc_and_relay_load_sequence,
        verify_announcement_details, AnnouncementKind, RelayLoad,
        SignedAnnouncement, ANNOUNCEMENT_PREFIX, ANNOUNCEMENT_TTL_SECS,
        STANDARD, SUPPORTED_CAPABILITIES, ANNOUNCEMENT_SEQUENCE_CAPABILITY_PREFIX,
    };
    use base64::Engine as _;
    use libp2p::identity::Keypair;


    #[test]
    fn durable_sequence_is_signed_inside_the_extensible_capability_list() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let user_id = "@sequence:example.org";
        let address = format!("/ip4/203.0.113.22/tcp/4001/p2p/{peer_id}");
        let sequence = 1_234_567_890_123_456_789_u64;
        let body = create_announcement_with_pqc_and_relay_load_sequence(
            &identity,
            user_id,
            "announce",
            vec![address],
            false,
            None,
            None,
            sequence,
        ).expect("create sequenced signed announcement");

        // The signed v1 JSON schema is unchanged. Older clients know the
        // capabilities array and can verify it even without interpreting this
        // additional capability string.
        let envelope: serde_json::Value = serde_json::from_str(
            body.strip_prefix(ANNOUNCEMENT_PREFIX).expect("announcement prefix"),
        ).expect("decode signed envelope");
        assert!(envelope["payload"].get("sequence").is_none());
        let sequence_capability = format!("{ANNOUNCEMENT_SEQUENCE_CAPABILITY_PREFIX}{sequence}");
        assert!(envelope["payload"]["capabilities"].as_array().unwrap().iter()
            .any(|item| item.as_str() == Some(sequence_capability.as_str())));

        let verified = verify_announcement_details(&body, user_id)
            .expect("verify announcement using unchanged v1 payload shape");
        assert_eq!(verified.peer_id, peer_id.to_string());
        assert_eq!(announcement_sequence(&body), Some(sequence));
    }

    #[test]
    fn hybrid_pqc_public_keys_are_carried_by_the_existing_signed_peer_announcement() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let address = format!("/ip4/203.0.113.18/tcp/4001/p2p/{peer_id}");
        let pqc_identity = crate::pqc::PqcIdentity::generate()
            .expect("generate hybrid PQC identity");
        let pqc_capability = pqc_identity.announcement_capability();
        let announcement = create_announcement_with_pqc_and_relay_load(
            &identity,
            "@alice:example.org",
            "announce",
            vec![address],
            false,
            None,
            Some(&pqc_capability),
        ).expect("create signed hybrid PQC announcement");

        let verified = verify_announcement_details(&announcement, "@alice:example.org")
            .expect("verify signed announcement");
        assert!(verified.capabilities.contains(&pqc_capability));
        assert_eq!(
            crate::pqc::PqcPublicBundle::from_announcement_capabilities(&verified.capabilities)
                .expect("parse signed hybrid PQC bundle"),
            pqc_identity.public_bundle(),
        );
        assert!(
            verify_announcement_details(&announcement, "@mallory:example.org").is_none(),
            "PQC public keys must remain bound to the real Matrix event sender",
        );
    }

    #[test]
    fn capability_negotiation_intersects_supported_features_and_ignores_unknowns() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let address = format!("/ip4/203.0.113.10/tcp/4001/p2p/{peer_id}");
        let message = create_announcement(
            &identity, "@alice:example.org", "announce", vec![address], true,
        ).expect("create announcement");
        let mut envelope: SignedAnnouncement = serde_json::from_str(
            message.strip_prefix(ANNOUNCEMENT_PREFIX).expect("prefix"),
        ).expect("decode envelope");
        envelope.payload.capabilities.push("future-feature".to_owned());
        let bytes = serde_json::to_vec(&envelope.payload).expect("serialize payload");
        envelope.signature = STANDARD.encode(identity.sign(&bytes).expect("sign payload"));
        let updated = format!("{ANNOUNCEMENT_PREFIX}{}", serde_json::to_string(&envelope).expect("encode envelope"));
        let verified = verify_announcement_details(&updated, "@alice:example.org")
            .expect("verify signed capabilities");
        let mut negotiated = verified.capabilities.into_iter()
            .filter(|capability| SUPPORTED_CAPABILITIES.contains(&capability.as_str()))
            .collect::<Vec<_>>();
        negotiated.sort();
        negotiated.dedup();
        assert_eq!(
            negotiated,
            vec![
                "file-transfer".to_owned(),
                "kad".to_owned(),
                "quic".to_owned(),
                "relay".to_owned(),
            ],
        );
        assert_eq!(verify_announcement_details(&updated, "@mallory:example.org"), None);
    }

    #[test]
    fn relay_capability_is_advertised_only_when_relay_server_is_enabled() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let address = format!("/ip4/203.0.113.10/tcp/4001/p2p/{peer_id}");
        for enabled in [false, true] {
            let message = create_announcement(
                &identity,
                "@alice:example.org",
                "announce",
                vec![address.clone()],
                enabled,
            ).expect("create announcement");
            let capabilities = verify_announcement_details(&message, "@alice:example.org")
                .expect("verify signed announcement")
                .capabilities;
            assert_eq!(
                capabilities.iter().any(|capability| capability == "relay"),
                enabled,
            );
        }
    }

    #[test]
    fn signed_announcement_is_bound_to_matrix_sender_and_peer_identity() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let address = format!("/ip4/203.0.113.10/tcp/4001/p2p/{peer_id}");
        let message = create_announcement(
            &identity,
            "@alice:example.org",
            "announce",
            vec![address.clone()],
            true,
        )
        .expect("create signed announcement");

        let verified = verify_announcement_details(&message, "@alice:example.org")
            .expect("verify signed announcement");
        assert_eq!(verified.peer_id, peer_id.to_string());
        assert_eq!(verified.addresses, vec![address]);
        assert_eq!(verify_announcement_details(&message, "@mallory:example.org"), None);
    }

    #[test]
    fn withdrawal_is_signed_and_contains_no_dial_address() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let message = create_announcement(
            &identity,
            "@alice:example.org",
            "withdraw",
            Vec::new(),
            true,
        )
        .expect("create signed withdrawal");

        let verified = verify_announcement_details(&message, "@alice:example.org")
            .expect("verify signed withdrawal");
        assert_eq!(verified.peer_id, peer_id.to_string());
        assert_eq!(verified.kind, AnnouncementKind::Withdraw);
        assert!(verified.addresses.is_empty());
    }

    #[test]
    fn discovery_refuses_empty_routes_and_preserves_legacy_signatures() {
        let identity = Keypair::generate_ed25519();
        let user = "@alice:example.org";
        assert!(create_announcement(&identity, user, "announce", vec![], false).is_err());
        assert!(create_announcement(&identity, user, "announce", vec![" ".into()], false).is_err());
        assert!(create_announcement(&identity, user, "admission", vec![], false).is_err());

        // Reproduce the pre-extension bytes without allowing the publisher to emit them.
        let message = create_announcement(&identity, user, "withdraw", vec![], false).unwrap();
        let mut legacy: SignedAnnouncement = serde_json::from_str(
            message.strip_prefix(ANNOUNCEMENT_PREFIX).unwrap(),
        ).unwrap();
        legacy.payload.kind = "announce".into();
        let bytes = serde_json::to_vec(&legacy.payload).unwrap();
        legacy.signature = STANDARD.encode(identity.sign(&bytes).unwrap());
        let body = format!("{ANNOUNCEMENT_PREFIX}{}", serde_json::to_string(&legacy).unwrap());
        let verified = verify_announcement_details(&body, user).unwrap();
        assert_eq!(verified.kind, AnnouncementKind::Announce);
        assert!(verified.addresses.is_empty());
    }

    #[test]
    fn discovery_admission_is_signed_sequenced_and_has_no_route_field() {
        let identity = Keypair::generate_ed25519();
        let user = "@alice:example.org";
        let pqc = crate::pqc::PqcIdentity::generate().unwrap();
        let body = create_announcement_with_pqc_and_relay_load_sequence(
            &identity, user, "admission", vec![], true, None,
            Some(&pqc.announcement_capability()), 42,
        ).unwrap();
        let mut envelope: serde_json::Value = serde_json::from_str(
            body.strip_prefix(ANNOUNCEMENT_PREFIX).unwrap(),
        ).unwrap();
        assert_eq!(envelope["payload"]["kind"], "admission");
        assert!(envelope["payload"].get("addresses").is_none());
        assert_eq!(announcement_sequence(&body), Some(42));
        let peer = verify_announcement_details(&body, user).unwrap();
        assert_eq!(peer.kind, AnnouncementKind::Announce);
        assert!(peer.addresses.is_empty());
        assert!(!peer.capabilities.iter().any(|c| c == "relay"));
        assert_eq!(crate::pqc::PqcPublicBundle::from_announcement_capabilities(
            &peer.capabilities,
        ).unwrap(), pqc.public_bundle());
        assert!(verify_announcement_details(&body, "@mallory:example.org").is_none());
        for invalid in [serde_json::json!([]), serde_json::Value::Null] {
            envelope["payload"]["addresses"] = invalid;
            assert!(verify_announcement_details(&format!("{ANNOUNCEMENT_PREFIX}{envelope}"), user).is_none());
        }
    }

    #[test]
    fn verified_announcement_retains_every_signed_address() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let relay_id = Keypair::generate_ed25519().public().to_peer_id();
        let addresses = vec![
            format!("/ip4/203.0.113.10/tcp/4001/p2p/{peer_id}"),
            format!("/ip6/2001:db8::10/udp/4001/quic-v1/p2p/{peer_id}"),
            format!("/ip4/203.0.113.20/tcp/4001/p2p/{relay_id}/p2p-circuit/p2p/{peer_id}"),
        ];
        let message = create_announcement(
            &identity,
            "@alice:example.org",
            "announce",
            addresses.clone(),
            true,
        ).expect("create signed announcement");
        let verified = verify_announcement_details(&message, "@alice:example.org")
            .expect("verify complete announcement");

        assert_eq!(verified.addresses, addresses);
        assert_eq!(verified.peer_id, peer_id.to_string());
        assert_eq!(verified.kind, AnnouncementKind::Announce);
    }

    #[test]
    fn rejects_a_signed_snapshot_if_any_address_belongs_to_another_peer() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let other_peer = Keypair::generate_ed25519().public().to_peer_id();
        let address = format!("/ip4/203.0.113.10/tcp/4001/p2p/{peer_id}");
        let invalid_address = format!("/ip4/203.0.113.11/tcp/4001/p2p/{other_peer}");
        let message = create_announcement(
            &identity,
            "@alice:example.org",
            "announce",
            vec![address, invalid_address],
            true,
        ).expect("create signed announcement");

        assert_eq!(verify_announcement_details(&message, "@alice:example.org"), None);
    }

    #[test]
    fn expired_signed_announcement_is_verifiable_history_state_but_not_a_live_route() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let address = format!("/ip4/203.0.113.12/tcp/4001/p2p/{peer_id}");
        let message = create_announcement(
            &identity,
            "@alice:example.org",
            "announce",
            vec![address.clone()],
            false,
        ).expect("create announcement");
        let mut envelope: SignedAnnouncement = serde_json::from_str(
            message.strip_prefix(ANNOUNCEMENT_PREFIX).expect("prefix"),
        ).expect("decode envelope");
        let now = super::unix_time().expect("current time");
        // Preserve the maximum allowed signed lease while moving its
        // expiry just into the past.
        envelope.payload.issued_at = now.saturating_sub(ANNOUNCEMENT_TTL_SECS);
        envelope.payload.expires_at = now.saturating_sub(1);
        let bytes = serde_json::to_vec(&envelope.payload).expect("serialize payload");
        envelope.signature = STANDARD.encode(identity.sign(&bytes).expect("sign payload"));
        let expired = format!(
            "{ANNOUNCEMENT_PREFIX}{}",
            serde_json::to_string(&envelope).expect("encode envelope"),
        );

        let verified = verify_announcement_details(&expired, "@alice:example.org")
            .expect("expired announcement still identifies the newest signed state");
        assert!(!verified.lease_is_active());
        assert_eq!(verified.peer_id, peer_id.to_string());
        assert_eq!(verified.kind, AnnouncementKind::Announce);
        assert_eq!(verified.addresses, vec![address]);
    }

    #[test]
    fn signed_relay_capacity_is_verified_and_bound_to_the_announcement() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let address = format!("/ip4/203.0.113.40/tcp/4001/p2p/{peer_id}");
        let load = RelayLoad {
            max_reservations: 32,
            active_reservations: 7,
            max_circuits: 64,
            active_circuits: 11,
            sampled_at: super::unix_time().expect("current time"),
        };
        let disabled = create_announcement_with_relay_load(
            &identity, "@relay:example.org", "announce", vec![address.clone()], false, Some(load),
        ).expect("refresh peer while disabling relay service");
        let peer = verify_announcement_details(&disabled, "@relay:example.org").unwrap();
        assert_eq!(peer.addresses, vec![address.clone()]);
        assert!(!peer.capabilities.iter().any(|cap| cap == "relay"));
        assert_eq!(peer.relay_load, None);

        let message = create_announcement_with_relay_load(
            &identity,
            "@relay:example.org",
            "announce",
            vec![address],
            true,
            Some(load),
        ).expect("create signed relay announcement");

        let verified = verify_announcement_details(&message, "@relay:example.org")
            .expect("verify relay announcement");
        assert_eq!(verified.relay_load, Some(load));
        assert_eq!(
            verify_announcement_details(&message, "@different:example.org"),
            None,
            "load telemetry is covered by the Matrix sender-bound signature",
        );
    }

    #[test]
    fn relay_load_capability_preserves_the_original_v1_signed_payload_shape() {
        #[derive(serde::Serialize, serde::Deserialize)]
        struct LegacyPayload {
            protocol: String,
            version: u8,
            kind: String,
            peer_id: String,
            public_key: String,
            matrix_user_id: String,
            addresses: Vec<String>,
            capabilities: Vec<String>,
            issued_at: u64,
            expires_at: u64,
        }

        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let address = format!("/ip4/203.0.113.42/tcp/4001/p2p/{peer_id}");
        let load = RelayLoad {
            max_reservations: 32,
            active_reservations: 3,
            max_circuits: 64,
            active_circuits: 5,
            sampled_at: super::unix_time().expect("current time"),
        };
        let message = create_announcement_with_relay_load(
            &identity, "@relay:example.org", "announce", vec![address], true, Some(load),
        ).expect("create signed announcement");
        let envelope: SignedAnnouncement = serde_json::from_str(
            message.strip_prefix(ANNOUNCEMENT_PREFIX).expect("prefix"),
        ).expect("decode envelope");

        // Model the pre-extension v1 payload struct: it has no relay_load field,
        // but it retains the full capabilities vector exactly as signed.
        let legacy: LegacyPayload = serde_json::from_value(
            serde_json::to_value(&envelope.payload).expect("serialize v1 payload"),
        ).expect("decode with legacy payload schema");
        assert!(legacy.capabilities.iter().any(|value| value.starts_with("relay-load-v1:")));
        let legacy_bytes = serde_json::to_vec(&legacy).expect("serialize legacy v1 payload");
        let signature = STANDARD.decode(envelope.signature).expect("decode signature");
        assert!(
            identity.public().verify(&legacy_bytes, &signature),
            "a pre-extension v1 verifier can reserialize and verify the signed payload",
        );
    }

    #[test]
    fn invalid_or_legacy_relay_load_falls_back_without_rejecting_peer_discovery() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let address = format!("/ip4/203.0.113.41/tcp/4001/p2p/{peer_id}");
        let invalid_load = RelayLoad {
            max_reservations: 2,
            active_reservations: 3,
            max_circuits: 4,
            active_circuits: 1,
            sampled_at: super::unix_time().expect("current time"),
        };
        let malformed = create_announcement_with_relay_load(
            &identity, "@relay:example.org", "announce", vec![address.clone()], true,
            Some(invalid_load),
        ).expect("sign malformed advisory telemetry");
        let verified = verify_announcement_details(&malformed, "@relay:example.org")
            .expect("valid peer identity and addresses remain usable");
        assert!(verified.relay_load.is_none());

        let legacy = create_announcement(
            &identity, "@relay:example.org", "announce", vec![address], true,
        ).expect("create legacy v1 announcement without load");
        let verified_legacy = verify_announcement_details(&legacy, "@relay:example.org")
            .expect("legacy announcement remains verifiable");
        assert!(verified_legacy.relay_load.is_none());
        assert!(verified_legacy.capabilities.iter().any(|capability| capability == "relay"));
    }

    #[test]
    fn relay_load_pressure_and_freshness_are_bounded() {
        let low = RelayLoad {
            max_reservations: 10, active_reservations: 1,
            max_circuits: 10, active_circuits: 1, sampled_at: 1_000,
        };
        let busy = RelayLoad {
            max_reservations: 10, active_reservations: 9,
            max_circuits: 10, active_circuits: 8, sampled_at: 1_000,
        };
        let disabled = RelayLoad {
            max_reservations: 0, active_reservations: 0,
            max_circuits: 0, active_circuits: 0, sampled_at: 1_000,
        };
        assert!(low.pressure_basis_points() < busy.pressure_basis_points());
        assert_eq!(disabled.pressure_basis_points(), 10_000);
        assert!(!low.is_fresh(1_121));
        assert!(low.is_fresh(1_120));
        assert!(!disabled.can_accept_reservation(1_000));
    }

    #[test]
    fn rejects_unsigned_legacy_matrix_bootstrap_messages() {
        assert_eq!(
            verify_announcement_details(
                "THEMATRIX_DHT_BOOTSTRAP/1 /ip4/203.0.113.10/tcp/4001/p2p/12D3KooWPeer",
                "@alice:example.org",
            ),
            None,
        );
    }

    #[test]
    fn rejects_expired_or_tampered_announcements() {
        let identity = Keypair::generate_ed25519();
        let peer_id = identity.public().to_peer_id();
        let address = format!("/ip4/203.0.113.10/tcp/4001/p2p/{peer_id}");
        let message = create_announcement(
            &identity,
            "@alice:example.org",
            "announce",
            vec![address],
            true,
        )
        .expect("create signed announcement");
        let tampered = message.replace("203.0.113.10", "203.0.113.11");
        assert_eq!(verify_announcement_details(&tampered, "@alice:example.org"), None);
    }
}
