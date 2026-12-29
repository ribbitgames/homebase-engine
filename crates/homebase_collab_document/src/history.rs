//! [`History`]: undo and redo of one peer's own edits, never of a peer's.
//!
//! Every local write notes what it overwrote: an entity, a component or a field, and the value
//! it held. Undo writes those values back as ordinary edits of this peer, so an undo replicates
//! and merges exactly like any other edit; redo writes back what the undo overwrote.
//!
//! An undo never takes back a peer's work. A value is put back only if no peer changed that
//! place, or anything under or over it, after the step that overwrote it: undoing a note's
//! creation leaves it alone once a peer wrote in it, and undoing a text a peer has since
//! retyped leaves their text. A step with nothing left to put back is skipped for the one
//! before it. This is the rule Miro, Google Docs and Figma share.
//!
//! yrs has an undo manager of its own. It is not used: with several peers undoing at once it
//! could leave peers with different boards after a full sync, and could loop forever
//! (`tests/concurrent_undo.rs` found both).

use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::HashMap;

use parking_lot::Mutex;
use yrs::types::{Event, Events, PathSegment};
use yrs::{Any, TransactionMut};

use crate::doc::{EditSource, Patch};
use crate::store::Store;

/// Edits closer together than this, in milliseconds, undo as one step, unless a step is held
/// open with [`History::hold`].
pub const STEP_GAP_MILLIS: u64 = 500;

/// Where in a scene a change happened: an entity id, then `components` and a component's type
/// path, then a field. A change at a place covers every place under it.
pub type Place = Vec<Arc<str>>;

/// What a place held before an edit.
#[derive(Debug, Clone, PartialEq)]
pub enum Before {
    Absent,
    Field(Any),
    Component(Patch),
    Entity(HashMap<String, Patch>),
}

/// One place and what it held.
#[derive(Debug, Clone)]
pub struct Entry {
    pub place: Place,
    pub before: Before,
}

impl Entry {
    pub const fn new(place: Place, before: Before) -> Self {
        Self { place, before }
    }
}

/// Some edits that undo together.
#[derive(Debug)]
struct Step {
    /// In the order they were made; undone last first.
    entries: Vec<Entry>,
    /// The scene's change count right after the step's last edit.
    at: u64,
}

/// What a scene remembers for its history; the scene notes into it, the history reads it.
#[derive(Default)]
pub struct Journal {
    /// Whether a history exists, so a scene without one (the server's) notes nothing.
    on: AtomicBool,
    /// How many transactions changed the scene.
    changes: AtomicU64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    now: Option<Arc<dyn Fn() -> u64 + Send + Sync>>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// While an undo or redo writes, what its writes overwrite: the step that takes it back.
    replaying: Option<Vec<Entry>>,
    /// When this peer last edited, in the clock's milliseconds; 0 starts a new step.
    last_edit: u64,
    /// The time a held step stands still at; 0 when none is held.
    held: u64,
    /// Where peers changed the scene, and the change count when they last did.
    touched: HashMap<Place, u64>,
}

impl Journal {
    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    /// Counts a transaction, and remembers where a peer's changed the scene.
    pub fn observe(&self, transaction: &TransactionMut<'_>, events: &Events<'_>) {
        let count = self.changes.fetch_add(1, Ordering::Relaxed) + 1;
        if !self.is_on()
            || EditSource::from_origin(transaction.origin()) != Some(EditSource::Remote)
        {
            return;
        }
        let mut state = self.state.lock();
        for event in events.iter() {
            let Event::Map(event) = event else {
                continue;
            };
            let path: Place = event
                .path()
                .into_iter()
                .filter_map(|segment| match segment {
                    PathSegment::Key(key) => Some(key),
                    PathSegment::Index(_) => None,
                })
                .collect();
            for key in event.keys(transaction).keys() {
                let mut place = path.clone();
                place.push(key.clone());
                state.touched.insert(place, count);
            }
        }
    }

    /// Notes what a local edit overwrote, right after the edit.
    pub fn note(&self, entries: Vec<Entry>) {
        if entries.is_empty() {
            return;
        }
        let at = self.changes.load(Ordering::Relaxed);
        let mut state = self.state.lock();
        if let Some(replaying) = &mut state.replaying {
            replaying.extend(entries);
            return;
        }
        state.redo.clear();
        let now = match state.held {
            0 => state.now.as_ref().map_or(1, |now| now().max(1)),
            held => held,
        };
        let joins = state.last_edit != 0 && now.saturating_sub(state.last_edit) < STEP_GAP_MILLIS;
        state.last_edit = now;
        match state.undo.last_mut() {
            Some(step) if joins => {
                // The step keeps what each place held before its first edit.
                for entry in entries {
                    if !step.entries.iter().any(|kept| kept.place == entry.place) {
                        step.entries.push(entry);
                    }
                }
                step.at = at;
            }
            _ => state.undo.push(Step { entries, at }),
        }
    }

    /// Whether a peer changed `place`, or a place over or under it, after change `at`.
    fn touched_since(state: &State, place: &[Arc<str>], at: u64) -> bool {
        state
            .touched
            .iter()
            .any(|(touched, when)| *when > at && overlaps(touched, place))
    }
}

/// Whether one place is the other or lies under it.
fn overlaps(one: &[Arc<str>], other: &[Arc<str>]) -> bool {
    one.starts_with(other) || other.starts_with(one)
}

/// This peer's undo and redo of its own edits to one scene.
pub struct History {
    store: Store,
}

impl core::fmt::Debug for History {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("History")
            .field("can_undo", &self.can_undo())
            .field("can_redo", &self.can_redo())
            .finish_non_exhaustive()
    }
}

impl History {
    /// Starts noting this peer's edits. `now` is a clock in milliseconds; it only needs to move
    /// forward.
    pub(crate) fn new(store: Store, now: Arc<dyn Fn() -> u64 + Send + Sync>) -> Self {
        *store.journal.state.lock() = State {
            now: Some(now),
            ..State::default()
        };
        store.journal.on.store(true, Ordering::Relaxed);
        Self { store }
    }

    /// Takes back this peer's last step that still has something of its own to take back.
    /// Returns whether anything changed.
    pub fn undo(&self) -> bool {
        self.replay(true)
    }

    /// Puts back the last step undone, as far as no peer changed it since. Returns whether
    /// anything changed.
    pub fn redo(&self) -> bool {
        self.replay(false)
    }

    fn replay(&self, undo: bool) -> bool {
        self.release();
        while let Some(entries) = self.pop(undo) {
            for entry in &entries {
                // Already as it was: nothing to write, and nothing for the way back to undo.
                if self.store.read(&entry.place) != entry.before {
                    self.store.restore(entry);
                }
            }
            if self.push_back(undo) {
                return true;
            }
            // Nothing of this step was left to take back; try the one before it.
        }
        false
    }

    /// Takes the top step of a stack, and starts noting what replaying it overwrites. Gives
    /// the entries to replay, last first, less those a peer changed since.
    fn pop(&self, undo: bool) -> Option<Vec<Entry>> {
        let mut state = self.store.journal.state.lock();
        let stack = if undo {
            &mut state.undo
        } else {
            &mut state.redo
        };
        let step = stack.pop()?;
        state.replaying = Some(Vec::new());
        let entries = step
            .entries
            .into_iter()
            .rev()
            .filter(|entry| !Journal::touched_since(&state, &entry.place, step.at))
            .collect();
        drop(state);
        Some(entries)
    }

    /// Ends a replay: what it overwrote becomes a step on the other stack, the way back.
    /// Returns whether the replay wrote anything.
    fn push_back(&self, undo: bool) -> bool {
        let journal = &self.store.journal;
        let at = journal.changes.load(Ordering::Relaxed);
        let mut state = journal.state.lock();
        let written = state.replaying.take().unwrap_or_default();
        if written.is_empty() {
            return false;
        }
        let back = Step {
            entries: written,
            at,
        };
        if undo {
            state.redo.push(back);
        } else {
            state.undo.push(back);
        }
        true
    }

    #[must_use]
    pub fn can_undo(&self) -> bool {
        !self.store.journal.state.lock().undo.is_empty()
    }

    #[must_use]
    pub fn can_redo(&self) -> bool {
        !self.store.journal.state.lock().redo.is_empty()
    }

    /// Starts a step that lasts until [`Self::release`], however long it takes, such as typing
    /// in a text box: everything written meanwhile undoes at once.
    pub fn hold(&self) {
        let mut state = self.store.journal.state.lock();
        state.held = state.now.as_ref().map_or(1, |now| now().max(1));
        state.last_edit = 0;
    }

    /// Ends a held step; the next edit starts a new one. Does nothing when none is held.
    pub fn release(&self) {
        let mut state = self.store.journal.state.lock();
        if state.held != 0 {
            state.held = 0;
            state.last_edit = 0;
        }
    }

    /// Whether a step is held open.
    #[must_use]
    pub fn holding(&self) -> bool {
        self.store.journal.state.lock().held != 0
    }
}

impl Drop for History {
    fn drop(&mut self) {
        self.store.journal.on.store(false, Ordering::Relaxed);
    }
}
