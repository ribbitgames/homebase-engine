//! Content addressing for the game pipeline (`docs/architecture/game-pipeline/converters.md`), shared by the
//! converters, the server and the player.
//!
//! - [`Key`]: a BLAKE3 hash naming a blob, or a build step.
//! - [`AssetGuid`]: the stable name every file uses for an asset it refers to; moving or renaming
//!   the asset's file changes nothing that refers to it.
//! - [`ManifestBuilder`] and [`LiveManifest`]: the tree a branch is played from. A small root
//!   names one chunk per directory, and one per shard of the table from asset GUIDs to played
//!   keys; the player holds the root in RAM and fetches a chunk the first time the game opens
//!   something in it. Resolving a path or a GUID is then a hash map probe, with no I/O.
//! - [`BlobCache`]: the RAM tier in front of slower ones (the browser's cache, the edge, the
//!   origin). It verifies every blob against its hash, so a farther tier is never trusted, and
//!   a blob many callers want at once is fetched once.
//! - [`split_mips`]: a texture as a small mip tail every player loads and larger levels apart.

#![cfg_attr(
    target_arch = "wasm32",
    allow(
        clippy::future_not_send,
        reason = "browser fetches are JavaScript promises, never Send; the wasm player runs on one thread"
    )
)]

extern crate alloc;

mod asset_guid;
mod blob_cache;
mod codec;
pub mod formats;
mod key;
mod manifest;
mod manifest_walk;
mod shared_store;
pub mod split_mips;

pub use asset_guid::{AssetGuid, AssetPaths, readable_path};
pub use blob_cache::{BlobCache, BlobFuture, CacheStatistics, Tier};
pub use codec::DecodeError;
pub use key::{Key, KeyBuilder};
pub use manifest::{
    Cached, Changed, DEFAULT_CHUNK_BUDGET, LiveManifest, ManifestBuilder, ManifestError,
    PackedManifest,
};
pub use manifest_walk::{ManifestNode, manifest_node};
pub use shared_store::{
    DependencyRow, LeaseHolder, RowOutcome, SharedStore, StepName, SweepPolicy, Swept, TraceRow,
    decode_dependencies, encode_dependencies,
};
