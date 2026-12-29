//! Live edits of game scenes, over the CRDT documents of `homebase_collab_document`, which this
//! crate hands on.
//!
//! - [`CellOverlay`]: a game scene cell's live edits, sparse overrides by entity GUID over the
//!   cell's converted archive; [`CellOverlays`] holds one per edited cell, and [`cell_sync`]
//!   frames them on a socket (docs/architecture/game-pipeline/live-editing.md).
//! - [`SceneDoc`], [`History`], [`reflect_bridge`] and [`sync`]: the document whiteboards are
//!   (docs/architecture/whiteboard.md).

extern crate alloc;

pub mod cell_sync;
mod cells;
pub mod edits;
mod overlay;

pub use cells::CellOverlays;
pub use edits::{CellEdits, EntityEdit};
pub use homebase_collab_document::{
    Any, CrdtEntityId, EditSource, History, IdGenerator, STEP_GAP_MILLIS, SceneDoc, StateVector,
    Subscription, reflect_bridge, sync,
};
pub use overlay::{CellOverlay, CommittedAs, is_empty_update};
