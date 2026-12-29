use core::time::Duration;

use bytes::Bytes;
use futures_util::future::{self, BoxFuture};
use uuid::Uuid;

use crate::codec::Reader;
use crate::{BlobFuture, DecodeError, Key};

/// One conversion step's trace as the shared store keeps it: the step, its deep key, what it
/// made or why it failed, and what it needed, in the order it needed them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceRow {
    pub rule: String,
    pub argument: String,
    pub deep_key: Key,
    pub outcome: RowOutcome,
    pub dependencies: Vec<DependencyRow>,
}

/// What a step made, or the message of the permanent failure it ends in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowOutcome {
    Made(Key),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DependencyRow {
    pub rule: String,
    pub argument: String,
    pub deep_key: Key,
    pub output: Key,
}

/// How old converted results must be before a sweep forgets them. Everything in the shared store
/// can be converted again, so these only trade storage for conversion time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SweepPolicy {
    /// A blob no player or build has read for this many days goes.
    pub unused_days: u32,
    /// A trace recorded this many days ago or more goes.
    pub trace_days: u32,
    /// At most this many blobs per call, so one call never holds a long lock.
    pub batch: u32,
}

impl Default for SweepPolicy {
    fn default() -> Self {
        Self {
            unused_days: 30,
            trace_days: 90,
            batch: 1000,
        }
    }
}

/// What one sweep call forgot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub blobs: u64,
    pub traces: u64,
}

/// A step, by its rule's name and its argument, as the shared store files its traces and leases.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct StepName {
    pub rule: String,
    pub argument: String,
}

/// Who holds a lease: one per worker process, made when it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LeaseHolder(pub Uuid);

/// The store every worker shares: traces in Postgres, blobs in object storage.
///
/// It sits behind the server. Workers keep what they use in RAM, within a budget, and call it
/// rarely: for the traces of the steps a build reaches that RAM does not know, one batch per
/// level of the build's graph; once per build to write back what it added; and for a blob only
/// when RAM does not have it.
pub trait SharedStore: Send + Sync + 'static {
    /// Every trace recorded for each of `steps`, in one call. A step with none has no row.
    fn traces_of(&self, steps: Vec<StepName>) -> BoxFuture<'_, anyhow::Result<Vec<TraceRow>>>;
    fn record_traces(&self, rows: Vec<TraceRow>) -> BoxFuture<'_, anyhow::Result<()>>;
    fn get_blob(&self, hash: Key) -> BlobFuture;
    fn put_blobs(&self, blobs: Vec<Bytes>) -> BoxFuture<'_, anyhow::Result<()>>;
    /// Forgets up to `policy.batch` unused blobs and every trace past its age.
    fn sweep(&self, policy: SweepPolicy) -> BoxFuture<'_, anyhow::Result<Swept>>;

    /// Takes the lease on a heavy step for `holder` until `lasting` from now, or extends it if
    /// `holder` has it already. A lease past its time is anyone's, so a worker that died holding
    /// one holds nobody up for longer than that. `true` if `holder` holds it after the call.
    ///
    /// A store only one process uses needs no lease: a build already runs each step once per
    /// process. So by default every lease is granted.
    fn try_lease(
        &self,
        _step: StepName,
        _holder: LeaseHolder,
        _lasting: Duration,
    ) -> BoxFuture<'_, anyhow::Result<bool>> {
        Box::pin(future::ready(Ok(true)))
    }

    /// Whether some worker holds the step's lease and has not let it run out.
    fn is_leased(&self, _step: StepName) -> BoxFuture<'_, anyhow::Result<bool>> {
        Box::pin(future::ready(Ok(false)))
    }

    /// Gives a lease back, if `holder` still has it.
    fn release_lease(
        &self,
        _step: StepName,
        _holder: LeaseHolder,
    ) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(future::ready(Ok(())))
    }
}

const DEPENDENCIES_MAGIC: [u8; 8] = *b"HBDEPS1\0";

/// Packs a trace's dependencies into one value, so a trace is one row and the traces of a batch
/// of steps come in one query.
pub fn encode_dependencies(dependencies: &[DependencyRow]) -> Vec<u8> {
    let mut output = Vec::with_capacity(16 + dependencies.len() * 112);
    output.extend_from_slice(&DEPENDENCIES_MAGIC);
    crate::codec::write_varint(&mut output, dependencies.len());
    for dependency in dependencies {
        for text in [&dependency.rule, &dependency.argument] {
            crate::codec::write_varint(&mut output, text.len());
            output.extend_from_slice(text.as_bytes());
        }
        output.extend_from_slice(dependency.deep_key.as_bytes());
        output.extend_from_slice(dependency.output.as_bytes());
    }
    output
}

/// # Errors
///
/// The value was not written by [`encode_dependencies`], or is cut short.
pub fn decode_dependencies(bytes: &[u8]) -> Result<Vec<DependencyRow>, DecodeError> {
    let mut reader = Reader::new(bytes);
    if reader.take(8)? != DEPENDENCIES_MAGIC.as_slice() {
        return Err(DecodeError::WrongMagic);
    }
    let count = reader.varint()?;
    let mut dependencies = Vec::with_capacity(count.min(bytes.len() / 66));
    for _ in 0..count {
        let rule = reader.text()?;
        let argument = reader.text()?;
        let deep_key = reader.key()?;
        let output = reader.key()?;
        dependencies.push(DependencyRow {
            rule,
            argument,
            deep_key,
            output,
        });
    }
    Ok(dependencies)
}

#[cfg(test)]
mod tests {
    use super::{DependencyRow, decode_dependencies, encode_dependencies};
    use crate::Key;

    #[test]
    fn dependencies_round_trip() {
        let dependencies = vec![
            DependencyRow {
                rule: "file".to_owned(),
                argument: "shaders/water.wgsl".to_owned(),
                deep_key: Key::of_bytes(b"a"),
                output: Key::of_bytes(b"a"),
            },
            DependencyRow {
                rule: "shader.preprocess".to_owned(),
                argument: "shaders/common.wgsl".to_owned(),
                deep_key: Key::of_bytes(b"b"),
                output: Key::of_bytes(b"c"),
            },
        ];
        let bytes = encode_dependencies(&dependencies);
        assert_eq!(decode_dependencies(&bytes).unwrap(), dependencies);
        assert!(decode_dependencies(bytes.get(..bytes.len() - 1).unwrap()).is_err());
    }
}
