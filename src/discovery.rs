//! Signed, versioned peer announcements carried by an encrypted Matrix room.
use std::{str::FromStr, time::{SystemTime, UNIX_EPOCH}};

use anyhow::{Context, Result};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use libp2p::{Multiaddr, PeerId, identity::{Keypair, PublicKey}, multiaddr::Protocol};
use serde::{Deserialize, Serialize};

pub const ANNOUNCEMENT_PREFIX: &str = "THEMATRIX_DISCOVERY/1 ";
const PROTOCOL: &str = "thematrix.discovery";
const VERSION: u8 = 1;
pub const ANNOUNCEMENT_TTL_SECS: u64 = 15 * 60;
const MAX_CLOCK_SKEW_SECS: u64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AnnouncementPayload {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SignedAnnouncement {
    payload: AnnouncementPayload,
    signature: String,
}

/// Build a signed announcement. The Matrix sender is included in the signed
/// payload so a room member cannot simply replay another member's peer record.
pub fn create_announcement(
    identity: &Keypair,
    matrix_user_id: &str,
    kind: &str,
    addresses: Vec<String>,
    relay_server_enabled: bool,
) -> Result<String> {
    let now = unix_time()?;
    let public_key = identity.public();
    let peer_id = public_key.to_peer_id();
    let mut capabilities = vec![
        "kad".to_owned(),
        "file-transfer".to_owned(),
        "quic".to_owned(),
    ];
    if relay_server_enabled {
        capabilities.push("relay".to_owned());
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

/// Verify an announcement against the actual Matrix event sender. Returns
/// the advertised peer ID and its first valid address; withdrawals have no
/// address. Malformed, expired, misattributed, or incorrectly signed events
/// are ignored.
pub fn verify_announcement(body: &str, matrix_sender: &str) -> Option<(String, Option<String>)> {
    let json = body.strip_prefix(ANNOUNCEMENT_PREFIX)?;
    let envelope: SignedAnnouncement = serde_json::from_str(json).ok()?;
    let payload = envelope.payload;
    if payload.protocol != PROTOCOL
        || payload.version != VERSION
        || payload.matrix_user_id != matrix_sender
        || payload.peer_id.trim().is_empty()
        || !payload.capabilities.iter().any(|capability| capability == "kad")
        || !matches!(payload.kind.as_str(), "announce" | "withdraw")
        || payload.addresses.len() > 16
        || payload.addresses.iter().any(|address| address.len() > 512)
        || payload.capabilities.len() > 16
    {
        return None;
    }

    if (payload.kind == "withdraw" && !payload.addresses.is_empty())
        || (payload.kind == "announce" && payload.addresses.is_empty())
    {
        return None;
    }

    let now = unix_time().ok()?;
    if payload.issued_at > now.saturating_add(MAX_CLOCK_SKEW_SECS)
        || payload.expires_at <= now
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

    if payload.kind == "withdraw" {
        return Some((peer_id.to_string(), None));
    }

    let address = payload.addresses.into_iter().find(|candidate| {
        let Ok(multiaddr) = candidate.parse::<Multiaddr>() else {
            return false;
        };
        matches!(multiaddr.iter().last(), Some(Protocol::P2p(id)) if id == peer_id)
    })?;
    Some((peer_id.to_string(), Some(address)))
}


/// Capabilities this client understands for protocol v1.
pub const SUPPORTED_CAPABILITIES: &[&str] = &["kad", "file-transfer", "relay", "quic"];

/// Return the authenticated intersection between the remote announcement and
/// this implementation's feature set. Unknown optional capabilities are
/// ignored; Kademlia remains mandatory for discovery announcements.
pub fn negotiated_capabilities(body: &str, matrix_sender: &str) -> Option<Vec<String>> {
    verify_announcement(body, matrix_sender)?;
    let envelope: SignedAnnouncement =
        serde_json::from_str(body.strip_prefix(ANNOUNCEMENT_PREFIX)?).ok()?;
    let mut negotiated = envelope.payload.capabilities.into_iter()
        .filter(|capability| SUPPORTED_CAPABILITIES.contains(&capability.as_str()))
        .collect::<Vec<_>>();
    negotiated.sort();
    negotiated.dedup();
    Some(negotiated)
}

fn unix_time() -> Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is before the Unix epoch")?
        .as_secs())
}

#[cfg(test)]
mod tests {
    use super::{create_announcement, negotiated_capabilities, verify_announcement, SignedAnnouncement, ANNOUNCEMENT_PREFIX, STANDARD};
    use base64::Engine as _;
    use libp2p::identity::Keypair;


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
        assert_eq!(
            negotiated_capabilities(&updated, "@alice:example.org"),
            Some(vec![
                "file-transfer".to_owned(),
                "kad".to_owned(),
                "quic".to_owned(),
                "relay".to_owned(),
            ]),
        );
        assert_eq!(negotiated_capabilities(&updated, "@mallory:example.org"), None);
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
            let capabilities = negotiated_capabilities(&message, "@alice:example.org")
                .expect("verify signed announcement");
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

        assert_eq!(
            verify_announcement(&message, "@alice:example.org"),
            Some((peer_id.to_string(), Some(address)))
        );
        assert_eq!(verify_announcement(&message, "@mallory:example.org"), None);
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

        assert_eq!(
            verify_announcement(&message, "@alice:example.org"),
            Some((peer_id.to_string(), None))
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
        assert_eq!(verify_announcement(&tampered, "@alice:example.org"), None);
    }
}
