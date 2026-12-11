//! Bounded REST/HTTP directory API carried over authenticated libp2p substreams.
//!
//! The HTTP/1.1 messages are transported by a dedicated request-response protocol.
//! TCP connections multiplex the stream with Yamux; QUIC uses its native streams.
//! There is no additional TCP listener or unauthenticated public HTTP service.

use std::{
    collections::HashMap,
    future::Future,
    path::Path,
    io,
    pin::Pin,
    time::{SystemTime, UNIX_EPOCH},
};

use futures::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use anyhow::{Context, Result};
use libp2p::{PeerId, StreamProtocol, request_response};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::discovery::{AnnouncementKind, RelayLoad, VerifiedAnnouncement};

pub const PROTOCOL: &str = "/thematrix/relay-directory-http/1.0.0";
pub const API_VERSION: u8 = 1;
pub const MAX_DIRECTORY_RECORDS: usize = 16_384;
pub const MAX_DIRECTORY_PAGE_SIZE: usize = 64;
/// Older v1 directory peers send one unpaged response capped at 256 records.
pub const LEGACY_DIRECTORY_SNAPSHOT_LIMIT: usize = 256;
pub const MAX_SIGNED_ANNOUNCEMENT_BYTES: usize = 16 * 1024;
const MAX_HTTP_REQUEST_BYTES: usize = 32 * 1024;
const MAX_HTTP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
pub struct HttpCodec;

impl request_response::Codec for HttpCodec {
    type Protocol = StreamProtocol;
    type Request = String;
    type Response = String;

    fn read_request<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        _protocol: &'b Self::Protocol,
        io: &'c mut T,
    ) -> Pin<Box<dyn Future<Output = io::Result<Self::Request>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: AsyncRead + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let mut bytes = Vec::new();
            let mut limited = io.take((MAX_HTTP_REQUEST_BYTES + 1) as u64);
            limited.read_to_end(&mut bytes).await?;
            if bytes.len() > MAX_HTTP_REQUEST_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "relay-directory HTTP request exceeds its size limit"));
            }
            String::from_utf8(bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        })
    }

    fn read_response<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        _protocol: &'b Self::Protocol,
        io: &'c mut T,
    ) -> Pin<Box<dyn Future<Output = io::Result<Self::Response>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: AsyncRead + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            let mut bytes = Vec::new();
            let mut limited = io.take((MAX_HTTP_RESPONSE_BYTES + 1) as u64);
            limited.read_to_end(&mut bytes).await?;
            if bytes.len() > MAX_HTTP_RESPONSE_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "relay-directory HTTP response exceeds its size limit"));
            }
            String::from_utf8(bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        })
    }

    fn write_request<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        _protocol: &'b Self::Protocol,
        io: &'c mut T,
        request: Self::Request,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: AsyncWrite + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            if request.len() > MAX_HTTP_REQUEST_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "relay-directory HTTP request exceeds its size limit"));
            }
            io.write_all(request.as_bytes()).await?;
            io.close().await
        })
    }

    fn write_response<'a, 'b, 'c, 'async_trait, T>(
        &'a mut self,
        _protocol: &'b Self::Protocol,
        io: &'c mut T,
        response: Self::Response,
    ) -> Pin<Box<dyn Future<Output = io::Result<()>> + Send + 'async_trait>>
    where
        'a: 'async_trait,
        'b: 'async_trait,
        'c: 'async_trait,
        T: AsyncWrite + Unpin + Send + 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            if response.len() > MAX_HTTP_RESPONSE_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "relay-directory HTTP response exceeds its size limit"));
            }
            io.write_all(response.as_bytes()).await?;
            io.close().await
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayDirectoryRecord {
    pub peer_id: String,
    pub matrix_user_id: String,
    /// Original signed Matrix discovery envelope. Forwarders never re-sign it.
    pub signed_announcement: String,
    pub issued_at: u64,
    pub expires_at: u64,
    /// Origin-signed epoch-nanosecond revision; zero denotes a legacy v1 announcement.
    #[serde(default)]
    pub sequence: u64,
    pub addresses: Vec<String>,
    pub relay_load: Option<RelayLoad>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayDirectorySnapshot {
    pub api_version: u8,
    pub room_id: String,
    /// Highest durable origin revision included in this snapshot.
    pub revision: u64,
    pub generated_at: u64,
    #[serde(default)]
    pub total_records: usize,
    #[serde(default)]
    pub total_tombstones: usize,
    #[serde(default)]
    pub next_cursor: Option<usize>,
    #[serde(default)]
    pub next_tombstone_cursor: Option<usize>,
    /// Hash of the complete sorted directory state. Follow-up pages must present
    /// this token so concurrent room changes cannot shift offset pagination.
    #[serde(default)]
    pub snapshot_id: String,
    pub records: Vec<RelayDirectoryRecord>,
    #[serde(default)]
    pub tombstones: Vec<RelayDirectoryTombstone>,
}

/// A signed origin withdrawal retained after the live route is removed. Tombstones
/// are room-scoped and expire with the original signed announcement lease.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayDirectoryTombstone {
    pub room_id: String,
    pub peer_id: String,
    pub matrix_user_id: String,
    pub issued_at: u64,
    pub expires_at: u64,
    pub sequence: u64,
    pub signed_announcement: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SyncRequest {
    room_id: String,
    #[serde(default)]
    since: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ErrorBody {
    error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RelayRoutes {
    peer_id: String,
    direct: Vec<String>,
    circuits: Vec<String>,
    expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RelayHealth {
    peer_id: String,
    record_valid: bool,
    capacity_fresh: bool,
    relay_load: Option<RelayLoad>,
    expires_at: u64,
}

/// Build a room-scoped directory from verified announcements without tombstones.
/// This compatibility helper is used by the focused relay-directory unit tests.
#[cfg(test)]
pub fn snapshot_for_room(
    room_id: &str,
    announcements: &HashMap<PeerId, VerifiedAnnouncement>,
    now: u64,
) -> RelayDirectorySnapshot {
    snapshot_for_room_with_tombstones(room_id, announcements, &[], now)
}

/// Every mutation invalidates dependent views, including updates through borrowed maps.
pub struct VersionedMap<K, V> {
    map: HashMap<K, V>,
    generation: u64,
}
impl<K,V> From<HashMap<K,V>> for VersionedMap<K,V> {
    fn from(map: HashMap<K,V>) -> Self { Self { map, generation: 0 } }
}
impl<K,V> std::ops::Deref for VersionedMap<K,V> {
    type Target = HashMap<K,V>;
    fn deref(&self) -> &Self::Target { &self.map }
}
impl<K,V> std::ops::DerefMut for VersionedMap<K,V> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        self.generation = self.generation.wrapping_add(1);
        &mut self.map
    }
}

#[derive(Default)]
pub struct SnapshotCache {
    snapshot: Option<RelayDirectorySnapshot>,
    generations: (u64, u64),
    expires_at: u64,
}

impl SnapshotCache {
    pub fn get(&mut self, room: &str, announcements: &VersionedMap<PeerId, VerifiedAnnouncement>,
        tombstones: &VersionedMap<String, RelayDirectoryTombstone>, now: u64) -> &RelayDirectorySnapshot {
        let generations = (announcements.generation, tombstones.generation);
        if self.generations != generations || now >= self.expires_at
            || self.snapshot.as_ref().is_none_or(|s| s.room_id != room || now < s.generated_at) {
            self.expires_at = announcements.values().map(|a| a.expires_at)
                .chain(tombstones.values().map(|t| t.expires_at)).filter(|&t| t > now).min().unwrap_or(u64::MAX);
            self.snapshot = Some(snapshot_for_room_with_tombstones(room, announcements,
                &tombstones.values().cloned().collect::<Vec<_>>(), now));
            self.generations = generations;
        }
        self.snapshot.as_ref().expect("directory cache initialized")
    }
}

pub fn snapshot_for_room_with_tombstones(
    room_id: &str,
    announcements: &HashMap<PeerId, VerifiedAnnouncement>,
    tombstones: &[RelayDirectoryTombstone],
    now: u64,
) -> RelayDirectorySnapshot {
    let mut records = announcements.values()
        .filter(|announcement| {
            announcement.kind == AnnouncementKind::Announce
                && announcement.expires_at > now
                && announcement.capabilities.iter().any(|capability| capability == "relay")
                && !announcement.signed_announcement.is_empty()
                && announcement.signed_announcement.len() <= MAX_SIGNED_ANNOUNCEMENT_BYTES
                && announcement.addresses.len() <= 16
        })
        .map(|announcement| RelayDirectoryRecord {
            peer_id: announcement.peer_id.clone(),
            matrix_user_id: announcement.matrix_user_id.clone(),
            signed_announcement: announcement.signed_announcement.clone(),
            issued_at: announcement.issued_at,
            expires_at: announcement.expires_at,
            sequence: crate::discovery::announcement_sequence(&announcement.signed_announcement)
                .filter(|sequence| *sequence > 0)
                .unwrap_or_else(|| announcement.issued_at.saturating_mul(1_000_000_000)),
            addresses: announcement.addresses.clone(),
            relay_load: announcement.relay_load,
        })
        .collect::<Vec<_>>();
    records.sort_by(|left, right| left.peer_id.cmp(&right.peer_id));
    let total_records = records.len();
    records.truncate(MAX_DIRECTORY_RECORDS);

    let mut tombstones = tombstones.iter()
        .filter(|tombstone| tombstone.room_id == room_id
            && tombstone.expires_at > now
            && tombstone.signed_announcement.len() <= MAX_SIGNED_ANNOUNCEMENT_BYTES)
        .cloned()
        .collect::<Vec<_>>();
    tombstones.sort_by(|left, right| left.peer_id.cmp(&right.peer_id));
    if tombstones.len() > MAX_DIRECTORY_RECORDS {
        tombstones.drain(..tombstones.len() - MAX_DIRECTORY_RECORDS);
    }

    let revision = records.iter().map(|record| record.sequence)
        .chain(tombstones.iter().map(|tombstone| tombstone.sequence))
        .max().unwrap_or(0);
    let mut hasher = Sha256::new();
    for record in &records {
        hasher.update((record.peer_id.len() as u64).to_be_bytes());
        hasher.update(record.peer_id.as_bytes());
        hasher.update((record.signed_announcement.len() as u64).to_be_bytes());
        hasher.update(record.signed_announcement.as_bytes());
    }
    for tombstone in &tombstones {
        hasher.update((tombstone.peer_id.len() as u64).to_be_bytes());
        hasher.update(tombstone.peer_id.as_bytes());
        hasher.update((tombstone.signed_announcement.len() as u64).to_be_bytes());
        hasher.update(tombstone.signed_announcement.as_bytes());
    }
    let snapshot_id = hex::encode(hasher.finalize());
    RelayDirectorySnapshot {
        api_version: API_VERSION,
        room_id: room_id.to_owned(),
        revision,
        generated_at: now,
        total_records,
        total_tombstones: tombstones.len(),
        next_cursor: None,
        next_tombstone_cursor: None,
        snapshot_id,
        records,
        tombstones,
    }
}

pub fn build_http_request(method: &str, path: &str, body: &str) -> String {
    format!(
        "{method} {path} HTTP/1.1\r\nHost: thematrix-p2p\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

pub fn parse_http_request(raw: &str) -> io::Result<HttpRequest> {
    let (start_line, _headers, body) = split_http_message(raw, MAX_HTTP_REQUEST_BYTES)?;
    let mut parts = start_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    let version = parts.next().unwrap_or_default();
    if parts.next().is_some()
        || !matches!(method, "GET" | "POST")
        || version != "HTTP/1.1"
        || !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('#')
        || path.bytes().any(|byte| byte.is_ascii_control() || byte == b' ')
    {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid relay-directory HTTP request line"));
    }
    Ok(HttpRequest { method: method.to_owned(), path: path.to_owned(), body })
}

pub fn parse_http_response(raw: &str) -> io::Result<HttpResponse> {
    let (start_line, _headers, body) = split_http_message(raw, MAX_HTTP_RESPONSE_BYTES)?;
    let mut parts = start_line.split_whitespace();
    if parts.next() != Some("HTTP/1.1") {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid relay-directory HTTP status line"));
    }
    let status = parts.next().and_then(|value| value.parse::<u16>().ok())
        .filter(|status| (100..=599).contains(status))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid relay-directory HTTP status"))?;
    Ok(HttpResponse { status, body })
}

fn split_http_message(raw: &str, maximum: usize) -> io::Result<(String, HashMap<String, String>, String)> {
    if raw.len() > maximum {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "HTTP message exceeds its size limit"));
    }
    let separator = raw.find("\r\n\r\n")
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "HTTP message has no header terminator"))?;
    let header = &raw[..separator];
    let body = &raw[separator + 4..];
    let mut lines = header.split("\r\n");
    let start_line = lines.next().unwrap_or_default();
    if start_line.is_empty() || start_line.len() > 2048 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP start line"));
    }
    let mut headers = HashMap::new();
    for line in lines {
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "folded HTTP headers are not supported"));
        }
        let (name, value) = line.split_once(':')
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "malformed HTTP header"))?;
        if name.is_empty() || !name.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP header name"));
        }
        let key = name.to_ascii_lowercase();
        if headers.insert(key, value.trim().to_owned()).is_some() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "duplicate HTTP headers are not supported"));
        }
    }
    if headers.contains_key("transfer-encoding") {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "chunked transfer encoding is not supported"));
    }
    let expected_body_len = headers.get("content-length")
        .map(|value| value.parse::<usize>())
        .transpose()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid HTTP Content-Length"))?
        .unwrap_or(0);
    if expected_body_len != body.len() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "HTTP Content-Length does not match the received body"));
    }
    Ok((start_line.to_owned(), headers, body.to_owned()))
}

pub fn http_response(status: u16, body: &str) -> String {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Content Too Large",
        507 => "Insufficient Storage",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

fn json_response<T: Serialize>(status: u16, value: &T) -> String {
    match serde_json::to_string(value) {
        Ok(body) if body.len() <= MAX_HTTP_RESPONSE_BYTES => http_response(status, &body),
        _ => error_response(413, "relay directory response exceeds its size limit"),
    }
}

fn error_response(status: u16, message: &str) -> String {
    json_response_without_fallback(status, &ErrorBody { error: message.to_owned() })
}

fn json_response_without_fallback<T: Serialize>(status: u16, value: &T) -> String {
    let body = serde_json::to_string(value).unwrap_or_else(|_| "{\"error\":\"serialization failure\"}".to_owned());
    http_response(status, &body)
}

fn query_string(path: &str, key: &str) -> Option<String> {
    path.split_once('?')?.1.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| value.to_owned())
    })
}

fn query_usize(path: &str, key: &str) -> Option<usize> {
    path.split_once('?')?.1.split('&').find_map(|pair| {
        let (name, value) = pair.split_once('=')?;
        (name == key).then(|| value.parse::<usize>().ok()).flatten()
    })
}

fn page_snapshot(snapshot: &RelayDirectorySnapshot, path: &str) -> RelayDirectorySnapshot {
    let record_start = query_usize(path, "cursor").unwrap_or(0).min(snapshot.records.len());
    let tombstone_start = query_usize(path, "tombstone_cursor").unwrap_or(0).min(snapshot.tombstones.len());
    let requested = query_usize(path, "limit").unwrap_or(MAX_DIRECTORY_PAGE_SIZE);
    let limit = requested.clamp(1, MAX_DIRECTORY_PAGE_SIZE);
    let record_end = record_start.saturating_add(limit).min(snapshot.records.len());
    let tombstone_end = tombstone_start.saturating_add(limit).min(snapshot.tombstones.len());
    RelayDirectorySnapshot {
        api_version: snapshot.api_version, room_id: snapshot.room_id.clone(),
        generated_at: snapshot.generated_at, revision: snapshot.revision, snapshot_id: snapshot.snapshot_id.clone(),
        total_records: snapshot.total_records, total_tombstones: snapshot.total_tombstones,
        next_cursor: (record_end < snapshot.records.len()).then_some(record_end),
        next_tombstone_cursor: (tombstone_end < snapshot.tombstones.len()).then_some(tombstone_end),
        records: snapshot.records[record_start..record_end].to_vec(),
        tombstones: snapshot.tombstones[tombstone_start..tombstone_end].to_vec(),
    }
}

/// Serve one REST request. The caller must perform authenticated selected-room
/// membership and block-list checks before invoking this function.
#[cfg(any(test, feature = "swarm-stress"))]
pub fn handle_http_request(
    raw_request: &str,
    authorized_peer: bool,
    snapshot: Option<RelayDirectorySnapshot>,
) -> String {
    handle_cached_request(raw_request, authorized_peer, snapshot.as_ref())
}

pub fn handle_cached_request(raw_request: &str, authorized_peer: bool, snapshot: Option<&RelayDirectorySnapshot>) -> String {
    if !authorized_peer {
        return error_response(403, "requesting peer is not authorized in the selected room");
    }
    let request = match parse_http_request(raw_request) {
        Ok(request) => request,
        Err(error) => return error_response(400, &error.to_string()),
    };
    let Some(snapshot) = snapshot else {
        return error_response(503, "no selected room is available for relay discovery");
    };
    if snapshot.total_records > MAX_DIRECTORY_RECORDS {
        return error_response(507, &format!("room has {} eligible relays; capacity is {MAX_DIRECTORY_RECORDS}", snapshot.total_records));
    }
    if let Some(expected_snapshot) = query_string(&request.path, "snapshot_id")
        && expected_snapshot != snapshot.snapshot_id
    {
        return error_response(409, "relay directory changed during pagination; restart from cursor zero");
    }
    let route = request.path.split('?').next().unwrap_or_default();
    if request.method == "GET" && request.body.is_empty()
        && matches!(route, "/v1/relays" | "/v1/relay-directory")
    {
        // A scalar since value cannot represent independent sequence watermarks
        // for multiple peer origins. Return the authoritative full paginated room
        // snapshot; consumers apply per-origin signed revisions idempotently.
        return json_response(200, &page_snapshot(snapshot, &request.path));
    }

    if request.method == "POST" && route == "/v1/relay-directory/sync" {
        let sync: SyncRequest = match serde_json::from_str(&request.body) {
            Ok(sync) => sync,
            Err(_) => return error_response(400, "sync body must contain a valid JSON room_id and optional since revision"),
        };
        if sync.room_id != snapshot.room_id {
            return error_response(409, "requested room does not match the server's selected room");
        }
        // Keep accepting the legacy scalar hint, but never use it to suppress
        // records from another origin or a tombstone whose counter is lower.
        let _client_revision_hint = sync.since;
        return json_response(200, &page_snapshot(snapshot, &request.path));
    }

    if request.method == "GET" && request.body.is_empty() {
        let suffix = route.strip_prefix("/v1/relays/").unwrap_or_default();
        let parts = suffix.split('/').collect::<Vec<_>>();
        if (parts.len() == 1 || parts.len() == 2)
            && !parts[0].is_empty()
            && parts[0].parse::<PeerId>().is_ok()
        {
            let record = snapshot.records.iter().find(|record| record.peer_id == parts[0]);
            let Some(record) = record else {
                return error_response(404, "relay peer is not present in the selected-room directory");
            };
            if parts.len() == 1 {
                return json_response(200, record);
            }
            return match parts[1] {
                "routes" => {
                    let direct = record.addresses.iter()
                        .filter(|address| !address.contains("/p2p-circuit/"))
                        .cloned().collect();
                    let circuits = record.addresses.iter()
                        .filter(|address| address.contains("/p2p-circuit/"))
                        .cloned().collect();
                    json_response(200, &RelayRoutes {
                        peer_id: record.peer_id.clone(),
                        direct,
                        circuits,
                        expires_at: record.expires_at,
                    })
                }
                "health" => {
                    let now = unix_time_secs();
                    json_response(200, &RelayHealth {
                        peer_id: record.peer_id.clone(),
                        record_valid: record.expires_at > now,
                        capacity_fresh: record.relay_load.is_some_and(|load| load.is_fresh(now)),
                        relay_load: record.relay_load,
                        expires_at: record.expires_at,
                    })
                }
                _ => error_response(404, "unknown relay resource"),
            };
        }
    }

    if request.method != "GET" && request.method != "POST" {
        return error_response(405, "only GET and POST are supported");
    }
    error_response(404, "unknown relay-directory endpoint")
}

/// Load durable signed withdrawal tombstones for the current node.
pub async fn load_tombstones(path: &Path) -> Result<HashMap<String, RelayDirectoryTombstone>> {
    match tokio::fs::read(path).await {
        Ok(bytes) => {
            let records: Vec<RelayDirectoryTombstone> = serde_json::from_slice(&bytes)
                .with_context(|| format!("decode relay-directory tombstones at {}", path.display()))?;
            let mut records = records.into_iter()
                .map(|record| (record.peer_id.clone(), record))
                .collect::<HashMap<_, _>>();
            prune_tombstones(&mut records, unix_time_secs());
            Ok(records)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(HashMap::new()),
        Err(error) => Err(error).with_context(|| format!("read relay-directory tombstones at {}", path.display())),
    }
}

/// Prune expired withdrawals and retain only the newest bounded set in memory.
/// The caller persists after pruning so memory and disk expose the same journal.
pub fn prune_tombstones(
    records: &mut HashMap<String, RelayDirectoryTombstone>,
    now: u64,
) {
    records.retain(|_, record| record.expires_at > now);
    if records.len() <= MAX_DIRECTORY_RECORDS {
        return;
    }
    let mut oldest = records.iter()
        .map(|(peer_id, record)| (peer_id.clone(), record.sequence))
        .collect::<Vec<_>>();
    oldest.sort_by_key(|(_, sequence)| *sequence);
    let remove_count = records.len() - MAX_DIRECTORY_RECORDS;
    for (peer_id, _) in oldest.into_iter().take(remove_count) {
        records.remove(&peer_id);
    }
}

/// Persist bounded tombstones atomically. Only signed origin withdrawals are
/// stored; local Matrix membership revocations are enforced independently.
pub async fn save_tombstones(path: &Path, records: &HashMap<String, RelayDirectoryTombstone>) -> Result<()> {
    let mut values = records.values()
        .filter(|record| record.expires_at > unix_time_secs())
        .cloned()
        .collect::<Vec<_>>();
    values.sort_by(|left, right| left.peer_id.cmp(&right.peer_id));
    if values.len() > MAX_DIRECTORY_RECORDS {
        values.drain(..values.len() - MAX_DIRECTORY_RECORDS);
    }
    let bytes = serde_json::to_vec(&values).context("serialize relay-directory tombstones")?;
    let temporary = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
    let mut file = tokio::fs::OpenOptions::new().write(true).create_new(true).open(&temporary).await
        .with_context(|| format!("create relay-directory tombstone journal {}", temporary.display()))?;
    use tokio::io::AsyncWriteExt;
    if let Err(error) = async { file.write_all(&bytes).await?; file.sync_all().await }.await {
        drop(file);
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error).context("write relay-directory tombstone journal");
    }
    drop(file);
    if let Err(error) = tokio::fs::rename(&temporary, path).await {
        let _ = tokio::fs::remove_file(&temporary).await;
        return Err(error).with_context(|| format!("install relay-directory tombstones at {}", path.display()));
    }
    Ok(())
}

fn unix_time_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|duration| duration.as_secs()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::{AnnouncementKind, VerifiedAnnouncement};
    use libp2p::PeerId;

    fn fixture_snapshot() -> RelayDirectorySnapshot {
        let peer = PeerId::random();
        let address = format!("/ip4/192.0.2.10/tcp/4001/p2p/{peer}");
        RelayDirectorySnapshot {
            api_version: API_VERSION,
            room_id: "!room:example.org".to_owned(),
            revision: 42_000_000_000,
            generated_at: 42,
            total_records: 1,
            total_tombstones: 0,
            next_cursor: None,
            next_tombstone_cursor: None,
            snapshot_id: "fixture-snapshot".to_owned(),
            records: vec![RelayDirectoryRecord {
                peer_id: peer.to_string(),
                matrix_user_id: "@relay:example.org".to_owned(),
                signed_announcement: "THEMATRIX_DISCOVERY/1 signed-fixture".to_owned(),
                issued_at: 42,
                expires_at: 900,
                sequence: 42_000_000_000,
                addresses: vec![address],
                relay_load: None,
            }],
            tombstones: Vec::new(),
        }
    }

    #[test]
    fn http_request_round_trips_and_rejects_malformed_lengths() {
        let raw = build_http_request("GET", "/v1/relay-directory?since=10", "");
        let parsed = parse_http_request(&raw).expect("parse valid HTTP request");
        assert_eq!(parsed.method, "GET");
        assert_eq!(parsed.path, "/v1/relay-directory?since=10");
        assert!(parse_http_request(
            "POST /v1/relay-directory/sync HTTP/1.1\r\nContent-Length: 5\r\n\r\n{}"
        ).is_err());
        assert!(parse_http_request(
            "GET /v1/relay-directory HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n"
        ).is_err());
    }

    #[test]
    fn over_capacity_directory_cannot_report_a_partial_success() {
        let mut snapshot = fixture_snapshot();
        snapshot.total_records = MAX_DIRECTORY_RECORDS + 1;
        let request = build_http_request("GET", "/v1/relays", "");
        let raw = handle_cached_request(&request, true, Some(&snapshot));
        let response = parse_http_response(&raw).unwrap();
        assert_eq!(response.status, 507);
        assert!(response.body.contains("16385"));
    }

    #[test]
    fn unauthorized_requests_are_rejected_before_directory_serialization() {
        let response = handle_http_request(
            &build_http_request("GET", "/v1/relays", ""),
            false,
            Some(fixture_snapshot()),
        );
        let parsed = parse_http_response(&response).expect("parse forbidden response");
        assert_eq!(parsed.status, 403);
        assert!(parsed.body.contains("not authorized"));
    }

    #[test]
    fn rest_routes_return_snapshot_record_routes_and_health() {
        let snapshot = fixture_snapshot();
        let peer = snapshot.records[0].peer_id.clone();
        let list = handle_http_request(
            &build_http_request("GET", "/v1/relays", ""),
            true,
            Some(snapshot.clone()),
        );
        let list = parse_http_response(&list).expect("parse relay list response");
        assert_eq!(list.status, 200);
        let decoded: RelayDirectorySnapshot = serde_json::from_str(&list.body).expect("decode relay list");
        assert_eq!(decoded.records.len(), 1);

        let routes = handle_http_request(
            &build_http_request("GET", &format!("/v1/relays/{peer}/routes"), ""),
            true,
            Some(snapshot.clone()),
        );
        let routes = parse_http_response(&routes).expect("parse relay routes");
        assert_eq!(routes.status, 200);
        assert!(routes.body.contains("/ip4/192.0.2.10/tcp/4001"));

        let health = handle_http_request(
            &build_http_request("GET", &format!("/v1/relays/{peer}/health"), ""),
            true,
            Some(snapshot),
        );
        assert_eq!(parse_http_response(&health).expect("parse health").status, 200);
    }

    #[test]
    fn snapshot_token_rejects_mixed_pages_after_directory_changes() {
        let snapshot = fixture_snapshot();
        let response = handle_http_request(
            &build_http_request(
                "GET",
                "/v1/relay-directory?cursor=64&snapshot_id=stale-snapshot-token",
                "",
            ),
            true,
            Some(snapshot),
        );
        assert_eq!(parse_http_response(&response).expect("parse stale page response").status, 409);
    }

    #[test]
    fn revision_hints_never_drop_other_origin_records_or_signed_withdrawals() {
        let mut snapshot = fixture_snapshot();
        let withdrawn_peer = PeerId::random();
        snapshot.tombstones.push(RelayDirectoryTombstone {
            room_id: snapshot.room_id.clone(),
            peer_id: withdrawn_peer.to_string(),
            matrix_user_id: "@withdrawn:example.org".to_owned(),
            issued_at: 41,
            expires_at: 900,
            sequence: 41_000_000_000,
            signed_announcement: "THEMATRIX_DISCOVERY/1 signed-withdrawal-fixture".to_owned(),
        });
        snapshot.total_tombstones = 1;

        let mismatch = handle_http_request(
            &build_http_request("POST", "/v1/relay-directory/sync", r#"{"room_id":"!other:example.org"}"#),
            true,
            Some(snapshot.clone()),
        );
        assert_eq!(parse_http_response(&mismatch).expect("parse room conflict").status, 409);

        // The scalar hint is higher than this origin's revision. Both its
        // record and lower-sequence tombstone must still be returned.
        let response = handle_http_request(
            &build_http_request("GET", "/v1/relay-directory?since=42000000000", ""),
            true,
            Some(snapshot),
        );
        let parsed = parse_http_response(&response).expect("parse authoritative snapshot");
        let decoded: RelayDirectorySnapshot = serde_json::from_str(&parsed.body).expect("decode snapshot");
        assert_eq!(parsed.status, 200);
        assert_eq!(decoded.records.len(), 1);
        assert_eq!(decoded.tombstones.len(), 1);
        assert_eq!(decoded.revision, 42_000_000_000);
    }


    #[tokio::test]
    async fn signed_withdrawal_tombstones_survive_restart_and_expire() {
        let directory = std::env::temp_dir()
            .join(format!("thematrix-relay-tombstones-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&directory).await.expect("create tombstone test directory");
        let path = directory.join("relay-directory-tombstones.json");
        let now = unix_time_secs();
        let peer_id = PeerId::random().to_string();
        let tombstone = RelayDirectoryTombstone {
            room_id: "!tombstones:example.org".to_owned(),
            peer_id: peer_id.clone(),
            matrix_user_id: "@departed:example.org".to_owned(),
            issued_at: now,
            expires_at: now.saturating_add(600),
            sequence: now.saturating_mul(1_000_000_000).saturating_add(1),
            signed_announcement: "original-signed-withdrawal".to_owned(),
        };
        let records = HashMap::from([(peer_id.clone(), tombstone.clone())]);
        save_tombstones(&path, &records).await.expect("persist signed withdrawal tombstone");

        let mut reloaded = load_tombstones(&path).await.expect("reload tombstone journal");
        assert_eq!(reloaded.get(&peer_id), Some(&tombstone));
        reloaded.get_mut(&peer_id).expect("tombstone exists").expires_at = now.saturating_sub(1);
        prune_tombstones(&mut reloaded, now);
        assert!(reloaded.is_empty(), "expired revocations must be pruned");
        save_tombstones(&path, &reloaded).await.expect("persist pruned journal");
        assert!(load_tombstones(&path).await.expect("reload pruned journal").is_empty());
        tokio::fs::remove_dir_all(&directory).await.expect("remove tombstone test directory");
    }

    #[test]
    fn pagination_rejects_a_directory_that_changed_after_the_first_page() {
        let original = fixture_snapshot();
        let mut changed = original.clone();
        changed.snapshot_id = "changed-snapshot".to_owned();
        let response = handle_http_request(
            &build_http_request(
                "GET",
                &format!(
                    "/v1/relay-directory?cursor=64&tombstone_cursor=0&limit=64&snapshot_id={}",
                    original.snapshot_id,
                ),
                "",
            ),
            true,
            Some(changed),
        );
        assert_eq!(
            parse_http_response(&response).expect("parse changed-snapshot response").status,
            409,
            "the client must restart pagination instead of mixing different directory snapshots",
        );
    }

    #[test]
    fn paginated_directory_covers_more_than_the_old_256_record_limit_and_tombstones() {
        let now = unix_time_secs();
        let room_id = "!large-room:example.org";
        let mut announcements = HashMap::new();
        for index in 0..513_u64 {
            let peer = PeerId::random();
            let announcement = VerifiedAnnouncement {
                matrix_user_id: format!("@relay{index}:example.org"),
                peer_id: peer.to_string(),
                kind: AnnouncementKind::Announce,
                addresses: vec![format!("/ip4/192.0.2.10/tcp/4001/p2p/{peer}")],
                capabilities: vec!["kad".to_owned(), "relay".to_owned()],
                issued_at: now,
                expires_at: now + 900,
                relay_load: None,
                signed_announcement: format!("signed-announcement-{index}"),
            };
            announcements.insert(peer, announcement);
        }
        let tombstones = (0..129_u64).map(|index| {
            let peer = PeerId::random();
            RelayDirectoryTombstone {
                room_id: room_id.to_owned(),
                peer_id: peer.to_string(),
                matrix_user_id: format!("@withdrawn{index}:example.org"),
                issued_at: now,
                expires_at: now + 900,
                sequence: (now + index + 1).saturating_mul(1_000_000_000),
                signed_announcement: format!("signed-withdrawal-{index}"),
            }
        }).collect::<Vec<_>>();
        let snapshot = snapshot_for_room_with_tombstones(room_id, &announcements, &tombstones, now);
        assert_eq!(snapshot.total_records, 513);
        assert_eq!(snapshot.total_tombstones, 129);

        let mut record_cursor = 0usize;
        let mut tombstone_cursor = 0usize;
        let mut records_seen = 0usize;
        let mut tombstones_seen = 0usize;
        loop {
            let path = format!("/v1/relay-directory?cursor={record_cursor}&tombstone_cursor={tombstone_cursor}&limit=64&snapshot_id={}", snapshot.snapshot_id);
            let response = handle_http_request(
                &build_http_request("GET", &path, ""),
                true,
                Some(snapshot.clone()),
            );
            let parsed = parse_http_response(&response).expect("parse paginated snapshot");
            assert_eq!(parsed.status, 200);
            let page: RelayDirectorySnapshot = serde_json::from_str(&parsed.body).expect("decode page");
            assert!(page.records.len() <= 64);
            assert!(page.tombstones.len() <= 64);
            records_seen += page.records.len();
            tombstones_seen += page.tombstones.len();
            match page.next_cursor {
                Some(next) => record_cursor = next,
                None => record_cursor = snapshot.total_records,
            }
            match page.next_tombstone_cursor {
                Some(next) => tombstone_cursor = next,
                None => tombstone_cursor = snapshot.total_tombstones,
            }
            if record_cursor >= snapshot.total_records
                && tombstone_cursor >= snapshot.total_tombstones
            {
                break;
            }
        }
        assert_eq!(records_seen, 513);
        assert_eq!(tombstones_seen, 129);
    }

    #[test]
    fn snapshots_only_export_live_signed_room_relay_announcements() {
        let peer = PeerId::random();
        let room_id = "!room:example.org";
        let now = unix_time_secs();
        let eligible = VerifiedAnnouncement {
            matrix_user_id: "@relay:example.org".to_owned(),
            peer_id: peer.to_string(),
            kind: AnnouncementKind::Announce,
            addresses: vec![format!("/ip4/192.0.2.10/tcp/4001/p2p/{peer}")],
            capabilities: vec!["kad".to_owned(), "relay".to_owned()],
            issued_at: now,
            expires_at: now + 300,
            relay_load: None,
            signed_announcement: "signed-original".to_owned(),
        };
        let mut announcements = HashMap::new();
        announcements.insert(peer, eligible);
        let mut announcements = VersionedMap::from(announcements);
        let mut cache = SnapshotCache::default();
        let withdrawn = VersionedMap::from(HashMap::new());
        assert_eq!(cache.get(room_id, &announcements, &withdrawn, now).records.len(), 1);
        assert_eq!(cache.get(room_id, &announcements, &withdrawn, now + 1).generated_at, now);
        assert!(cache.get(room_id, &announcements, &withdrawn, now + 300).records.is_empty());
        let snapshot = snapshot_for_room(room_id, &announcements, now);
        assert_eq!(snapshot.records.len(), 1);
        assert_eq!(snapshot.records[0].signed_announcement, "signed-original");

        assert_eq!(cache.get(room_id, &announcements, &withdrawn, now).records.len(), 1);
        announcements.values_mut().next().expect("announcement").signed_announcement.clear();
        assert!(cache.get(room_id, &announcements, &withdrawn, now + 1).records.is_empty());
    }
}
