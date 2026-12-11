//! Framing for v4 manifests which exceed a single encrypted room event.
use anyhow::{Result, bail, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

pub const PREFIX: &str = "THEMATRIX/4-PART ";
const PART_BYTES: usize = 16 * 1024;
const MAX_PACKET: usize = 1024 * 1024;
// Headroom for Megolm, canonical event fields, signatures and JSON escaping.
const SINGLE_EVENT_BYTES: usize = 34 * 1024;

#[derive(Serialize, Deserialize)]
struct Part {
    digest: String,
    index: usize,
    count: usize,
    data: String,
}

pub fn frames(body: String) -> Result<Vec<String>> {
    ensure!(
        body.len() <= MAX_PACKET,
        "Matrix packet exceeds maximum size"
    );
    if body.len() <= SINGLE_EVENT_BYTES
        && serde_json::to_vec(&body)?.len() + 128 <= SINGLE_EVENT_BYTES
    {
        return Ok(vec![body]);
    }
    let digest = hex::encode(Sha256::digest(body.as_bytes()));
    let count = body.len().div_ceil(PART_BYTES);
    body.as_bytes()
        .chunks(PART_BYTES)
        .enumerate()
        .map(|(index, bytes)| {
            let part = Part {
                digest: digest.clone(),
                index,
                count,
                data: STANDARD.encode(bytes),
            };
            Ok(format!("{PREFIX}{}", serde_json::to_string(&part)?))
        })
        .collect()
}

struct Pending {
    room: String,
    sender: String,
    digest: String,
    parts: Vec<Option<Vec<u8>>>,
}

#[derive(Default)]
pub struct Assembler(VecDeque<Pending>);

impl Assembler {
    pub fn incomplete(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn accept(&mut self, room: &str, sender: &str, body: &str) -> Result<Option<String>> {
        let Some(json) = body.strip_prefix(PREFIX) else {
            return Ok(Some(body.to_owned()));
        };
        ensure!(
            body.len() <= SINGLE_EVENT_BYTES,
            "oversized Matrix fragment"
        );
        let part: Part = serde_json::from_str(json)?;
        ensure!(
            part.digest.len() == 64
                && part.digest.bytes().all(|b| b.is_ascii_hexdigit())
                && (1..=MAX_PACKET.div_ceil(PART_BYTES)).contains(&part.count)
                && part.index < part.count,
            "invalid Matrix fragment header"
        );
        let bytes = STANDARD.decode(part.data)?;
        ensure!(
            !bytes.is_empty()
                && bytes.len() <= PART_BYTES
                && (part.index + 1 == part.count || bytes.len() == PART_BYTES),
            "invalid Matrix fragment length"
        );
        let index = match self
            .0
            .iter()
            .position(|p| p.room == room && p.sender == sender && p.digest == part.digest)
        {
            Some(i) => i,
            None => {
                if self.0.len() == 16 {
                    self.0.pop_front();
                }
                self.0.push_back(Pending {
                    room: room.to_owned(),
                    sender: sender.to_owned(),
                    digest: part.digest.clone(),
                    parts: vec![None; part.count],
                });
                self.0.len() - 1
            }
        };
        let pending = &mut self.0[index];
        ensure!(
            pending.parts.len() == part.count,
            "conflicting Matrix fragment count"
        );
        pending.parts[part.index] = Some(bytes);
        if pending.parts.iter().any(Option::is_none) {
            return Ok(None);
        }
        let assembled: Vec<u8> = self
            .0
            .remove(index)
            .unwrap()
            .parts
            .into_iter()
            .flatten()
            .flatten()
            .collect();
        ensure!(
            hex::encode(Sha256::digest(&assembled)) == part.digest,
            "Matrix fragment digest mismatch"
        );
        let body = String::from_utf8(assembled)?;
        if !body.starts_with(crate::transfer::V4_PACKET_PREFIX) {
            bail!("unexpected fragmented packet type");
        }
        Ok(Some(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn encrypted_event_frames_reassemble_in_reverse_with_sender_isolation() {
        let body = format!(
            "{}{}",
            crate::transfer::V4_PACKET_PREFIX,
            "x".repeat(700_000)
        );
        let frames = frames(body.clone()).unwrap();
        assert!(frames.iter().all(|frame| frame.len() < SINGLE_EVENT_BYTES));
        let mut receiver = Assembler::default();
        for frame in frames.iter().skip(1).rev() {
            assert!(receiver.accept("room", "alice", frame).unwrap().is_none());
        }
        assert!(
            receiver
                .accept("room", "bob", &frames[0])
                .unwrap()
                .is_none()
        );
        assert_eq!(
            receiver.accept("room", "alice", &frames[0]).unwrap(),
            Some(body)
        );
    }
}
