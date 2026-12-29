use core::time::Duration;
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context as _;
use bytes::Bytes;
use futures_util::future::{self, BoxFuture};
use homebase_content::Key;
use homebase_content::{
    BlobFuture, DependencyRow, RowOutcome, SharedStore, StepName, SweepPolicy, Swept, TraceRow,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

/// The [`SharedStore`] in a folder, for one machine converting on its own: blobs at
/// `content/ab/cd/<hash>`, as object storage keeps them, and traces as lines of JSON in
/// `traces.jsonl`.
///
/// It stands in for Postgres and object storage until workers share them, so a second build on
/// the same machine finds what the first converted. A blob's modification time is its last use,
/// moved forward at most once a day when it is read, and a trace carries the day it was recorded.
/// The traces file is read once and indexed by step, then again only if another process wrote
/// to it: one machine's traces fit in RAM, where a studio's do not.
pub struct FolderStore {
    root: PathBuf,
    index: Mutex<TraceIndex>,
}

/// The traces file by step, and how long the file was when read.
#[derive(Default)]
struct TraceIndex {
    length: Option<u64>,
    steps: HashMap<StepName, Vec<TraceRow>>,
}

#[derive(Serialize, Deserialize)]
struct TraceLine {
    rule: String,
    argument: String,
    deep_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    made: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<String>,
    dependencies: Vec<DependencyLine>,
    /// Days since 1970 when it was recorded.
    #[serde(default)]
    recorded_day: u64,
}

#[derive(Serialize, Deserialize)]
struct DependencyLine {
    rule: String,
    argument: String,
    deep_key: String,
    output: String,
}

impl FolderStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            index: Mutex::default(),
        }
    }

    fn blob(&self, hash: &Key) -> PathBuf {
        let hex = hash.to_string();
        let content = self.root.join("content");
        match (hex.get(..2), hex.get(2..4)) {
            (Some(first), Some(second)) => content.join(first).join(second).join(hex),
            _ => content.join(hex),
        }
    }

    fn traces(&self) -> PathBuf {
        self.root.join("traces.jsonl")
    }

    fn read_lines(&self) -> anyhow::Result<Vec<TraceLine>> {
        let Ok(text) = fs::read_to_string(self.traces()) else {
            return Ok(Vec::new());
        };
        text.lines()
            .filter(|line| !line.is_empty())
            .map(|line| Ok(serde_json::from_str(line)?))
            .collect()
    }

    fn length(&self) -> Option<u64> {
        fs::metadata(self.traces())
            .ok()
            .map(|metadata| metadata.len())
    }

    fn traces_now(&self, steps: &[StepName]) -> anyhow::Result<Vec<TraceRow>> {
        let mut index = self.index.lock();
        let length = self.length();
        if index.length != length || length.is_none() {
            index.steps.clear();
            for row in self.read_lines()?.into_iter().map(from_line) {
                let row = row?;
                index.steps.entry(step_of(&row)).or_default().push(row);
            }
            index.length = length;
        }
        let mut asked: Vec<&StepName> = steps.iter().collect();
        asked.sort_unstable();
        asked.dedup();
        let found = asked
            .into_iter()
            .filter_map(|step| index.steps.get(step))
            .flatten()
            .cloned()
            .collect();
        drop(index);
        Ok(found)
    }

    fn append_traces(&self, rows: &[TraceRow]) -> anyhow::Result<()> {
        fs::create_dir_all(&self.root)?;
        let mut index = self.index.lock();
        let before = self.length();
        let mut text = String::new();
        let today = today();
        for row in rows {
            text.push_str(&serde_json::to_string(&to_line(row, today))?);
            text.push('\n');
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.traces())?
            .write_all(text.as_bytes())?;
        // Still in step with the file: add what was written instead of reading it all again.
        if index.length == before {
            for row in rows {
                index
                    .steps
                    .entry(step_of(row))
                    .or_default()
                    .push(row.clone());
            }
            index.length = self.length();
        }
        drop(index);
        Ok(())
    }

    fn write_blobs(&self, blobs: &[Bytes]) -> anyhow::Result<()> {
        for bytes in blobs {
            let path = self.blob(&Key::of_bytes(bytes));
            if path.exists() {
                continue;
            }
            if let Some(folder) = path.parent() {
                fs::create_dir_all(folder)?;
            }
            // Written aside and renamed, so a reader never sees half a blob under its hash.
            let partial = path.with_extension("partial");
            fs::write(&partial, bytes)?;
            fs::rename(&partial, &path)?;
        }
        Ok(())
    }

    fn sweep_now(&self, policy: SweepPolicy) -> anyhow::Result<Swept> {
        let mut swept = Swept::default();
        let unused = Duration::from_secs(u64::from(policy.unused_days) * SECONDS_PER_DAY);
        let cutoff = SystemTime::now().checked_sub(unused).unwrap_or(UNIX_EPOCH);
        let mut old = Vec::new();
        collect_older(
            &self.root.join("content"),
            cutoff,
            policy.batch as usize,
            &mut old,
        );
        for path in old {
            fs::remove_file(path)?;
            swept.blobs += 1;
        }
        let lines = self.read_lines()?;
        let oldest_kept = today().saturating_sub(u64::from(policy.trace_days));
        let (kept, gone): (Vec<TraceLine>, Vec<TraceLine>) = lines
            .into_iter()
            .partition(|line| line.recorded_day > oldest_kept);
        if !gone.is_empty() {
            let mut text = String::new();
            for line in &kept {
                text.push_str(&serde_json::to_string(line)?);
                text.push('\n');
            }
            fs::write(self.traces(), text)?;
            swept.traces = gone.len() as u64;
        }
        Ok(swept)
    }
}

const SECONDS_PER_DAY: u64 = 86_400;

fn today() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() / SECONDS_PER_DAY)
}

/// Files under `folder` last modified before `cutoff`, at most `limit`.
fn collect_older(folder: &Path, cutoff: SystemTime, limit: usize, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        if found.len() >= limit {
            return;
        }
        let path = entry.path();
        if path.is_dir() {
            collect_older(&path, cutoff, limit, found);
        } else if entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .is_ok_and(|modified| modified < cutoff)
        {
            found.push(path);
        }
    }
}

/// Moves a blob's modification time to now if it is more than a day old, so a sweep sees it
/// as used.
fn mark_used(path: &Path) {
    let day_ago = SystemTime::now().checked_sub(Duration::from_secs(SECONDS_PER_DAY));
    let Ok(file) = fs::File::options().write(true).open(path) else {
        return;
    };
    let stale = file
        .metadata()
        .and_then(|metadata| metadata.modified())
        .is_ok_and(|modified| day_ago.is_some_and(|day_ago| modified < day_ago));
    if stale {
        drop(file.set_modified(SystemTime::now()));
    }
}

impl SharedStore for FolderStore {
    fn traces_of(&self, steps: Vec<StepName>) -> BoxFuture<'_, anyhow::Result<Vec<TraceRow>>> {
        Box::pin(future::ready(self.traces_now(&steps)))
    }

    fn record_traces(&self, rows: Vec<TraceRow>) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(future::ready(self.append_traces(&rows)))
    }

    fn get_blob(&self, hash: Key) -> BlobFuture {
        let path = self.blob(&hash);
        Box::pin(async move {
            let bytes = tokio::fs::read(&path).await.ok().map(Bytes::from)?;
            mark_used(&path);
            Some(bytes)
        })
    }

    fn put_blobs(&self, blobs: Vec<Bytes>) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(future::ready(self.write_blobs(&blobs)))
    }

    fn sweep(&self, policy: SweepPolicy) -> BoxFuture<'_, anyhow::Result<Swept>> {
        Box::pin(future::ready(self.sweep_now(policy)))
    }
}

fn to_line(row: &TraceRow, recorded_day: u64) -> TraceLine {
    let (made, failed) = match &row.outcome {
        RowOutcome::Made(output) => (Some(output.to_string()), None),
        RowOutcome::Failed(message) => (None, Some(message.clone())),
    };
    TraceLine {
        rule: row.rule.clone(),
        argument: row.argument.clone(),
        deep_key: row.deep_key.to_string(),
        made,
        failed,
        dependencies: row
            .dependencies
            .iter()
            .map(|dependency| DependencyLine {
                rule: dependency.rule.clone(),
                argument: dependency.argument.clone(),
                deep_key: dependency.deep_key.to_string(),
                output: dependency.output.to_string(),
            })
            .collect(),
        recorded_day,
    }
}

fn step_of(row: &TraceRow) -> StepName {
    StepName {
        rule: row.rule.clone(),
        argument: row.argument.clone(),
    }
}

fn key(hex: &str) -> anyhow::Result<Key> {
    Key::from_hex(hex).with_context(|| format!("{hex} is not a key"))
}

fn from_line(line: TraceLine) -> anyhow::Result<TraceRow> {
    let outcome = match (line.made, line.failed) {
        (Some(made), _) => RowOutcome::Made(key(&made)?),
        (None, failed) => RowOutcome::Failed(failed.unwrap_or_default()),
    };
    Ok(TraceRow {
        rule: line.rule,
        argument: line.argument,
        deep_key: key(&line.deep_key)?,
        outcome,
        dependencies: line
            .dependencies
            .into_iter()
            .map(|dependency| {
                Ok(DependencyRow {
                    rule: dependency.rule,
                    argument: dependency.argument,
                    deep_key: key(&dependency.deep_key)?,
                    output: key(&dependency.output)?,
                })
            })
            .collect::<anyhow::Result<_>>()?,
    })
}
