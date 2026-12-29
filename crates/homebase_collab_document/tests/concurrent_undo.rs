//! Several peers editing the same items while undoing and redoing, interleaved: every peer
//! ends on the same board, an undo never takes back a peer's later edit, and none of it panics.

#[cfg(test)]
mod tests {
    extern crate alloc;

    use alloc::collections::BTreeMap;
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicU64, Ordering};
    use std::collections::HashMap;

    use homebase_collab_document::{
        Any, CrdtEntityId, EditSource, History, STEP_GAP_MILLIS, SceneDoc,
    };

    const PART: &str = "part";

    /// One person's page: its document, its history and the clock that history reads.
    struct Peer {
        scene: SceneDoc,
        history: History,
        time: Arc<AtomicU64>,
    }

    impl Peer {
        fn new(client: u64) -> Self {
            let scene = SceneDoc::with_client_id(client);
            let time = Arc::new(AtomicU64::new(1_000));
            let clock = time.clone();
            let history = scene.history(move || clock.load(Ordering::Relaxed));
            Self {
                scene,
                history,
                time,
            }
        }

        /// Moves the clock past the step gap, so the next edit is a step of its own.
        fn tick(&self) {
            self.time.fetch_add(STEP_GAP_MILLIS * 2, Ordering::Relaxed);
        }

        fn add(&self, fields: &[(&str, &str)]) -> CrdtEntityId {
            self.tick();
            let id = self.scene.mint_id();
            let patch: HashMap<String, Any> = fields
                .iter()
                .map(|(field, value)| ((*field).to_owned(), Any::from(*value)))
                .collect();
            self.scene
                .insert_entity(&id, [(PART.to_owned(), patch)], EditSource::Local);
            id
        }

        fn write(&self, id: &CrdtEntityId, field: &str, value: &str) {
            self.tick();
            self.scene.set_fields(
                id,
                PART,
                [(field.to_owned(), Any::from(value))],
                EditSource::Local,
            );
        }

        fn remove(&self, id: &CrdtEntityId) {
            self.tick();
            self.scene.remove_entity(id, EditSource::Local);
        }

        fn undo(&self) -> bool {
            self.tick();
            self.history.undo()
        }

        fn redo(&self) -> bool {
            self.tick();
            self.history.redo()
        }

        fn read(&self, id: &CrdtEntityId, field: &str) -> Option<String> {
            match self.scene.component(id, PART)?.get(field)? {
                Any::String(text) => Some(text.to_string()),
                other => Some(other.to_string()),
            }
        }

        /// The whole board, comparable between peers.
        fn board(&self) -> BTreeMap<String, BTreeMap<String, String>> {
            self.scene
                .entity_ids()
                .into_iter()
                .map(|id| {
                    let fields = self
                        .scene
                        .component(&id, PART)
                        .unwrap_or_default()
                        .into_iter()
                        .map(|(field, value)| (field, value.to_string()))
                        .collect();
                    (id.as_str().to_owned(), fields)
                })
                .collect()
        }
    }

    /// Each peer receives everything the others have.
    fn sync(peers: &[&Peer]) {
        for into in peers {
            for from in peers {
                into.scene.merge_from(&from.scene).expect("merge");
            }
        }
    }

    fn assert_converged(peers: &[&Peer]) {
        let first = peers[0].board();
        for peer in &peers[1..] {
            assert_eq!(peer.board(), first, "peers disagree after a full sync");
        }
    }

    /// The board each peer's saved state reloads into: a peer's own state must be whole.
    fn reloaded(peer: &Peer) -> BTreeMap<String, BTreeMap<String, String>> {
        let copy = Peer {
            scene: SceneDoc::from_state(&peer.scene.encode_full_update()).expect("reload"),
            history: SceneDoc::new().history(|| 1),
            time: Arc::new(AtomicU64::new(0)),
        };
        copy.board()
    }

    #[test]
    fn undo_never_takes_back_a_peers_later_write_to_the_same_field() {
        let ada = Peer::new(1);
        let grace = Peer::new(2);
        let note = ada.add(&[("text", "draft")]);
        ada.write(&note, "text", "Ada's");
        sync(&[&ada, &grace]);
        grace.write(&note, "text", "Grace's");
        sync(&[&ada, &grace]);

        // Her text was retyped by Grace, and the note holds Grace's text: nothing is Ada's to
        // take back, so the note and Grace's text stay.
        assert!(!ada.undo());
        sync(&[&ada, &grace]);
        assert_eq!(ada.read(&note, "text").as_deref(), Some("Grace's"));
        assert_converged(&[&ada, &grace]);
    }

    #[test]
    fn undo_brings_back_the_value_it_overwrote_from_a_peer() {
        let ada = Peer::new(1);
        let grace = Peer::new(2);
        let note = grace.add(&[("text", "Grace's")]);
        sync(&[&ada, &grace]);
        ada.write(&note, "text", "Ada's");
        sync(&[&ada, &grace]);

        assert!(ada.undo());
        sync(&[&ada, &grace]);
        assert_eq!(grace.read(&note, "text").as_deref(), Some("Grace's"));
        assert_converged(&[&ada, &grace]);
    }

    #[test]
    fn undo_of_one_field_keeps_a_peers_other_field() {
        let ada = Peer::new(1);
        let grace = Peer::new(2);
        let note = ada.add(&[("text", "x"), ("color", "yellow")]);
        sync(&[&ada, &grace]);
        ada.write(&note, "text", "Ada's");
        grace.write(&note, "color", "pink");
        sync(&[&ada, &grace]);

        assert!(ada.undo());
        sync(&[&ada, &grace]);
        assert_eq!(grace.read(&note, "text").as_deref(), Some("x"));
        assert_eq!(grace.read(&note, "color").as_deref(), Some("pink"));
        assert_converged(&[&ada, &grace]);
    }

    #[test]
    fn undoing_a_creation_spares_the_note_once_a_peer_wrote_in_it() {
        let ada = Peer::new(1);
        let grace = Peer::new(2);
        let note = ada.add(&[("text", "Ada's")]);
        sync(&[&ada, &grace]);
        grace.write(&note, "color", "pink");
        sync(&[&ada, &grace]);

        assert!(
            !ada.undo(),
            "removing the note would take back Grace's colour"
        );
        sync(&[&ada, &grace]);
        assert!(grace.scene.contains(&note));
        assert_converged(&[&ada, &grace]);
    }

    #[test]
    fn an_overwritten_step_is_skipped_for_the_one_before_it() {
        let ada = Peer::new(1);
        let grace = Peer::new(2);
        let first = ada.add(&[("text", "first")]);
        let second = ada.add(&[("text", "second")]);
        sync(&[&ada, &grace]);
        ada.write(&second, "text", "Ada's");
        sync(&[&ada, &grace]);
        grace.write(&second, "text", "Grace's");
        sync(&[&ada, &grace]);

        // The text edit and the second note are Grace's now; the first note is Ada's alone.
        assert!(ada.undo());
        assert!(!ada.scene.contains(&first));
        assert_eq!(ada.read(&second, "text").as_deref(), Some("Grace's"));
    }

    #[test]
    fn concurrent_writes_only_the_one_shown_can_be_undone() {
        let ada = Peer::new(1);
        let grace = Peer::new(2);
        let note = ada.add(&[("text", "start")]);
        sync(&[&ada, &grace]);
        ada.write(&note, "text", "Ada's");
        grace.write(&note, "text", "Grace's");
        sync(&[&ada, &grace]);
        let shown = ada.read(&note, "text");

        // One write won and is shown everywhere; the other was never seen. Its writer's undo
        // would take back the shown one, so only the shown one's writer can undo.
        ada.undo();
        grace.undo();
        sync(&[&ada, &grace]);
        assert_converged(&[&ada, &grace]);
        assert_ne!(shown.as_deref(), Some("start"));
        assert_eq!(ada.read(&note, "text").as_deref(), Some("start"));
    }

    #[test]
    fn undo_and_redo_interleaved_across_peers_converge() {
        let ada = Peer::new(1);
        let grace = Peer::new(2);
        let note = ada.add(&[("text", "start")]);
        sync(&[&ada, &grace]);
        ada.write(&note, "text", "a1");
        sync(&[&ada, &grace]);
        grace.write(&note, "text", "g1");
        ada.undo();
        sync(&[&ada, &grace]);
        grace.undo();
        ada.redo();
        sync(&[&ada, &grace]);
        grace.redo();
        ada.undo();
        sync(&[&ada, &grace]);
        assert_converged(&[&ada, &grace]);
    }

    #[test]
    fn redo_never_overwrites_a_peers_later_write() {
        let ada = Peer::new(1);
        let grace = Peer::new(2);
        let note = ada.add(&[("text", "start")]);
        ada.write(&note, "text", "Ada's");
        assert!(ada.undo());
        sync(&[&ada, &grace]);
        grace.write(&note, "text", "Grace's");
        sync(&[&ada, &grace]);

        assert!(!ada.redo());
        assert_eq!(ada.read(&note, "text").as_deref(), Some("Grace's"));
    }

    #[test]
    fn undoing_a_removal_a_peer_edited_meanwhile_converges() {
        let ada = Peer::new(1);
        let grace = Peer::new(2);
        let note = ada.add(&[("text", "start")]);
        sync(&[&ada, &grace]);
        ada.remove(&note);
        grace.write(&note, "text", "Grace's");
        sync(&[&ada, &grace]);

        assert!(ada.undo());
        sync(&[&ada, &grace]);
        assert!(ada.scene.contains(&note), "the removal was undone");
        assert_converged(&[&ada, &grace]);
    }

    #[test]
    fn undoing_an_edit_to_an_item_a_peer_removed_leaves_it_removed() {
        let ada = Peer::new(1);
        let grace = Peer::new(2);
        let note = grace.add(&[("text", "start")]);
        sync(&[&ada, &grace]);
        ada.write(&note, "text", "Ada's");
        grace.remove(&note);
        sync(&[&ada, &grace]);

        ada.undo();
        sync(&[&ada, &grace]);
        assert!(
            !grace.scene.contains(&note),
            "an undo never brings back a peer's removal"
        );
        assert_converged(&[&ada, &grace]);
    }

    /// A small, fixed sequence of pseudo-random numbers, so a failure replays.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, sides: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) % sides
        }
    }

    /// Three peers on a handful of shared items, each step one of: add, write a field, remove,
    /// undo, redo, or pass updates between two peers. After a full sync all three agree, and
    /// each one's saved state reloads into that same board.
    #[test]
    fn random_interleavings_converge() {
        for seed in 0..300 {
            let mut dice = Dice(seed);
            let peers = [Peer::new(1), Peer::new(2), Peer::new(3)];
            let first = peers[0].add(&[("text", "start"), ("color", "yellow")]);
            sync(&[&peers[0], &peers[1], &peers[2]]);
            let mut items = vec![first];
            for _ in 0..80 {
                let who = usize::try_from(dice.roll(3)).expect("small");
                let which =
                    items[usize::try_from(dice.roll(items.len() as u64)).expect("small")].clone();
                let value = format!("v{}", dice.roll(1_000));
                match dice.roll(9) {
                    0 => items.push(peers[who].add(&[("text", value.as_str())])),
                    1 | 2 => peers[who].write(&which, "text", &value),
                    3 => peers[who].write(&which, "color", &value),
                    4 => peers[who].remove(&which),
                    5 | 6 => {
                        peers[who].undo();
                    }
                    7 => {
                        peers[who].redo();
                    }
                    _ => {
                        let other = usize::try_from(dice.roll(3)).expect("small");
                        peers[who]
                            .scene
                            .merge_from(&peers[other].scene)
                            .expect("merge");
                    }
                }
            }
            sync(&[&peers[0], &peers[1], &peers[2]]);
            let board = peers[0].board();
            for peer in &peers {
                assert_eq!(
                    peer.board(),
                    board,
                    "seed {seed}: peers disagree after a full sync"
                );
                assert_eq!(
                    reloaded(peer),
                    board,
                    "seed {seed}: a saved state reloads differently"
                );
            }
        }
    }
}
