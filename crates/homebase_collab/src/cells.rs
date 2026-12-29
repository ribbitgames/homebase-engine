//! [`CellOverlays`]: the live overlays of the cells someone has edited, one document per cell,
//! made on the first edit and dropped when the cell unloads or its edits are checkpointed.
//!
//! The key is the caller's: the player keys by cell, the server by project, branch, scene and
//! cell. A cell nobody edited has no entry, so what this holds grows with the edits, never with
//! the world.

use core::hash::Hash;
use std::collections::HashMap;

use anyhow::Result;

use crate::overlay::CellOverlay;

/// One overlay per edited cell.
#[derive(Debug)]
pub struct CellOverlays<K> {
    cells: HashMap<K, CellOverlay>,
}

impl<K> Default for CellOverlays<K> {
    fn default() -> Self {
        Self {
            cells: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash> CellOverlays<K> {
    /// The cell's overlay, made empty on the first edit.
    pub fn edit(&mut self, cell: K) -> &CellOverlay {
        self.cells.entry(cell).or_default()
    }

    /// The cell's overlay, if it was edited.
    pub fn get(&self, cell: &K) -> Option<&CellOverlay> {
        self.cells.get(cell)
    }

    /// Applies a peer's update to a cell, making its overlay if this is the cell's first edit.
    ///
    /// # Errors
    ///
    /// Fails when the bytes are not a yrs update; the overlay made for it stays, empty.
    pub fn apply(&mut self, cell: K, update: &[u8]) -> Result<()> {
        self.edit(cell).apply_remote_update(update)
    }

    /// Forgets a cell's overlay: the cell unloaded, or its edits are in Lore now.
    pub fn drop_cell(&mut self, cell: &K) -> Option<CellOverlay> {
        self.cells.remove(cell)
    }

    /// How many cells hold an overlay.
    #[must_use]
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Every cell holding an overlay.
    pub fn cells(&self) -> impl Iterator<Item = &K> {
        self.cells.keys()
    }

    /// Every edited cell with its overlay.
    pub fn iter(&self) -> impl Iterator<Item = (&K, &CellOverlay)> {
        self.cells.iter()
    }
}
