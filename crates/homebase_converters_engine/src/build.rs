use alloc::collections::BTreeMap;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::collections::{HashMap, HashSet};

use bytes::Bytes;
use futures_util::future::{self, BoxFuture, FutureExt, Shared};
use homebase_content::{Key, KeyBuilder};
use parking_lot::Mutex;
use tokio::sync::Semaphore;

use crate::error::{is_recordable, is_transient};
use homebase_content::AssetGuid;

use crate::store::Claim;
use crate::{
    ASSET_RULE, BuildError, Manifest, Outcome, Rule, Rules, Source, Store, TaskId, Trace,
    TraceDependency,
};

type Pending = Shared<BoxFuture<'static, Result<Resolved, BuildError>>>;

/// Changing the meaning of a deep key means changing this, so old keys stop matching.
const DEEP_KEY_DOMAIN: &str = "homebase_converters 2026-12-19 deep key";

/// One build of one commit. Each step is resolved at most once per build, however many steps
/// need it; the cache it reads and fills is shared by every build.
#[derive(Clone)]
pub struct Build(Arc<Inner>);

struct Inner {
    source: Arc<dyn Source>,
    store: Arc<dyn Store>,
    rules: Rules,
    cpu: Semaphore,
    busy: AtomicUsize,
    pending: Mutex<HashMap<TaskId, Pending>>,
    probed: Mutex<HashMap<TaskId, Option<Key>>>,
    statistics: Mutex<Statistics>,
}

/// A resolved step: the key that finds it, and the hash of what it made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub deep_key: Key,
    pub output: Key,
}

/// What the build did, per rule.
#[derive(Clone, Debug, Default)]
pub struct Statistics {
    /// Steps that ran their rule.
    pub runs: BTreeMap<&'static str, usize>,
    /// Steps found by their deep key alone, without reading or resolving their inputs.
    pub deep_hits: BTreeMap<&'static str, usize>,
    /// Steps whose deep key missed, but whose inputs turned out to be byte for byte the same.
    pub cutoff_hits: BTreeMap<&'static str, usize>,
    /// Steps that failed before with the same inputs, answered from that record without running.
    pub recorded_failures: BTreeMap<&'static str, usize>,
    /// Heavy steps another worker ran while this one waited on their lease.
    pub waited: BTreeMap<&'static str, usize>,
    /// Steps run again because their output had been evicted from the store.
    pub reconverted: BTreeMap<&'static str, usize>,
    /// Raw files whose bytes were read, as opposed to only their hash.
    pub files_read: usize,
    /// The most steps that were computing at once.
    pub busiest: usize,
}

impl Statistics {
    pub fn runs(&self, rule: &str) -> usize {
        self.runs.get(rule).copied().unwrap_or_default()
    }

    pub fn deep_hits(&self, rule: &str) -> usize {
        self.deep_hits.get(rule).copied().unwrap_or_default()
    }

    pub fn cutoff_hits(&self, rule: &str) -> usize {
        self.cutoff_hits.get(rule).copied().unwrap_or_default()
    }

    pub fn recorded_failures(&self, rule: &str) -> usize {
        self.recorded_failures
            .get(rule)
            .copied()
            .unwrap_or_default()
    }

    pub fn waited(&self, rule: &str) -> usize {
        self.waited.get(rule).copied().unwrap_or_default()
    }

    pub fn reconverted(&self, rule: &str) -> usize {
        self.reconverted.get(rule).copied().unwrap_or_default()
    }
}

/// What a running rule uses to reach the build.
pub struct Context {
    build: Build,
    chain: Arc<Vec<TaskId>>,
    needed: Mutex<Vec<TraceDependency>>,
}

impl Build {
    /// `cpu_slots` is how many steps may compute at once. A step waiting on a dependency does
    /// not count, so a deep chain of needs cannot use up the slots and stall.
    pub fn new(
        source: Arc<dyn Source>,
        store: Arc<dyn Store>,
        rules: Rules,
        cpu_slots: usize,
    ) -> Self {
        Self(Arc::new(Inner {
            source,
            store,
            rules,
            cpu: Semaphore::new(cpu_slots),
            busy: AtomicUsize::new(0),
            pending: Mutex::default(),
            probed: Mutex::default(),
            statistics: Mutex::default(),
        }))
    }

    /// # Errors
    ///
    /// The step, or one it needs, failed; see [`BuildError`].
    pub async fn resolve(&self, task: TaskId) -> Result<Resolved, BuildError> {
        self.resolve_within(task, &Arc::new(Vec::new())).await
    }

    /// Resolves every target concurrently and lists what each made.
    ///
    /// # Errors
    ///
    /// The first target that failed.
    pub async fn manifest(
        &self,
        targets: impl IntoIterator<Item = TaskId>,
    ) -> Result<Manifest, BuildError> {
        let targets: Vec<TaskId> = targets.into_iter().collect();
        self.prefetch(targets.clone()).await?;
        let resolved =
            future::try_join_all(targets.iter().map(|task| self.resolve(task.clone()))).await?;
        Ok(Manifest(
            targets
                .into_iter()
                .zip(resolved)
                .map(|(task, resolved)| (task, resolved.output))
                .collect(),
        ))
    }

    /// Asks the store for the traces of `targets` and of every step their traces reach, one batch
    /// per level of the graph, so resolving them afterwards finds what it can in RAM. Without
    /// it, each step asks for its own traces as it is reached.
    ///
    /// # Errors
    ///
    /// The store could not be reached.
    pub async fn prefetch(
        &self,
        targets: impl IntoIterator<Item = TaskId>,
    ) -> Result<(), BuildError> {
        self.probe_all(targets.into_iter().collect()).await
    }

    /// The step's output if it is known without running its rule, by its deep key or by early
    /// cutoff (which may resolve its dependencies, running theirs). `None` if its rule would have
    /// to run: stale-while-revalidate callers serve an older output meanwhile ([`Build::last_made`]).
    ///
    /// # Errors
    ///
    /// The step failed before with the same inputs, or a dependency could not be resolved.
    pub async fn find(&self, task: TaskId) -> Result<Option<Resolved>, BuildError> {
        if task.is_raw() || task.is_listing() {
            return self.resolve(task).await.map(Some);
        }
        let rule = Arc::clone(
            self.0
                .rules
                .get(task.rule)
                .ok_or(BuildError::UnknownRule(task.rule))?,
        );
        self.find_now(&task, rule.as_ref(), &Arc::new(Vec::new()))
            .await
    }

    /// What the step made the last time the store recorded it making anything, whatever its
    /// inputs were then: the stale output a caller may serve while the step converts again.
    ///
    /// # Errors
    ///
    /// The store could not be reached.
    pub async fn last_made(&self, task: &TaskId) -> Result<Option<Key>, BuildError> {
        Ok(self
            .traces_of(task)
            .await?
            .iter()
            .rev()
            .find_map(|trace| match trace.outcome {
                Outcome::Made(output) => Some(output),
                Outcome::Failed(_) => None,
            }))
    }

    /// The bytes a resolved step made. For a raw file this is the one place its content is read.
    ///
    /// # Errors
    ///
    /// The file or the stored output is gone. A converted output may have been evicted: see
    /// [`Context::need`], which converts it again.
    pub async fn load(&self, task: &TaskId, resolved: Resolved) -> Result<Bytes, BuildError> {
        if task.is_listing() {
            return Ok(Bytes::from(self.0.source.list(&task.argument).join("\n")));
        }
        if task.is_raw() {
            self.0.statistics.lock().files_read += 1;
            let path = self.raw_path(task).ok_or_else(|| missing(task))?;
            return self
                .0
                .source
                .read(&path)
                .await
                .map_err(|error| BuildError::Fetch {
                    path: Arc::from(path),
                    message: Arc::from(format!("{error:#}")),
                });
        }
        self.0
            .store
            .get(&resolved.output)
            .await
            .ok_or_else(|| BuildError::MissingOutput(task.clone()))
    }

    /// The bytes a resolved step made, converted again if the store no longer has them, as
    /// [`Context::need`] does for a rule. For a caller outside every rule, such as a tool
    /// writing the outputs out.
    ///
    /// # Errors
    ///
    /// The file is gone, or the step failed when it ran again.
    pub async fn fetch(&self, task: &TaskId, resolved: Resolved) -> Result<Bytes, BuildError> {
        match self.load(task, resolved).await {
            Err(BuildError::MissingOutput(_)) => self.reconvert(task, &Arc::new(Vec::new())).await,
            loaded => loaded,
        }
    }

    /// Runs a step again whatever its traces say, because its output was evicted. A rule is
    /// deterministic, so the output comes back under the same hash.
    async fn reconvert(
        &self,
        task: &TaskId,
        chain: &Arc<Vec<TaskId>>,
    ) -> Result<Bytes, BuildError> {
        let rule = Arc::clone(
            self.0
                .rules
                .get(task.rule)
                .ok_or(BuildError::UnknownRule(task.rule))?,
        );
        let resolved = self.run(task, rule, chain).await?;
        count(&mut self.0.statistics.lock().reconverted, task.rule);
        self.load(task, resolved).await
    }

    /// A blob of the store by its hash, such as an output [`Build::last_made`] named.
    pub async fn stored(&self, hash: &Key) -> Option<Bytes> {
        self.0.store.get(hash).await
    }

    /// The commit the build reads.
    pub fn source(&self) -> &Arc<dyn Source> {
        &self.0.source
    }

    pub fn statistics(&self) -> Statistics {
        self.0.statistics.lock().clone()
    }

    // A cycle entered from both ends at once by different callers would wait on itself here:
    // each side finds the other already pending. The production scheduler keeps the graph of
    // waiters in Postgres and refuses the need that would close a loop.
    fn resolve_within(&self, task: TaskId, chain: &Arc<Vec<TaskId>>) -> Pending {
        if chain.contains(&task) {
            let error = BuildError::Cycle {
                task,
                chain: chain.to_vec(),
            };
            return future::ready(Err(error)).boxed().shared();
        }
        let mut pending = self.0.pending.lock();
        if let Some(existing) = pending.get(&task) {
            return existing.clone();
        }
        let build = self.clone();
        let chain = Arc::clone(chain);
        let key = task.clone();
        let resolving = async move { build.resolve_now(task, chain).await }
            .boxed()
            .shared();
        pending.insert(key, resolving.clone());
        resolving
    }

    async fn resolve_now(
        self,
        task: TaskId,
        chain: Arc<Vec<TaskId>>,
    ) -> Result<Resolved, BuildError> {
        if task.is_listing() {
            let key = listing_key(&self.0.source.list(&task.argument));
            return Ok(Resolved {
                deep_key: key,
                output: key,
            });
        }
        if task.is_raw() {
            let hash = self.raw_hash(&task).ok_or_else(|| missing(&task))?;
            return Ok(Resolved {
                deep_key: hash,
                output: hash,
            });
        }
        let rule = Arc::clone(
            self.0
                .rules
                .get(task.rule)
                .ok_or(BuildError::UnknownRule(task.rule))?,
        );
        let resolved = if let Some(found) = self.find_now(&task, rule.as_ref(), &chain).await? {
            found
        } else if rule.leased() {
            self.run_leased(&task, rule, &chain).await?
        } else {
            count(&mut self.0.statistics.lock().runs, task.rule);
            self.run(&task, rule, &chain).await?
        };
        self.0.probed.lock().insert(task, Some(resolved.deep_key));
        Ok(resolved)
    }

    /// Runs a heavy step under its lease, unless another worker holding it made what this build
    /// needs meanwhile: then that is found by its trace, and nothing runs here.
    async fn run_leased(
        &self,
        task: &TaskId,
        rule: Arc<dyn Rule>,
        chain: &Arc<Vec<TaskId>>,
    ) -> Result<Resolved, BuildError> {
        loop {
            let claim = self.0.store.lease(task).await?;
            // Another worker may have converted it while this one waited, or just before.
            self.0.store.forget_traces(task);
            self.0.probed.lock().remove(task);
            let found = self.find_now(task, rule.as_ref(), chain).await;
            let lease = match claim {
                Claim::Held(lease) => lease,
                Claim::Freed => match found? {
                    Some(found) => {
                        count(&mut self.0.statistics.lock().waited, task.rule);
                        return Ok(found);
                    }
                    // The holder made something else, failed, or died: claim it again.
                    None => continue,
                },
            };
            if let Some(found) = found? {
                lease.release().await;
                return Ok(found);
            }
            count(&mut self.0.statistics.lock().runs, task.rule);
            let ran = self.run(task, rule, chain).await;
            // Given back after a failure too: a permanent one is recorded for the waiting
            // workers to find, and a transient one leaves the step to the next of them.
            lease.release().await;
            return ran;
        }
    }

    /// The step's output if it is known without running its rule: by deep key, or by early
    /// cutoff, which may resolve its dependencies. A failure recorded for its inputs is returned
    /// as such.
    async fn find_now(
        &self,
        task: &TaskId,
        rule: &dyn Rule,
        chain: &Arc<Vec<TaskId>>,
    ) -> Result<Option<Resolved>, BuildError> {
        // What another version of the rule made is no answer, whatever its inputs were.
        let traces: Vec<Trace> = self
            .traces_of(task)
            .await?
            .into_iter()
            .filter(|trace| made_by(rule, task, trace))
            .collect();
        if let Some(found) = self.deep_hit(&traces).await? {
            self.0
                .probed
                .lock()
                .insert(task.clone(), Some(found.deep_key));
            return match &found.outcome {
                Outcome::Made(output) => {
                    count(&mut self.0.statistics.lock().deep_hits, task.rule);
                    Ok(Some(Resolved {
                        deep_key: found.deep_key,
                        output: *output,
                    }))
                }
                Outcome::Failed(message) => {
                    count(&mut self.0.statistics.lock().recorded_failures, task.rule);
                    Err(BuildError::RuleFailed {
                        task: task.clone(),
                        deep_key: found.deep_key,
                        message: Arc::clone(message),
                        transient: false,
                        recorded: true,
                    })
                }
            };
        }
        let found = self.cutoff_hit(task, rule, &traces, chain).await;
        if found.is_some() {
            count(&mut self.0.statistics.lock().cutoff_hits, task.rule);
        }
        Ok(found)
    }

    async fn traces_of(&self, task: &TaskId) -> Result<Vec<Trace>, BuildError> {
        Ok(self
            .0
            .store
            .traces(vec![task.clone()])
            .await?
            .pop()
            .unwrap_or_default())
    }

    /// A trace whose every dependency still has the deep key it had. Checking it reads no file
    /// and runs no rule: the traces it needs come from the store, a batch per level of the graph.
    async fn deep_hit(&self, traces: &[Trace]) -> Result<Option<Trace>, BuildError> {
        self.probe_all(
            traces
                .iter()
                .flat_map(|trace| {
                    trace
                        .dependencies
                        .iter()
                        .map(|dependency| dependency.task.clone())
                })
                .collect(),
        )
        .await?;
        Ok(traces
            .iter()
            .find(|trace| {
                trace
                    .dependencies
                    .iter()
                    .all(|dependency| self.probed(&dependency.task) == Some(dependency.deep_key))
            })
            .cloned())
    }

    /// Learns the deep key of each of `tasks` that can be known without running anything. The
    /// traces of the steps it meets are asked for together, one batch per level of the graph,
    /// so a build of a hundred thousand steps asks a few dozen times, not a hundred thousand.
    async fn probe_all(&self, tasks: Vec<TaskId>) -> Result<(), BuildError> {
        let mut known: HashMap<TaskId, Vec<Trace>> = HashMap::new();
        let mut frontier = self.unprobed(tasks, &known);
        while !frontier.is_empty() {
            let traces = self.0.store.traces(frontier.clone()).await?;
            let mut next = Vec::new();
            for (task, traces) in frontier.into_iter().zip(traces) {
                next.extend(traces.iter().flat_map(|trace| {
                    trace
                        .dependencies
                        .iter()
                        .map(|dependency| dependency.task.clone())
                }));
                known.insert(task, traces);
            }
            frontier = self.unprobed(next, &known);
        }
        let mut visiting = HashSet::new();
        for task in known.keys() {
            self.evaluate(task, &known, &mut visiting);
        }
        Ok(())
    }

    /// The converted steps among `tasks` whose deep key this build has not looked for yet.
    fn unprobed(&self, tasks: Vec<TaskId>, known: &HashMap<TaskId, Vec<Trace>>) -> Vec<TaskId> {
        let probed = self.0.probed.lock();
        let mut seen = HashSet::new();
        tasks
            .into_iter()
            .filter(|task| {
                !task.is_raw()
                    && !task.is_listing()
                    && !probed.contains_key(task)
                    && !known.contains_key(task)
                    && seen.insert(task.clone())
            })
            .collect()
    }

    /// A step's deep key from the traces `probe_all` gathered: the first trace whose
    /// dependencies all still have their deep keys. A step met again while its own dependencies
    /// are being checked would be a cycle, which no recorded trace has; it counts as unknown.
    fn evaluate(
        &self,
        task: &TaskId,
        known: &HashMap<TaskId, Vec<Trace>>,
        visiting: &mut HashSet<TaskId>,
    ) -> Option<Key> {
        if task.is_listing() || task.is_raw() {
            return self.probed(task);
        }
        if let Some(found) = self.0.probed.lock().get(task) {
            return *found;
        }
        let traces = known.get(task)?;
        let rule = self.0.rules.get(task.rule)?;
        if !visiting.insert(task.clone()) {
            return None;
        }
        let found = traces
            .iter()
            .find(|trace| {
                made_by(rule.as_ref(), task, trace)
                    && trace.dependencies.iter().all(|dependency| {
                        self.evaluate(&dependency.task, known, visiting)
                            == Some(dependency.deep_key)
                    })
            })
            .map(|trace| trace.deep_key);
        visiting.remove(task);
        self.0.probed.lock().entry(task.clone()).or_insert(found);
        found
    }

    /// The deep key of a step as far as this build knows it, without asking the store. A raw
    /// file's is its hash, and a missing file has one too, so a step that failed for want of it
    /// is found by its key until the file exists.
    fn probed(&self, task: &TaskId) -> Option<Key> {
        if task.is_listing() {
            return Some(listing_key(&self.0.source.list(&task.argument)));
        }
        if task.is_raw() {
            return Some(
                self.raw_hash(task)
                    .unwrap_or_else(|| absent_key(&raw_name(task))),
            );
        }
        self.0.probed.lock().get(task).copied().flatten()
    }

    /// Where a raw file lies: its path, or the path its GUID is found at in the listing.
    fn raw_path(&self, task: &TaskId) -> Option<String> {
        if task.rule == ASSET_RULE {
            let guid = task.argument.parse().ok()?;
            self.0.source.asset_path(guid)
        } else {
            Some(task.argument.to_string())
        }
    }

    fn raw_hash(&self, task: &TaskId) -> Option<Key> {
        self.0.source.content_hash(&self.raw_path(task)?)
    }

    /// Early cutoff: brings a trace's dependencies up to date, in the order the rule needed them,
    /// and stops at the first whose output changed. If none did, the rule would see exactly what
    /// it saw before, so its old output is reused and filed under the new deep key.
    async fn cutoff_hit(
        &self,
        task: &TaskId,
        rule: &dyn Rule,
        traces: &[Trace],
        chain: &Arc<Vec<TaskId>>,
    ) -> Option<Resolved> {
        let chain = extended(chain, task);
        'traces: for trace in traces {
            // A recorded failure whose deep key missed means an input changed: run it again.
            let Outcome::Made(output) = trace.outcome else {
                continue;
            };
            let mut current = Vec::with_capacity(trace.dependencies.len());
            for dependency in &trace.dependencies {
                // A failure here only means this trace no longer applies: the rule may not need
                // that dependency any more. Running the rule reports real failures.
                let Ok(resolved) = self.resolve_within(dependency.task.clone(), &chain).await
                else {
                    continue 'traces;
                };
                if resolved.output != dependency.output {
                    continue 'traces;
                }
                current.push(TraceDependency {
                    task: dependency.task.clone(),
                    deep_key: resolved.deep_key,
                    output: resolved.output,
                });
            }
            let deep_key = deep_key(rule, task, &current);
            self.0.store.record(
                task.clone(),
                Trace {
                    dependencies: current,
                    deep_key,
                    outcome: Outcome::Made(output),
                },
            );
            return Some(Resolved { deep_key, output });
        }
        None
    }

    async fn run(
        &self,
        task: &TaskId,
        rule: Arc<dyn Rule>,
        chain: &Arc<Vec<TaskId>>,
    ) -> Result<Resolved, BuildError> {
        let context = Context {
            build: self.clone(),
            chain: extended(chain, task),
            needed: Mutex::default(),
        };
        let result = rule.run(&context, &task.argument).await;
        let dependencies = context.needed.into_inner();
        let deep_key = deep_key(rule.as_ref(), task, &dependencies);
        match result {
            Ok(bytes) => {
                let output = self.0.store.put(bytes);
                self.0.store.record(
                    task.clone(),
                    Trace {
                        dependencies,
                        deep_key,
                        outcome: Outcome::Made(output),
                    },
                );
                Ok(Resolved { deep_key, output })
            }
            Err(error) => {
                let message: Arc<str> = Arc::from(format!("{error:#}"));
                if is_recordable(&error) {
                    self.0.store.record(
                        task.clone(),
                        Trace {
                            dependencies,
                            deep_key,
                            outcome: Outcome::Failed(Arc::clone(&message)),
                        },
                    );
                }
                Err(BuildError::RuleFailed {
                    task: task.clone(),
                    deep_key,
                    message,
                    transient: is_transient(&error),
                    recorded: false,
                })
            }
        }
    }
}

impl Context {
    /// Waits for another step and returns what it made, recording it as a dependency. The
    /// caller holds no CPU slot while it waits.
    ///
    /// # Errors
    ///
    /// The step failed, or would close a cycle.
    pub async fn need(&self, task: TaskId) -> Result<Bytes, BuildError> {
        let resolved = match self.build.resolve_within(task.clone(), &self.chain).await {
            Ok(resolved) => resolved,
            Err(error) => {
                // A permanent failure joins this step's deep key, so if this step fails because of
                // it, that failure is recorded under a key that changes when the cause is fixed.
                if let Some(deep_key) = error.deep_key() {
                    self.note(task, deep_key, deep_key);
                }
                return Err(error);
            }
        };
        let bytes = match self.build.load(&task, resolved).await {
            Err(BuildError::MissingOutput(_)) => self.build.reconvert(&task, &self.chain).await?,
            loaded => loaded?,
        };
        self.note(task, resolved.deep_key, resolved.output);
        Ok(bytes)
    }

    /// The key of what another step made, without its bytes, recorded as a dependency as
    /// [`Context::need`] records it. For a raw file it is the content hash, known from the
    /// listing, so nothing is read: a rule that only lists what its inputs are uses it.
    ///
    /// # Errors
    ///
    /// The step failed, or would close a cycle.
    pub async fn key_of(&self, task: TaskId) -> Result<Key, BuildError> {
        match self.build.resolve_within(task.clone(), &self.chain).await {
            Ok(resolved) => {
                self.note(task, resolved.deep_key, resolved.output);
                Ok(resolved.output)
            }
            Err(error) => {
                if let Some(deep_key) = error.deep_key() {
                    self.note(task, deep_key, deep_key);
                }
                Err(error)
            }
        }
    }

    fn note(&self, task: TaskId, deep_key: Key, output: Key) {
        let mut needed = self.needed.lock();
        if !needed.iter().any(|dependency| dependency.task == task) {
            needed.push(TraceDependency {
                task,
                deep_key,
                output,
            });
        }
    }

    /// # Errors
    ///
    /// The commit has no file at `path`.
    pub async fn read(&self, path: &str) -> Result<Bytes, BuildError> {
        self.need(TaskId::file(path)).await
    }

    /// The raw file of the asset `guid`, wherever it lies: moving it changes nothing here.
    ///
    /// # Errors
    ///
    /// The commit has no file with this GUID.
    pub async fn read_asset(&self, guid: AssetGuid) -> Result<Bytes, BuildError> {
        self.need(TaskId::asset(guid)).await
    }

    /// Where the asset `guid` lies in the commit, from the listing alone: nothing is read and
    /// nothing recorded. For a rule that lays files out as the commit has them, such as a bake;
    /// what it depends on is the asset's content, which [`Context::read_asset`] records.
    pub fn asset_path(&self, guid: AssetGuid) -> Option<String> {
        self.build.0.source.asset_path(guid)
    }

    /// A rule's input: an asset when its argument is a GUID, else the file at that path.
    ///
    /// # Errors
    ///
    /// The commit has no such asset or file.
    pub async fn read_input(&self, argument: &str) -> Result<Bytes, BuildError> {
        match argument.parse::<AssetGuid>() {
            Ok(guid) => self.read_asset(guid).await,
            Err(_) => self.read(argument).await,
        }
    }

    /// Every file under `folder`, by its path from the root, sorted. The step depends on the
    /// list, not on the files: it reads those it wants.
    ///
    /// # Errors
    ///
    /// Never in practice: a listing is known without fetching.
    pub async fn list(&self, folder: &str) -> Result<Vec<String>, BuildError> {
        let bytes = self.need(TaskId::listing(folder)).await?;
        Ok(String::from_utf8_lossy(&bytes)
            .lines()
            .filter(|path| !path.is_empty())
            .map(String::from)
            .collect())
    }

    /// Runs heavy work on a CPU slot. The work is a plain closure, so it cannot `need` anything
    /// while holding the slot.
    ///
    /// # Errors
    ///
    /// The work panicked.
    pub async fn compute<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, BuildError> {
        let inner = &self.build.0;
        let _slot = inner
            .cpu
            .acquire()
            .await
            .map_err(|error| BuildError::Compute(Arc::from(error.to_string())))?;
        let busy = inner.busy.fetch_add(1, Ordering::SeqCst) + 1;
        {
            let mut statistics = inner.statistics.lock();
            statistics.busiest = statistics.busiest.max(busy);
        }
        let result = tokio::task::spawn_blocking(work).await;
        inner.busy.fetch_sub(1, Ordering::SeqCst);
        result.map_err(|error| BuildError::Compute(Arc::from(error.to_string())))
    }
}

/// The key that finds a step's output: its rule, its argument, and the deep keys of what it
/// needed, which reach down to raw content hashes. Sorted, so the order in which concurrent
/// needs finished does not change it.
fn deep_key(rule: &dyn Rule, task: &TaskId, dependencies: &[TraceDependency]) -> Key {
    let mut sorted: Vec<&TraceDependency> = dependencies.iter().collect();
    sorted.sort_by(|left, right| left.task.cmp(&right.task));
    sorted
        .into_iter()
        .fold(
            KeyBuilder::new(DEEP_KEY_DOMAIN)
                .text(rule.name())
                .number(rule.version())
                .text(&task.argument)
                .number(dependencies.len() as u64),
            |builder, dependency| {
                builder
                    .text(dependency.task.rule)
                    .text(&dependency.task.argument)
                    .key(&dependency.deep_key)
            },
        )
        .finish()
}

/// Whether the rule as it is now, its version included, made a trace: its deep key is the one the
/// rule would give what it needed. [`Build::last_made`] serves the others, as stale outputs.
fn made_by(rule: &dyn Rule, task: &TaskId, trace: &Trace) -> bool {
    trace.deep_key == deep_key(rule, task, &trace.dependencies)
}

/// Stands for the list of files under a folder, in the deep keys of the steps that listed it.
fn listing_key(paths: &[String]) -> Key {
    paths
        .iter()
        .fold(
            KeyBuilder::new("homebase_converters 2026-12-20 listing").number(paths.len() as u64),
            |builder, path| builder.text(path),
        )
        .finish()
}

/// Stands for a file the commit does not have, in the deep keys of the steps that wanted it.
fn absent_key(path: &str) -> Key {
    KeyBuilder::new("homebase_converters 2026-12-20 absent file")
        .text(path)
        .finish()
}

/// A raw file's path, or `asset(<guid>)` for one found by GUID.
fn raw_name(task: &TaskId) -> String {
    if task.rule == ASSET_RULE {
        task.to_string()
    } else {
        task.argument.to_string()
    }
}

fn missing(task: &TaskId) -> BuildError {
    let name = raw_name(task);
    BuildError::MissingFile {
        absent: absent_key(&name),
        path: Arc::from(name),
    }
}

fn extended(chain: &Arc<Vec<TaskId>>, task: &TaskId) -> Arc<Vec<TaskId>> {
    let mut extended = Vec::with_capacity(chain.len() + 1);
    extended.extend(chain.iter().cloned());
    extended.push(task.clone());
    Arc::new(extended)
}

fn count(counts: &mut BTreeMap<&'static str, usize>, rule: &'static str) {
    *counts.entry(rule).or_default() += 1;
}
