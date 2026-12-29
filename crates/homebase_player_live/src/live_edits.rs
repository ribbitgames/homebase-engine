//! Live edits over the played cells: one `homebase_collab` overlay per loaded cell that has
//! edits, laid over the cell's converted entities when it spawns, and dropped when it unloads.
//! See docs/architecture/game-pipeline/live-editing.md.
//!
//! What carries the edits is not this module's business: a transport (`live_socket`) hands what
//! the scene's socket said to [`LiveEdits::link`]'s inbox and sends what it finds in its outbox,
//! the socket's frames (`homebase_collab::cell_sync`). This module speaks y-sync over them: it
//! watches the cells it loads and lets go of those it unloads, and answers the server's state
//! vectors with what the server lacks. The server sends one for each watch and each edit it
//! saved, so an edit is this player's to keep until then: through a drop, after its cell
//! unloads, and when a checkpoint has dropped the document it was made on. `play --live-edits` makes edits from a
//! file through the same path.

use alloc::sync::Arc;

use bevy::platform::collections::{HashMap, HashSet};
use bevy::prelude::*;
use homebase_collab::cell_sync::CellFrame;
use homebase_collab::edits::{keep_committed, lay_over, made_between};
use homebase_collab::sync::{self, SyncFrame};
use homebase_collab::{
    CellEdits, CellOverlay, CellOverlays, EditSource, StateVector, is_empty_update,
};
use homebase_project::overlay::{EntityEdit, edited_scene};
use homebase_project::{CellCoord, SceneEntities};
use parking_lot::Mutex;

/// What a transport heard from the scene's socket.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Received {
    /// The socket is open, the first time or again after a drop.
    Connected,
    /// The socket dropped; the transport tries again.
    Disconnected,
    /// A frame from the server.
    Frame(CellFrame),
}

type Wake = Arc<dyn Fn() + Send + Sync>;

/// Where the transport and the player meet: what the socket said, what to send on it, and how
/// to wake the transport when there is something to send.
#[derive(Clone, Default)]
pub struct LiveLink {
    pub(crate) inbox: Arc<Mutex<Vec<Received>>>,
    pub(crate) outbox: Arc<Mutex<Vec<CellFrame>>>,
    waker: Arc<Mutex<Option<Wake>>>,
}

impl LiveLink {
    /// Called whenever frames are queued, so a transport that waits on its socket sends them at
    /// once rather than at its next look.
    pub fn on_queued(&self, wake: impl Fn() + Send + Sync + 'static) {
        *self.waker.lock() = Some(Arc::new(wake));
    }

    fn queue(&self, frames: impl IntoIterator<Item = CellFrame>) {
        let queued = {
            let mut outbox = self.outbox.lock();
            let before = outbox.len();
            outbox.extend(frames);
            before != outbox.len()
        };
        if queued && let Some(wake) = self.waker.lock().clone() {
            wake();
        }
    }
}

/// What this player remembers of a cell beside its overlay.
#[derive(Default)]
struct CellMemory {
    /// Edits a checkpoint took out of the overlay. The cells played come from the commit this
    /// player opened, which lacks them, so they go on being laid over it.
    settled: CellEdits,
    /// This player's edits the server has not said it saved.
    unsaved: CellEdits,
    /// How many of this player's changes to the overlay the server said it saved.
    acknowledged: u32,
    /// Frames the server answers with its state, sent on this socket and not answered yet.
    awaiting: u32,
}

/// The live edits of the cells this player holds.
#[derive(Resource, Default)]
pub struct LiveEdits {
    overlays: CellOverlays<CellCoord>,
    /// Cells that have or had an overlay, or wait for the server's answer.
    memory: HashMap<CellCoord, CellMemory>,
    /// Cells loaded, told to the server whenever the socket is open.
    watched: HashSet<CellCoord>,
    /// Cells unloaded with edits the server has not saved yet: kept, and watched, until it has.
    leaving: HashSet<CellCoord>,
    /// Cells whose overlay changed since they spawned.
    changed: HashSet<CellCoord>,
    link: LiveLink,
    connected: bool,
    /// The cell a peer's last edit came to, and when, in wall-clock milliseconds, to log how
    /// long it took to show.
    last_received: Option<(CellCoord, f64)>,
}

impl LiveEdits {
    /// The transport's side: what the socket said goes in its inbox, what is in its outbox
    /// goes out.
    #[must_use]
    pub fn link(&self) -> LiveLink {
        self.link.clone()
    }

    /// Whether the socket is open.
    #[must_use]
    pub const fn connected(&self) -> bool {
        self.connected
    }

    /// The overlays held: one per loaded cell that has edits, and per unloaded one whose edits
    /// the server has not saved yet.
    #[must_use]
    pub const fn overlays(&self) -> &CellOverlays<CellCoord> {
        &self.overlays
    }

    /// Everything laid over a cell: its live edits, over those committed since this player
    /// opened the game.
    #[must_use]
    pub fn edits(&self, cell: CellCoord) -> CellEdits {
        let mut edits = self
            .memory
            .get(&cell)
            .map_or_default(|memory| memory.settled.clone());
        if let Some(overlay) = self.overlays.get(&cell) {
            lay_over(&mut edits, overlay.edits());
        }
        edits
    }

    fn send(&self, frames: impl IntoIterator<Item = CellFrame>) {
        if self.connected {
            self.link.queue(frames);
        }
    }

    /// Sends the server a change of a cell, which it answers with its state once it is saved.
    fn send_change(&mut self, cell: CellCoord, message: Vec<u8>) {
        if self.connected {
            self.memory.entry(cell).or_default().awaiting += 1;
            self.send([CellFrame::Sync(cell, message)]);
        }
    }

    /// Makes an edit of this player's to a cell, shown at once and sent to the server.
    pub fn edit(&mut self, cell: CellCoord, edit: impl FnOnce(&CellOverlay)) {
        let overlay = self.overlays.edit(cell);
        let (state, before) = (overlay.state_vector(), overlay.edits());
        edit(overlay);
        let update = overlay.encode_update_for(&state);
        let made = made_between(&before, &overlay.edits());
        lay_over(&mut self.memory.entry(cell).or_default().unsaved, made);
        self.changed.insert(cell);
        self.send_change(cell, sync::encode_update_msg(&update));
    }

    /// Takes in what the socket said, for the cells in `loaded` and those not saved yet; edits
    /// of a cell already let go are dropped, as the server stops sending them.
    pub fn receive(&mut self, loaded: &HashSet<CellCoord>) {
        let received = core::mem::take(&mut *self.link.inbox.lock());
        for event in received {
            match event {
                Received::Connected => self.connected_again(),
                Received::Disconnected => self.connected = false,
                Received::Frame(CellFrame::Sync(cell, message))
                    if loaded.contains(&cell) || self.leaving.contains(&cell) =>
                {
                    self.sync(cell, &message);
                }
                Received::Frame(_) => {}
            }
        }
    }

    /// The socket opened: whatever was queued for the last one is stale. Watch every cell held
    /// again, asking for what this player lacks; the server's answer says what it lacks.
    fn connected_again(&mut self) {
        self.connected = true;
        self.link.outbox.lock().clear();
        for memory in self.memory.values_mut() {
            memory.awaiting = 0;
        }
        let held: Vec<CellCoord> = self.watched.union(&self.leaving).copied().collect();
        for cell in held {
            self.watch(cell);
        }
    }

    /// Watching a cell: tell the server, and ask it for what this player lacks of the cell.
    fn watch(&mut self, cell: CellCoord) {
        if !self.connected {
            return;
        }
        self.memory.entry(cell).or_default().awaiting += 1;
        self.send([CellFrame::Watch(cell), self.ask(cell)]);
    }

    fn ask(&self, cell: CellCoord) -> CellFrame {
        let have = self
            .overlays
            .get(&cell)
            .map_or_else(StateVector::default, CellOverlay::state_vector);
        CellFrame::Sync(cell, sync::encode_sync_step1(&have))
    }

    /// One y-sync message about a cell held.
    fn sync(&mut self, cell: CellCoord, message: &[u8]) {
        match sync::decode(message) {
            Ok(SyncFrame::Step1(remote)) => self.server_has(cell, &remote),
            Ok(SyncFrame::Step2(update) | SyncFrame::Update(update)) => {
                if is_empty_update(&update) {
                    return;
                }
                let overlay = self.overlays.edit(cell);
                let before = overlay.edits();
                match overlay.apply_remote_update(&update) {
                    Ok(()) => {
                        let memory = self.memory.entry(cell).or_default();
                        keep_committed(&mut memory.settled, &before, overlay);
                        self.changed.insert(cell);
                        self.last_received = Some((cell, wall_clock_millis()));
                    }
                    Err(error) => warn!("a live edit of cell {cell:?} did not apply: {error:#}"),
                }
            }
            Ok(SyncFrame::Other) => {}
            Err(error) => warn!("a live frame about cell {cell:?} did not read: {error:#}"),
        }
    }

    /// The server said what it has of a cell, all of it saved: send what it lacks.
    fn server_has(&mut self, cell: CellCoord, remote: &StateVector) {
        let memory = self.memory.entry(cell).or_default();
        memory.awaiting = memory.awaiting.saturating_sub(1);
        let Some(overlay) = self.overlays.get(&cell) else {
            return;
        };
        if overlay.outlived(remote, memory.acknowledged) {
            self.start_afresh(cell);
        } else {
            memory.acknowledged = overlay.own_clock_in(remote);
        }
        let (Some(overlay), Some(memory)) = (self.overlays.get(&cell), self.memory.get_mut(&cell))
        else {
            return;
        };
        if memory.acknowledged == overlay.own_clock() {
            memory.unsaved.clear();
            if self.leaving.remove(&cell) {
                self.let_go(cell);
            }
            return;
        }
        // Later answers are on their way, to changes this one does not count.
        if memory.awaiting == 0 {
            let missing = overlay.encode_update_for(remote);
            self.send_change(cell, sync::encode_sync_step2(&missing));
        }
    }

    /// The server dropped the document this player holds: its edits were committed while the
    /// player was away. Edits made on it since would build on history nobody has, so they are
    /// made again on a new one; the rest stays shown as committed.
    fn start_afresh(&mut self, cell: CellCoord) {
        let Some(old) = self.overlays.drop_cell(&cell) else {
            return;
        };
        let memory = self.memory.entry(cell).or_default();
        lay_over(&mut memory.settled, old.edits());
        memory.acknowledged = 0;
        self.overlays
            .edit(cell)
            .apply_edits(&memory.unsaved, EditSource::Local);
        self.changed.insert(cell);
        // The last question named the old document.
        self.send([self.ask(cell)]);
    }

    /// Stops watching a cell and drops its overlay. What it said stays laid over the cell, for
    /// when it loads again after a checkpoint has taken the edits out.
    fn let_go(&mut self, cell: CellCoord) {
        self.send([CellFrame::Unwatch(cell)]);
        self.changed.remove(&cell);
        let mut settled = self
            .memory
            .remove(&cell)
            .map_or_default(|memory| memory.settled);
        if let Some(overlay) = self.overlays.drop_cell(&cell) {
            lay_over(&mut settled, overlay.edits());
        }
        if !settled.is_empty() {
            self.memory.insert(
                cell,
                CellMemory {
                    settled,
                    ..CellMemory::default()
                },
            );
        }
    }

    /// Watches the cells loaded since last time, and lets go of those unloaded, with their
    /// overlays: a cell's document lives as long as the cell does, or until the server has saved
    /// this player's edits of it.
    pub fn follow(&mut self, loaded: &HashSet<CellCoord>) {
        let new: Vec<CellCoord> = loaded.difference(&self.watched).copied().collect();
        for cell in new {
            // One still leaving was never let go.
            if !self.leaving.remove(&cell) {
                self.watch(cell);
            }
        }
        let gone: Vec<CellCoord> = self.watched.difference(loaded).copied().collect();
        for cell in gone {
            let saved = self.memory.get(&cell).is_none_or(|memory| {
                self.overlays
                    .get(&cell)
                    .is_none_or(|overlay| overlay.own_clock() == memory.acknowledged)
            });
            if saved {
                self.let_go(cell);
            } else {
                self.leaving.insert(cell);
            }
        }
        self.watched.clone_from(loaded);
    }

    /// Cells whose overlay changed since last asked.
    pub fn take_changed(&mut self) -> Vec<CellCoord> {
        self.changed.drain().collect()
    }

    /// The cell a peer's edit came to since last asked, and when, in wall-clock milliseconds.
    pub const fn take_received(&mut self) -> Option<(CellCoord, f64)> {
        self.last_received.take()
    }

    /// What a cell shows: its converted entities, with its live edits laid over them if it has
    /// any.
    pub fn shown(
        &self,
        cell: CellCoord,
        base: &Arc<SceneEntities>,
        scene: &str,
    ) -> Arc<SceneEntities> {
        let edits = self.edits(cell);
        if edits.is_empty() {
            return Arc::clone(base);
        }
        let edited = edited_scene(
            base,
            scene,
            edits.iter().map(|(guid, edit)| {
                (
                    *guid,
                    EntityEdit {
                        added: edit.added,
                        deleted: edit.deleted,
                        fields: &edit.fields,
                    },
                )
            }),
        );
        for problem in &edited.problems {
            if !base.problems.contains(problem) {
                warn!("scene {scene}: {problem}");
            }
        }
        Arc::new(edited)
    }
}

/// Milliseconds since 1970, one clock for every player on a computer, to measure how long an
/// edit took from one player to another.
#[must_use]
pub fn wall_clock_millis() -> f64 {
    #[cfg(target_arch = "wasm32")]
    {
        js_sys::Date::now()
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |since| since.as_secs_f64() * 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    const HERE: CellCoord = [0, 0];

    fn cells(list: &[CellCoord]) -> HashSet<CellCoord> {
        list.iter().copied().collect()
    }

    fn sent(live: &LiveEdits) -> Vec<CellFrame> {
        core::mem::take(&mut *live.link.outbox.lock())
    }

    fn told(live: &mut LiveEdits, loaded: &HashSet<CellCoord>, event: Received) {
        live.link.inbox.lock().push(event);
        live.receive(loaded);
    }

    /// The server's side of the socket for one cell, as `homebase_backend_scenes` keeps it.
    #[derive(Default)]
    struct Server {
        overlay: CellOverlay,
    }

    impl Server {
        /// Answers everything `live` sent, until it has nothing more to say. Returns how many
        /// changes came.
        fn answer(&self, live: &mut LiveEdits, loaded: &HashSet<CellCoord>) -> usize {
            let mut changes = 0;
            for _round in 0..10 {
                let frames = sent(live);
                if frames.is_empty() {
                    return changes;
                }
                for frame in frames {
                    let state = || sync::encode_sync_step1(&self.overlay.state_vector());
                    let reply = match frame {
                        CellFrame::Watch(_) => state(),
                        CellFrame::Unwatch(_) => continue,
                        CellFrame::Sync(_, message) => match sync::decode(&message) {
                            Ok(SyncFrame::Step1(remote)) => {
                                sync::encode_sync_step2(&self.overlay.encode_update_for(&remote))
                            }
                            Ok(SyncFrame::Step2(update) | SyncFrame::Update(update)) => {
                                changes += 1;
                                self.overlay.apply_remote_update(&update).expect("update");
                                let _left_out = self.overlay.forget_waiting_updates();
                                state()
                            }
                            other => panic!("the player sent {other:?}"),
                        },
                    };
                    let frame = CellFrame::Sync(HERE, reply);
                    live.link.inbox.lock().push(Received::Frame(frame));
                }
                live.receive(loaded);
            }
            panic!("the player never stops asking");
        }

        fn commit(&self) {
            self.overlay
                .commit(&self.overlay.edits(), EditSource::Local);
        }

        fn translation(&self) -> Option<String> {
            translation(&self.overlay.edits())
        }
    }

    fn player(server: &Server, loaded: &HashSet<CellCoord>) -> LiveEdits {
        let mut live = LiveEdits::default();
        told(&mut live, loaded, Received::Connected);
        live.follow(loaded);
        server.answer(&mut live, loaded);
        live
    }

    fn lift(live: &mut LiveEdits, y: u8) {
        live.edit(HERE, |overlay| {
            overlay.set_fields(
                Uuid::from_u128(1),
                [("translation", format!("[0, {y}, 0]"))],
                EditSource::Local,
            );
        });
    }

    fn translation(edits: &CellEdits) -> Option<String> {
        edits
            .get(&Uuid::from_u128(1))?
            .fields
            .get("translation")
            .cloned()
    }

    fn shows(live: &LiveEdits) -> Option<String> {
        translation(&live.edits(HERE))
    }

    /// An edit reaches the other player, and one made while the socket was closed goes out when
    /// it opens again.
    #[test]
    fn edits_cross_and_survive_a_drop() {
        let loaded = cells(&[HERE]);
        let server = Server::default();
        let mut first = player(&server, &loaded);
        let mut second = player(&server, &loaded);

        lift(&mut first, 5);
        let frames = sent(&first);
        assert_eq!(frames.len(), 1, "one update");
        told(&mut second, &loaded, Received::Frame(frames[0].clone()));
        assert_eq!(second.take_changed(), [HERE], "the cell spawns again");
        assert_eq!(shows(&second).as_deref(), Some("[0, 5, 0]"));

        // The first update is lost with the socket, and another edit is made without one.
        told(&mut first, &loaded, Received::Disconnected);
        lift(&mut first, 7);
        assert!(
            sent(&first).is_empty(),
            "nothing is queued for a closed socket"
        );
        told(&mut first, &loaded, Received::Connected);
        assert_eq!(server.answer(&mut first, &loaded), 1, "all of it at once");
        assert_eq!(server.translation().as_deref(), Some("[0, 7, 0]"));
    }

    #[test]
    fn edits_on_their_way_are_not_sent_twice() {
        let loaded = cells(&[HERE]);
        let server = Server::default();
        let mut live = player(&server, &loaded);
        for y in 1..=5 {
            lift(&mut live, y);
        }
        assert_eq!(server.answer(&mut live, &loaded), 5, "one change an edit");
        assert!(live.memory[&HERE].unsaved.is_empty(), "all saved");
    }

    #[test]
    fn a_player_goes_on_editing_and_seeing_what_a_checkpoint_committed() {
        let loaded = cells(&[HERE]);
        let server = Server::default();
        let mut live = player(&server, &loaded);
        lift(&mut live, 5);
        server.answer(&mut live, &loaded);
        let before = server.overlay.state_vector();
        server.commit();
        let update = sync::encode_update_msg(&server.overlay.encode_update_for(&before));
        told(
            &mut live,
            &loaded,
            Received::Frame(CellFrame::Sync(HERE, update)),
        );
        assert_eq!(
            shows(&live).as_deref(),
            Some("[0, 5, 0]"),
            "the commit it plays lacks the move"
        );
        lift(&mut live, 6);
        server.answer(&mut live, &loaded);
        assert_eq!(server.translation().as_deref(), Some("[0, 6, 0]"));
    }

    #[test]
    fn edits_made_away_reach_a_server_that_dropped_the_document() {
        let loaded = cells(&[HERE]);
        let server = Server::default();
        let mut live = player(&server, &loaded);
        lift(&mut live, 5);
        server.answer(&mut live, &loaded);
        told(&mut live, &loaded, Received::Disconnected);
        live.edit(HERE, |overlay| {
            overlay.set_fields(
                Uuid::from_u128(2),
                [("scale", "[2, 2, 2]".to_owned())],
                EditSource::Local,
            );
        });

        // A checkpoint committed the first edit and, nobody watching, dropped the overlay.
        let server = Server::default();
        told(&mut live, &loaded, Received::Connected);
        server.answer(&mut live, &loaded);
        let edits = server.overlay.edits();
        assert_eq!(
            edits.keys().copied().collect::<Vec<_>>(),
            [Uuid::from_u128(2)],
            "the edit made away, and not the committed one again"
        );
        assert!(!server.overlay.has_missing_updates());
        assert_eq!(shows(&live).as_deref(), Some("[0, 5, 0]"), "still shown");
    }

    #[test]
    fn a_cell_unloaded_with_unsaved_edits_is_kept_until_they_are_saved() {
        let (here, nowhere) = (cells(&[HERE]), cells(&[]));
        let server = Server::default();
        let mut live = player(&server, &here);
        told(&mut live, &here, Received::Disconnected);
        lift(&mut live, 5);
        live.follow(&nowhere);
        assert_eq!(live.overlays().len(), 1, "the only copy of the edit");
        told(&mut live, &nowhere, Received::Connected);
        server.answer(&mut live, &nowhere);
        assert_eq!(server.translation().as_deref(), Some("[0, 5, 0]"));
        assert_eq!(live.overlays().len(), 0, "saved, so let go");
    }

    #[test]
    fn a_cell_not_held_is_not_answered() {
        let loaded = cells(&[HERE]);
        let mut live = player(&Server::default(), &loaded);
        let ask = sync::encode_sync_step1(&StateVector::default());
        told(
            &mut live,
            &loaded,
            Received::Frame(CellFrame::Sync([9, 9], ask)),
        );
        assert_eq!(sent(&live), Vec::<CellFrame>::new());
    }
}
