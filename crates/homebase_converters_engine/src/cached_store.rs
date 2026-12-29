use alloc::sync::Arc;
use core::time::Duration;
use std::collections::{HashMap, HashSet};

use bytes::Bytes;
use bytesize::ByteSize;
use futures_util::FutureExt;
use futures_util::future::{self, BoxFuture};
use homebase_content::Key;
use homebase_content::{DependencyRow, LeaseHolder, RowOutcome, SharedStore, StepName, TraceRow};
use lru::LruCache;
use parking_lot::Mutex;
use uuid::Uuid;

use crate::store::{Claim, Lease};
use crate::{BuildError, MemoryStore, Outcome, Rules, Store, TaskId, Trace, TraceDependency};

/// What a worker's traces may weigh in RAM by default: about a million traces of a few
/// dependencies each, far more than one build reaches.
pub const DEFAULT_TRACE_BUDGET: ByteSize = ByteSize::mib(256);

/// The most steps asked of the shared store in one call: one query on its primary key.
const TRACE_BATCH: usize = 4096;

/// RAM a cached step and each of its traces and dependencies cost beyond their text.
const STEP_OVERHEAD: usize = 96;
const TRACE_OVERHEAD: usize = 96;
const DEPENDENCY_OVERHEAD: usize = 80;

/// A worker's store: RAM in front of the [`SharedStore`].
///
/// Traces are fetched when a build reaches their step, in batches, and kept in RAM within a
/// budget, least recently used out first; a step with no trace is remembered too, so it is asked
/// once. A blob is fetched only when a step must read it and RAM does not have it, and kept within
/// its own budget. What the worker adds is kept apart and written back in one call per kind by
/// [`CachedStore::flush`], so dropping it from RAM never loses it. Losing unflushed work costs
/// only time: every key is idempotent.
///
/// Heavy steps ([`crate::Rule::leased`]) are leased through the shared store, so workers asking
/// for one at once run it once (see [`Store::lease`]).
pub struct CachedStore<S> {
    shared: Arc<S>,
    rules: Rules,
    blobs: Arc<MemoryStore>,
    traces: Mutex<TraceCache>,
    pending: Arc<Pending>,
    holder: LeaseHolder,
    timing: LeaseTiming,
    statistics: Mutex<TraceStatistics>,
}

/// What the worker made and has not written back yet.
#[derive(Default)]
struct Pending {
    traces: Mutex<HashMap<TaskId, Vec<Trace>>>,
    blobs: Mutex<HashMap<Key, Bytes>>,
}

/// How long a lease lasts and how a worker waits on one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseTiming {
    /// How long a lease outlives its holder's last sign of life: how long a dead worker holds
    /// the others up.
    pub lasting: Duration,
    /// How often a holder extends its lease while it runs the step.
    pub renew_every: Duration,
    /// How often a waiting worker asks whether the lease is free.
    pub poll: Duration,
}

impl Default for LeaseTiming {
    fn default() -> Self {
        Self {
            lasting: Duration::from_secs(30),
            renew_every: Duration::from_secs(10),
            poll: Duration::from_millis(500),
        }
    }
}

/// What the trace cache has done since the worker started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TraceStatistics {
    /// Steps whose traces RAM had.
    pub ram_hits: usize,
    /// Steps asked of the shared store.
    pub fetched: usize,
    /// Calls to the shared store for traces.
    pub batches: usize,
    /// Steps in RAM now.
    pub cached_steps: usize,
    /// What they weigh, never more than the budget.
    pub cached_bytes: ByteSize,
}

/// What [`CachedStore::flush`] wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flushed {
    pub traces: usize,
    pub blobs: usize,
}

struct TraceCache {
    entries: LruCache<TaskId, Vec<Trace>>,
    bytes: usize,
    budget: usize,
}

impl TraceCache {
    fn insert(&mut self, task: TaskId, traces: Vec<Trace>) {
        self.remove(&task);
        let size = weight(&task, &traces);
        if size > self.budget {
            return;
        }
        self.entries.put(task, traces);
        self.bytes += size;
        while self.bytes > self.budget {
            let Some((evicted, traces)) = self.entries.pop_lru() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(weight(&evicted, &traces));
        }
    }

    fn remove(&mut self, task: &TaskId) {
        if let Some(traces) = self.entries.pop(task) {
            self.bytes = self.bytes.saturating_sub(weight(task, &traces));
        }
    }
}

/// About what a step's traces take in RAM.
fn weight(task: &TaskId, traces: &[Trace]) -> usize {
    STEP_OVERHEAD
        + task.argument.len()
        + traces
            .iter()
            .map(|trace| {
                let failure = match &trace.outcome {
                    Outcome::Made(_) => 0,
                    Outcome::Failed(message) => message.len(),
                };
                TRACE_OVERHEAD
                    + failure
                    + trace
                        .dependencies
                        .iter()
                        .map(|dependency| DEPENDENCY_OVERHEAD + dependency.task.argument.len())
                        .sum::<usize>()
            })
            .sum::<usize>()
}

fn store_error(error: &anyhow::Error) -> BuildError {
    BuildError::Store(Arc::from(format!("{error:#}")))
}

impl<S: SharedStore> CachedStore<S> {
    /// A worker's store in front of `shared`, which knows `rules`. Nothing is read yet: traces
    /// come as builds reach their steps. Blobs read or made are kept in RAM up to
    /// `blob_budget` (see [`crate::worker_blob_budget`]), traces up to [`DEFAULT_TRACE_BUDGET`].
    pub fn new(shared: Arc<S>, rules: &Rules, blob_budget: ByteSize) -> Self {
        Self {
            shared,
            rules: rules.clone(),
            blobs: Arc::new(MemoryStore::with_blob_budget(blob_budget)),
            traces: Mutex::new(TraceCache {
                entries: LruCache::unbounded(),
                bytes: 0,
                budget: usize::try_from(DEFAULT_TRACE_BUDGET.as_u64()).unwrap_or(usize::MAX),
            }),
            pending: Arc::default(),
            holder: LeaseHolder(Uuid::new_v4()),
            timing: LeaseTiming::default(),
            statistics: Mutex::default(),
        }
    }

    /// Keeps traces in RAM up to `budget` instead.
    #[must_use]
    pub fn with_trace_budget(self, budget: ByteSize) -> Self {
        self.traces.lock().budget = usize::try_from(budget.as_u64()).unwrap_or(usize::MAX);
        self
    }

    /// Leases heavy steps with this timing instead.
    #[must_use]
    pub const fn with_lease_timing(mut self, timing: LeaseTiming) -> Self {
        self.timing = timing;
        self
    }

    pub fn trace_statistics(&self) -> TraceStatistics {
        let traces = self.traces.lock();
        TraceStatistics {
            cached_steps: traces.entries.len(),
            cached_bytes: ByteSize::b(traces.bytes as u64),
            ..*self.statistics.lock()
        }
    }

    /// Writes back the blobs, then the traces that point at them, each in one call.
    ///
    /// # Errors
    ///
    /// The shared store refused a write; what was not written is kept for the next flush.
    pub async fn flush(&self) -> anyhow::Result<Flushed> {
        flush(self.shared.as_ref(), &self.pending).await
    }

    /// The traces of `missing` from the shared store, in batches, filed in RAM: a step without
    /// any is filed as such, so it is not asked again.
    async fn fetch_traces(
        &self,
        missing: Vec<TaskId>,
    ) -> Result<HashMap<TaskId, Vec<Trace>>, BuildError> {
        let mut found: HashMap<TaskId, Vec<Trace>> = missing
            .iter()
            .map(|task| (task.clone(), Vec::new()))
            .collect();
        for batch in missing.chunks(TRACE_BATCH) {
            let steps = batch
                .iter()
                .map(|task| StepName {
                    rule: task.rule.to_owned(),
                    argument: task.argument.to_string(),
                })
                .collect();
            let rows = self
                .shared
                .traces_of(steps)
                .await
                .map_err(|error| store_error(&error))?;
            {
                let mut statistics = self.statistics.lock();
                statistics.batches += 1;
                statistics.fetched += batch.len();
            }
            for (task, trace) in rows
                .into_iter()
                .filter_map(|row| from_row(&self.rules, row))
            {
                if let Some(traces) = found.get_mut(&task) {
                    traces.push(trace);
                }
            }
        }
        // What this worker recorded and has not written back yet is not in the shared store.
        let pending = self.pending.traces.lock();
        for (task, traces) in &mut found {
            for trace in pending.get(task).into_iter().flatten() {
                if !traces.iter().any(|known| known.deep_key == trace.deep_key) {
                    traces.push(trace.clone());
                }
            }
        }
        drop(pending);
        let mut cache = self.traces.lock();
        for (task, traces) in &found {
            cache.insert(task.clone(), traces.clone());
        }
        drop(cache);
        Ok(found)
    }
}

async fn flush<S: SharedStore>(shared: &S, pending: &Pending) -> anyhow::Result<Flushed> {
    let blobs_pending = core::mem::take(&mut *pending.blobs.lock());
    let blobs: Vec<Bytes> = blobs_pending.values().cloned().collect();
    let traces_pending = core::mem::take(&mut *pending.traces.lock());
    let traces: Vec<TraceRow> = traces_pending
        .iter()
        .flat_map(|(task, traces)| traces.iter().map(|trace| to_row(task, trace)))
        .collect();
    let flushed = Flushed {
        traces: traces.len(),
        blobs: blobs.len(),
    };
    let restore = |blobs: Option<HashMap<Key, Bytes>>, traces: HashMap<TaskId, Vec<Trace>>| {
        if let Some(blobs) = blobs {
            pending.blobs.lock().extend(blobs);
        }
        let mut pending = pending.traces.lock();
        for (task, traces) in traces {
            pending.entry(task).or_default().extend(traces);
        }
    };
    if !blobs.is_empty()
        && let Err(error) = shared.put_blobs(blobs).await
    {
        restore(Some(blobs_pending), traces_pending);
        return Err(error);
    }
    if !traces.is_empty()
        && let Err(error) = shared.record_traces(traces).await
    {
        restore(None, traces_pending);
        return Err(error);
    }
    Ok(flushed)
}

impl<S: SharedStore> Store for CachedStore<S> {
    fn get(&self, hash: &Key) -> BoxFuture<'static, Option<Bytes>> {
        if let Some(bytes) = self
            .blobs
            .get_now(hash)
            .or_else(|| self.pending.blobs.lock().get(hash).cloned())
        {
            return Box::pin(future::ready(Some(bytes)));
        }
        let blobs = Arc::clone(&self.blobs);
        let hash = *hash;
        Box::pin(self.shared.get_blob(hash).map(move |bytes| {
            let bytes = bytes.filter(|bytes| Key::of_bytes(bytes) == hash)?;
            blobs.insert_blob(hash, bytes.clone());
            Some(bytes)
        }))
    }

    fn put(&self, bytes: Bytes) -> Key {
        let hash = Key::of_bytes(&bytes);
        if self.blobs.insert_blob(hash, bytes.clone()) {
            self.pending.blobs.lock().insert(hash, bytes);
        }
        hash
    }

    fn traces(&self, tasks: Vec<TaskId>) -> BoxFuture<'_, Result<Vec<Vec<Trace>>, BuildError>> {
        Box::pin(async move {
            let mut found: Vec<Option<Vec<Trace>>> = Vec::with_capacity(tasks.len());
            let mut missing = Vec::new();
            {
                let mut cache = self.traces.lock();
                let mut asked = HashSet::new();
                for task in &tasks {
                    let cached = cache.entries.get(task).cloned();
                    if cached.is_none() && asked.insert(task.clone()) {
                        missing.push(task.clone());
                    }
                    found.push(cached);
                }
                drop(cache);
            }
            self.statistics.lock().ram_hits += tasks.len() - missing.len();
            let fetched = if missing.is_empty() {
                HashMap::new()
            } else {
                self.fetch_traces(missing).await?
            };
            Ok(tasks
                .iter()
                .zip(found)
                .map(|(task, cached)| {
                    cached
                        .or_else(|| fetched.get(task).cloned())
                        .unwrap_or_default()
                })
                .collect())
        })
    }

    fn record(&self, task: TaskId, trace: Trace) {
        let mut pending = self.pending.traces.lock();
        let mut cache = self.traces.lock();
        let known =
            |traces: &Vec<Trace>| traces.iter().any(|known| known.deep_key == trace.deep_key);
        if cache.entries.peek(&task).is_some_and(known) || pending.get(&task).is_some_and(known) {
            return;
        }
        pending.entry(task.clone()).or_default().push(trace.clone());
        drop(pending);
        let mut traces = cache.entries.peek(&task).cloned().unwrap_or_default();
        traces.push(trace);
        cache.insert(task, traces);
    }

    fn forget_traces(&self, task: &TaskId) {
        self.traces.lock().remove(task);
    }

    fn lease(&self, task: &TaskId) -> BoxFuture<'_, Result<Claim, BuildError>> {
        let step = StepName {
            rule: task.rule.to_owned(),
            argument: task.argument.to_string(),
        };
        Box::pin(async move {
            let timing = self.timing;
            let holder = self.holder;
            if !self
                .shared
                .try_lease(step.clone(), holder, timing.lasting)
                .await
                .map_err(|error| store_error(&error))?
            {
                // Every waiting worker looks for the holder's trace as soon as the lease is
                // given back, instead of taking it in turn.
                loop {
                    tokio::time::sleep(timing.poll).await;
                    if !self
                        .shared
                        .is_leased(step.clone())
                        .await
                        .map_err(|error| store_error(&error))?
                    {
                        return Ok(Claim::Freed);
                    }
                }
            }
            let shared = Arc::clone(&self.shared);
            let renewing = tokio::spawn(renew(Arc::clone(&shared), step.clone(), holder, timing));
            let pending = Arc::clone(&self.pending);
            Ok(Claim::Held(Lease::new(Box::pin(async move {
                renewing.abort();
                if let Err(error) = flush(shared.as_ref(), &pending).await {
                    eprintln!("writing back before giving a lease back failed: {error:#}");
                }
                if let Err(error) = shared.release_lease(step, holder).await {
                    eprintln!("giving a lease back failed, so it runs out on its own: {error:#}");
                }
            }))))
        })
    }
}

fn to_row(task: &TaskId, trace: &Trace) -> TraceRow {
    TraceRow {
        rule: task.rule.to_owned(),
        argument: task.argument.to_string(),
        deep_key: trace.deep_key,
        outcome: match &trace.outcome {
            Outcome::Made(output) => RowOutcome::Made(*output),
            Outcome::Failed(message) => RowOutcome::Failed(message.to_string()),
        },
        dependencies: trace
            .dependencies
            .iter()
            .map(|dependency| DependencyRow {
                rule: dependency.task.rule.to_owned(),
                argument: dependency.task.argument.to_string(),
                deep_key: dependency.deep_key,
                output: dependency.output,
            })
            .collect(),
    }
}

/// A row as a trace, if this worker knows its rule and every rule it needed.
fn from_row(rules: &Rules, row: TraceRow) -> Option<(TaskId, Trace)> {
    let task = TaskId::new(rules.intern(&row.rule)?, &row.argument);
    let dependencies = row
        .dependencies
        .into_iter()
        .map(|dependency| {
            Some(TraceDependency {
                task: TaskId::new(rules.intern(&dependency.rule)?, &dependency.argument),
                deep_key: dependency.deep_key,
                output: dependency.output,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    Some((
        task,
        Trace {
            dependencies,
            deep_key: row.deep_key,
            outcome: match row.outcome {
                RowOutcome::Made(output) => Outcome::Made(output),
                RowOutcome::Failed(message) => Outcome::Failed(Arc::from(message)),
            },
        },
    ))
}

/// Keeps a lease alive while its step runs. If the lease is lost to another worker or the
/// database can't be reached, the step still finishes; at worst one other worker repeats it.
async fn renew<S: SharedStore + ?Sized>(
    shared: Arc<S>,
    step: StepName,
    holder: LeaseHolder,
    timing: LeaseTiming,
) {
    loop {
        tokio::time::sleep(timing.renew_every).await;
        if !matches!(
            shared.try_lease(step.clone(), holder, timing.lasting).await,
            Ok(true)
        ) {
            return;
        }
    }
}
