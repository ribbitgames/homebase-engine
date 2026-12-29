//! y-sync protocol framing.
//!
//! The transport ships opaque *frames*; on the wire those frames are y-sync
//! messages, so the exchange is a real handshake (state-vector negotiation)
//! rather than an ad-hoc full-state dump, and it interoperates with the Yjs
//! ecosystem. This module is the single place that encodes and decodes them,
//! keeping the rest of the crate free of protocol details. It is Bevy-free and
//! async-free — bytes in, bytes out.

use anyhow::{Result, anyhow};
use yrs::StateVector;
use yrs::sync::protocol::{Message, SyncMessage};
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;

/// A decoded y-sync frame, reduced to the cases the collab layer acts on.
#[derive(Debug, PartialEq, Eq)]
pub enum SyncFrame {
    /// A peer's state vector: reply with the updates it is missing (a step-2).
    Step1(StateVector),
    /// The updates we were missing, in reply to our own step-1.
    Step2(Vec<u8>),
    /// A live incremental update to apply.
    Update(Vec<u8>),
    /// Anything else (awareness, auth, custom) — ignored for now.
    Other,
}

/// Frame a local document update as a y-sync `Update` message.
#[must_use]
pub fn encode_update_msg(update: &[u8]) -> Vec<u8> {
    Message::Sync(SyncMessage::Update(update.to_vec())).encode_v1()
}

/// Frame a state vector as a y-sync `SyncStep1` — "here is what I have, send me
/// the rest". An empty (default) state vector asks for the full document.
#[must_use]
pub fn encode_sync_step1(state_vector: &StateVector) -> Vec<u8> {
    Message::Sync(SyncMessage::SyncStep1(state_vector.clone())).encode_v1()
}

/// Frame a computed diff as a y-sync `SyncStep2` — the reply to a peer's step-1.
#[must_use]
pub fn encode_sync_step2(update: &[u8]) -> Vec<u8> {
    Message::Sync(SyncMessage::SyncStep2(update.to_vec())).encode_v1()
}

/// Decode a y-sync frame off the wire.
///
/// # Errors
/// Returns an error if the bytes are not a decodable y-sync message.
pub fn decode(bytes: &[u8]) -> Result<SyncFrame> {
    let message = Message::decode_v1(bytes).map_err(|e| anyhow!("decode y-sync message: {e}"))?;
    Ok(match message {
        Message::Sync(SyncMessage::SyncStep1(sv)) => SyncFrame::Step1(sv),
        Message::Sync(SyncMessage::SyncStep2(update)) => SyncFrame::Step2(update),
        Message::Sync(SyncMessage::Update(update)) => SyncFrame::Update(update),
        Message::Auth(_)
        | Message::AwarenessQuery
        | Message::Awareness(_)
        | Message::Custom(_, _) => SyncFrame::Other,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_frame_round_trips() {
        let payload = vec![1u8, 2, 3, 4];
        let framed = encode_update_msg(&payload);
        let decoded = decode(&framed).expect("decode update frame");
        assert_eq!(
            decoded,
            SyncFrame::Update(payload),
            "an Update frame decodes back to the same payload"
        );
    }

    #[test]
    fn step2_frame_round_trips() {
        let payload = vec![9u8, 8, 7];
        let framed = encode_sync_step2(&payload);
        let decoded = decode(&framed).expect("decode step-2 frame");
        assert_eq!(
            decoded,
            SyncFrame::Step2(payload),
            "a SyncStep2 frame decodes back to the same payload"
        );
    }

    #[test]
    fn step1_frame_round_trips() {
        let state_vector = StateVector::default();
        let framed = encode_sync_step1(&state_vector);
        let decoded = decode(&framed).expect("decode step-1 frame");
        assert_eq!(
            decoded,
            SyncFrame::Step1(state_vector),
            "a SyncStep1 frame decodes back to the same state vector"
        );
    }

    #[test]
    fn garbage_bytes_error() {
        let result = decode(&[0xff, 0xff, 0xff, 0xff]);
        assert!(result.is_err(), "undecodable bytes surface an error");
    }
}
