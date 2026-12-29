use alloc::sync::Arc;
use std::collections::HashMap;

use bytes::Bytes;
use bytesize::ByteSize;
use futures_util::future::{self, BoxFuture};
use homebase_content::Key;
use lru::LruCache;
use parking_lot::Mutex;

use crate::{BuildError, TaskId};

/// What a step read, and what came of it, the last time it ran.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trace {
    /// In the order the rule needed them, so early cutoff stops at the first that changed.
    pub dependencies: Vec<TraceDependency>,
    pub deep_key: Key,
    pub outcome: Outcome,
}

/// What a step made, or why it could not. A permanent failure is kept like an output, so the
/// same inputs never run the same failing step twice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Made(Key),
    Failed(Arc<str>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceDependency {
    pub task: TaskId,
    pub deep_key: Key,
    pub output: Key,
}

/// Content-addressed blobs and the traces that point at them, as a build sees them.
///
/// A build asks for the traces of the steps it reaches, many at once, so a store fetching them
/// from elsewhere makes one call per batch. Blobs may have to be fetched too, but a build reads
/// one only to run a step on it.
pub trait Store: Send + Sync {
    fn get(&self, hash: &Key) -> BoxFuture<'static, Option<Bytes>>;
    fn put(&self, bytes: Bytes) -> Key;
    /// The traces of each task, in the order asked.
    fn traces(&self, tasks: Vec<TaskId>) -> BoxFuture<'_, Result<Vec<Vec<Trace>>, BuildError>>;
    fn record(&self, task: TaskId, trace: Trace);

    /// Forgets what RAM knows of `task`'s traces, so the next ask reads them from where workers
    /// share them: another worker may just have recorded one.
    fn forget_traces(&self, _task: &TaskId) {}

    /// Claims a heavy step for this worker, or waits while another worker runs it. A store one
    /// process uses alone grants it at once.
    ///
    /// # Errors
    ///
    /// The store could not be reached.
    fn lease(&self, _task: &TaskId) -> BoxFuture<'_, Result<Claim, BuildError>> {
        Box::pin(future::ready(Ok(Claim::Held(Lease::default()))))
    }
}

/// What [`Store::lease`] got.
pub enum Claim {
    /// This worker runs the step; no other does until the lease is given back.
    Held(Lease),
    /// Another worker held it and gave it back, or died holding it: look for its trace, and
    /// claim the step again if there is none.
    Freed,
}

/// A heavy step this worker holds: no other worker runs it until [`Lease::release`].
#[derive(Default)]
pub struct Lease {
    release: Option<BoxFuture<'static, ()>>,
}

impl Lease {
    pub(crate) fn new(release: BoxFuture<'static, ()>) -> Self {
        Self {
            release: Some(release),
        }
    }

    /// Writes back what this worker made, so waiting workers find it, then gives the lease back.
    pub async fn release(mut self) {
        if let Some(release) = self.release.take() {
            release.await;
        }
    }
}

impl Drop for Lease {
    /// A lease dropped without [`Lease::release`], such as by a failed step, is still given back
    /// when a runtime is there to do it; otherwise it runs out on its own.
    fn drop(&mut self) {
        if let Some(release) = self.release.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(release);
        }
    }
}

/// Everything in RAM, blobs within a budget.
///
/// On its own it is a test store, or a one-off build's, whose traces are never dropped; behind
/// [`crate::CachedStore`] it is a worker's RAM tier for blobs, where blobs past its budget are
/// dropped least recently used first.
pub struct MemoryStore {
    blobs: Mutex<Blobs>,
    traces: Mutex<HashMap<TaskId, Vec<Trace>>>,
}

struct Blobs {
    entries: LruCache<Key, Bytes>,
    bytes: u64,
    budget: u64,
}

impl Default for MemoryStore {
    /// No budget: every blob stays.
    fn default() -> Self {
        Self::with_blob_budget(ByteSize::b(u64::MAX))
    }
}

impl MemoryStore {
    pub fn with_blob_budget(budget: ByteSize) -> Self {
        Self {
            blobs: Mutex::new(Blobs {
                entries: LruCache::unbounded(),
                bytes: 0,
                budget: budget.as_u64(),
            }),
            traces: Mutex::default(),
        }
    }

    pub fn blob_count(&self) -> usize {
        self.blobs.lock().entries.len()
    }

    /// The size of the blobs held, never more than the budget.
    pub fn blob_bytes(&self) -> ByteSize {
        ByteSize::b(self.blobs.lock().bytes)
    }

    /// The blob, if RAM still has it; reading it makes it the most recently used.
    pub fn get_now(&self, hash: &Key) -> Option<Bytes> {
        self.blobs.lock().entries.get(hash).cloned()
    }

    /// Stores a blob; `true` if it was not there yet. Older blobs are dropped until the total
    /// fits the budget; a blob larger than the whole budget is not kept at all.
    pub fn insert_blob(&self, hash: Key, bytes: Bytes) -> bool {
        let mut blobs = self.blobs.lock();
        if blobs.entries.contains(&hash) {
            return false;
        }
        let size = bytes.len() as u64;
        if size > blobs.budget {
            return true;
        }
        blobs.entries.put(hash, bytes);
        blobs.bytes += size;
        while blobs.bytes > blobs.budget {
            let Some((_, evicted)) = blobs.entries.pop_lru() else {
                break;
            };
            blobs.bytes -= evicted.len() as u64;
        }
        drop(blobs);
        true
    }

    /// Stores a trace; `true` if the step had no trace with that deep key yet.
    pub fn insert_trace(&self, task: TaskId, trace: Trace) -> bool {
        let mut traces = self.traces.lock();
        let known = traces.entry(task).or_default();
        if known
            .iter()
            .any(|existing| existing.deep_key == trace.deep_key)
        {
            return false;
        }
        known.push(trace);
        drop(traces);
        true
    }
}

impl Store for MemoryStore {
    fn get(&self, hash: &Key) -> BoxFuture<'static, Option<Bytes>> {
        Box::pin(future::ready(self.get_now(hash)))
    }

    fn put(&self, bytes: Bytes) -> Key {
        let hash = Key::of_bytes(&bytes);
        self.insert_blob(hash, bytes);
        hash
    }

    fn traces(&self, tasks: Vec<TaskId>) -> BoxFuture<'_, Result<Vec<Vec<Trace>>, BuildError>> {
        let traces = self.traces.lock();
        let found = tasks
            .iter()
            .map(|task| traces.get(task).cloned().unwrap_or_default())
            .collect();
        drop(traces);
        Box::pin(future::ready(Ok(found)))
    }

    fn record(&self, task: TaskId, trace: Trace) {
        self.insert_trace(task, trace);
    }
}
