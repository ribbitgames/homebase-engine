use alloc::collections::BTreeMap;

use homebase_content::Key;

use crate::TaskId;

/// Each converted asset's output hash, by the step that made it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest(pub BTreeMap<TaskId, Key>);

impl Manifest {
    /// Entries whose output differs from `before`, or that `before` does not have.
    #[must_use]
    pub fn changed_since(&self, before: &Self) -> Vec<TaskId> {
        self.0
            .iter()
            .filter(|(task, output)| before.0.get(*task) != Some(*output))
            .map(|(task, _)| task.clone())
            .collect()
    }
}
