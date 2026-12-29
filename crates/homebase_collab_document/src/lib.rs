//! A scene as a CRDT document, built on [yrs](https://crates.io/crates/yrs), the Rust port of
//! Yjs. Copied from `roost_collab` in `roost_engine` and trimmed to what Homebase uses; see
//! `docs/architecture/whiteboard.md`.
//!
//! A scene is a map of entities, each a set of component patches keyed by reflect type path. A
//! patch holds one register per top-level field, so concurrent edits to different fields of
//! the same component both survive, and edits to the same field converge on one value.
//!
//! - [`SceneDoc`]: the typed facade over a yrs document, with forking and merging.
//! - [`History`]: undo and redo of this peer's own edits.
//! - [`reflect_bridge`]: any `bevy_reflect` value to a patch and back.
//! - [`sync`]: the y-sync messages peers exchange.
//!
//! The whiteboard canvas and the board use this crate; everything else reaches it through
//! `homebase_collab`, whose game scene code changes more often.

extern crate alloc;

mod doc;
mod history;
mod id;
pub mod reflect_bridge;
mod schema;
mod store;
pub mod sync;

pub use doc::{EditSource, SceneDoc};
pub use history::{History, STEP_GAP_MILLIS};
pub use id::{CrdtEntityId, IdGenerator};
pub use yrs::{Any, StateVector, Subscription};
