//! Spike of the conversion pipeline in `docs/architecture/game-pipeline/converters.md`.
//!
//! Raw files are converted into what the player loads. Each converted result is found by a **deep
//! key**: a hash over the rule, its argument and the deep keys of everything it read, down to
//! the content hashes of the raw files. Knowing a deep key needs no file content at all, only the
//! hashes Lore already keeps, so an unchanged asset is found without downloading its inputs.
//!
//! When a deep key misses, the build falls back to **early cutoff**: it brings the step's
//! dependencies up to date and, if their outputs are byte for byte what the step saw last time,
//! reuses the old output under the new key instead of running the step.
//!
//! Rules are `async` and call [`Context::need`] for whatever they discover they need, such as a
//! shader's includes: the scheduler suspends them until the dependency is ready. Heavy work runs
//! in [`Context::compute`], which holds one of a fixed number of CPU slots; a step waiting on a
//! dependency holds none.

extern crate alloc;

mod build;
mod cached_store;
mod error;
mod folder_source;
mod folder_store;
mod manifest;
mod ram_budget;
mod rule;
mod source;
mod store;
mod sweeper;
mod task;

pub use build::{Build, Context, Resolved, Statistics};
pub use cached_store::{CachedStore, DEFAULT_TRACE_BUDGET, Flushed, LeaseTiming, TraceStatistics};
pub use error::BuildError;
pub use folder_source::FolderSource;
pub use folder_store::FolderStore;
pub use manifest::Manifest;
pub use ram_budget::{WORKER_RAM_SHARE, worker_blob_budget};
pub use rule::{Rule, Rules};
pub use source::{Snapshot, Source, under};
pub use store::{Claim, Lease, MemoryStore, Outcome, Store, Trace, TraceDependency};
pub use sweeper::{SWEEP_EVERY, run_sweeper, sweep_all};
pub use task::{ASSET_RULE, FILE_RULE, TaskId};
