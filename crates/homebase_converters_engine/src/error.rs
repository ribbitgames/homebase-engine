use homebase_content::Key;

use alloc::sync::Arc;

use crate::TaskId;

/// Why a step could not be resolved. Clone, because every step waiting on a failed one gets
/// the same failure.
///
/// A failure is either **permanent**, the same every time for the same inputs, or
/// **transient**, a matter of the machine or the network. Permanent failures are recorded under
/// the step's deep key like an output, so nothing retries them until an input changes. Transient
/// ones are never recorded; the scheduler retries them a bounded number of times.
#[derive(Clone, Debug, thiserror::Error)]
pub enum BuildError {
    /// The commit has no such file. `absent` stands for the missing file in the deep keys of the
    /// steps that needed it, so they are tried again once it exists.
    #[error("no file at {path}")]
    MissingFile { path: Arc<str>, absent: Key },
    #[error("no rule named {0}")]
    UnknownRule(&'static str),
    #[error("{task} depends on itself through {chain:?}")]
    Cycle { task: TaskId, chain: Vec<TaskId> },
    #[error("{task} failed: {message}")]
    RuleFailed {
        task: TaskId,
        deep_key: Key,
        message: Arc<str>,
        transient: bool,
        /// Found recorded under its deep key rather than run now.
        recorded: bool,
    },
    #[error("the store has no output for {0}")]
    MissingOutput(TaskId),
    #[error("a compute slot stopped: {0}")]
    Compute(Arc<str>),
    /// A listed file could not be fetched, which a retry may fix.
    #[error("fetching {path} failed: {message}")]
    Fetch { path: Arc<str>, message: Arc<str> },
    /// This computer failed at the step, not the step's inputs: a full disk, a program that is
    /// missing or crashed. Another worker, or a retry, may do better.
    #[error("this computer failed: {0}")]
    Machine(Arc<str>),
    /// The store workers share could not be reached, which a retry may fix.
    #[error("the shared store failed: {0}")]
    Store(Arc<str>),
}

impl BuildError {
    /// The computer's failure behind `error`, never recorded as the step's.
    pub fn machine(error: &anyhow::Error) -> Self {
        Self::Machine(Arc::from(format!("{error:#}")))
    }

    pub const fn is_transient(&self) -> bool {
        match self {
            Self::MissingOutput(_)
            | Self::Compute(_)
            | Self::Fetch { .. }
            | Self::Machine(_)
            | Self::Store(_) => true,
            Self::RuleFailed { transient, .. } => *transient,
            Self::MissingFile { .. } | Self::UnknownRule(_) | Self::Cycle { .. } => false,
        }
    }

    /// The deep key of what failed, when it has one: a step that needed it records it, so its own
    /// failure is keyed by it too.
    pub const fn deep_key(&self) -> Option<Key> {
        match self {
            Self::MissingFile { absent, .. } => Some(*absent),
            Self::RuleFailed { deep_key, .. } => Some(*deep_key),
            Self::UnknownRule(_)
            | Self::Cycle { .. }
            | Self::MissingOutput(_)
            | Self::Compute(_)
            | Self::Fetch { .. }
            | Self::Machine(_)
            | Self::Store(_) => None,
        }
    }
}

/// Whether a rule's error came, somewhere down its causes, from a transient failure.
pub fn is_transient(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<BuildError>()
            .is_some_and(BuildError::is_transient)
    })
}

/// Whether a failure may be recorded under its deep key: it is permanent, and everything it
/// failed on is part of that key. A cycle or an unknown rule is permanent but has no key, so a
/// step failing on one is not recorded either.
pub fn is_recordable(error: &anyhow::Error) -> bool {
    !error.chain().any(|cause| {
        cause
            .downcast_ref::<BuildError>()
            .is_some_and(|failure| failure.is_transient() || failure.deep_key().is_none())
    })
}
