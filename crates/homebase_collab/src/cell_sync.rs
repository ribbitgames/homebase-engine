//! The frames of a scene's live socket, which carries every cell's overlay at once.
//!
//! One socket per scene, not per cell: a player streaming a hundred cells keeps one connection.
//! Each binary frame names its cell, `[tag: u8][x: i32 LE][z: i32 LE][payload]`. A player
//! watches the cells it has loaded and stops when it unloads them, so the server sends it the
//! edits of those cells only.

use anyhow::{Result, anyhow};

/// A cell on the scene's grid, `[x, z]`, as `homebase_project::CellCoord`.
pub type Cell = [i32; 2];

/// One frame of a scene's live socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CellFrame {
    /// The player loaded the cell: send it the cell's overlay and its edits from now on.
    Watch(Cell),
    /// The player unloaded the cell: send it nothing more about it.
    Unwatch(Cell),
    /// A y-sync message ([`crate::sync`]) about the cell, either way.
    Sync(Cell, Vec<u8>),
}

const WATCH: u8 = 0;
const UNWATCH: u8 = 1;
const SYNC: u8 = 2;
const HEADER: usize = 9;

impl CellFrame {
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let (tag, [x, z], payload) = match self {
            Self::Watch(cell) => (WATCH, cell, &[][..]),
            Self::Unwatch(cell) => (UNWATCH, cell, &[][..]),
            Self::Sync(cell, message) => (SYNC, cell, message.as_slice()),
        };
        let mut bytes = Vec::with_capacity(HEADER + payload.len());
        bytes.push(tag);
        bytes.extend_from_slice(&x.to_le_bytes());
        bytes.extend_from_slice(&z.to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    /// # Errors
    ///
    /// Fails on a frame too short to name a cell, or with an unknown tag.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let (Some(&tag), Some(x), Some(z), Some(payload)) = (
            bytes.first(),
            bytes.get(1..5).and_then(|x| x.try_into().ok()),
            bytes.get(5..9).and_then(|z| z.try_into().ok()),
            bytes.get(HEADER..),
        ) else {
            return Err(anyhow!(
                "a cell frame of {} bytes names no cell",
                bytes.len()
            ));
        };
        let cell = [i32::from_le_bytes(x), i32::from_le_bytes(z)];
        match tag {
            WATCH => Ok(Self::Watch(cell)),
            UNWATCH => Ok(Self::Unwatch(cell)),
            SYNC => Ok(Self::Sync(cell, payload.to_vec())),
            other => Err(anyhow!("unknown cell frame tag {other}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        for frame in [
            CellFrame::Watch([-3, 7]),
            CellFrame::Unwatch([0, 0]),
            CellFrame::Sync([i32::MIN, i32::MAX], vec![1, 2, 3]),
        ] {
            assert_eq!(
                CellFrame::decode(&frame.encode()).expect("decode"),
                frame,
                "a frame decodes back to itself"
            );
        }
    }

    #[test]
    fn a_short_frame_is_refused() {
        assert!(CellFrame::decode(&[2, 0, 0]).is_err(), "too short");
        assert!(CellFrame::decode(&[9; 9]).is_err(), "unknown tag");
    }
}
