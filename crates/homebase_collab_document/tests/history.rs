//! Undo takes back only this peer's own edits, in steps, and an undo reaches the other peers
//! as an ordinary edit.

#[cfg(test)]
mod tests {
    extern crate alloc;

    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicU64, Ordering};
    use std::collections::HashMap;

    use homebase_collab_document::{
        Any, CrdtEntityId, EditSource, History, STEP_GAP_MILLIS, SceneDoc,
    };
    use parking_lot::Mutex;

    const NOTE: &str = "note";

    /// A clock the test moves by hand.
    fn clock() -> (Arc<AtomicU64>, impl Fn() -> u64 + Send + Sync + 'static) {
        let time = Arc::new(AtomicU64::new(1_000));
        let read = time.clone();
        (time, move || read.load(Ordering::Relaxed))
    }

    fn later(time: &AtomicU64) {
        time.fetch_add(STEP_GAP_MILLIS * 2, Ordering::Relaxed);
    }

    fn text(value: &str) -> (String, Any) {
        ("text".to_owned(), Any::from(value))
    }

    fn add(scene: &SceneDoc, value: &str, source: EditSource) -> CrdtEntityId {
        let id = scene.mint_id();
        let fields: HashMap<String, Any> = core::iter::once(text(value)).collect();
        scene.insert_entity(&id, [(NOTE.to_owned(), fields)], source);
        id
    }

    fn read(scene: &SceneDoc, id: &CrdtEntityId) -> Option<String> {
        scene
            .component(id, NOTE)?
            .get("text")
            .map(|value| match value {
                Any::String(text) => text.to_string(),
                other => other.to_string(),
            })
    }

    fn write(scene: &SceneDoc, id: &CrdtEntityId, value: &str) {
        scene.set_fields(id, NOTE, [text(value)], EditSource::Local);
    }

    fn history(scene: &SceneDoc) -> (Arc<AtomicU64>, History) {
        let (time, now) = clock();
        (time, scene.history(now))
    }

    #[test]
    fn undo_takes_back_an_edit_and_redo_puts_it_back() {
        let scene = SceneDoc::with_client_id(1);
        let (time, history) = history(&scene);
        let id = add(&scene, "Level 1", EditSource::Local);
        later(&time);
        write(&scene, &id, "Level 2");

        assert!(history.undo());
        assert_eq!(read(&scene, &id).as_deref(), Some("Level 1"));
        assert!(history.undo());
        assert!(
            !scene.contains(&id),
            "undoing the creation removes the item"
        );
        assert!(!history.can_undo());

        assert!(history.redo());
        assert_eq!(read(&scene, &id).as_deref(), Some("Level 1"));
        assert!(history.redo());
        assert_eq!(read(&scene, &id).as_deref(), Some("Level 2"));
        assert!(!history.can_redo());
    }

    #[test]
    fn undo_brings_back_what_was_removed() {
        let scene = SceneDoc::with_client_id(1);
        let (time, history) = history(&scene);
        let id = add(&scene, "Boss arena", EditSource::Local);
        later(&time);
        scene.remove_entity(&id, EditSource::Local);
        assert!(!scene.contains(&id));

        assert!(history.undo());
        assert_eq!(read(&scene, &id).as_deref(), Some("Boss arena"));
    }

    #[test]
    fn a_peers_edits_are_never_undone() {
        let mine = SceneDoc::with_client_id(1);
        let theirs = SceneDoc::with_client_id(2);
        let (time, history) = history(&mine);
        let my_note = add(&mine, "mine", EditSource::Local);
        later(&time);
        let their_note = add(&theirs, "theirs", EditSource::Local);
        mine.merge_from(&theirs).expect("merge");

        assert!(history.undo());
        assert!(!mine.contains(&my_note));
        assert_eq!(read(&mine, &their_note).as_deref(), Some("theirs"));
        assert!(
            !history.can_undo(),
            "their note is not on this peer's stack"
        );
    }

    #[test]
    fn an_undo_reaches_the_other_peers() {
        let mine = SceneDoc::with_client_id(1);
        let theirs = SceneDoc::with_client_id(2);
        let (_time, history) = history(&mine);
        let sent = Arc::new(Mutex::new(Vec::new()));
        let _subscription = {
            let sent = sent.clone();
            mine.observe_updates(move |update, source| {
                if source == Some(EditSource::Local) {
                    sent.lock().push(update.to_vec());
                }
            })
            .expect("observe")
        };
        let id = add(&mine, "Level 1", EditSource::Local);
        assert!(history.undo());

        for update in sent.lock().drain(..) {
            theirs.apply_remote_update(&update).expect("apply");
        }
        assert!(
            !theirs.contains(&id),
            "the undo was sent as this peer's edit"
        );
    }

    #[test]
    fn edits_close_together_are_one_step() {
        let scene = SceneDoc::with_client_id(1);
        let (time, history) = history(&scene);
        let id = add(&scene, "L", EditSource::Local);
        later(&time);
        write(&scene, &id, "Le");
        write(&scene, &id, "Lev");

        assert!(history.undo());
        assert_eq!(read(&scene, &id).as_deref(), Some("L"));
    }

    #[test]
    fn a_held_step_undoes_at_once_however_long_it_lasts() {
        let scene = SceneDoc::with_client_id(1);
        let (time, history) = history(&scene);
        let id = add(&scene, "", EditSource::Local);
        later(&time);
        history.hold();
        for typed in ["B", "Bo", "Bos", "Boss"] {
            write(&scene, &id, typed);
            later(&time);
        }
        history.release();
        write(&scene, &id, "Boss arena");

        assert!(history.undo());
        assert_eq!(read(&scene, &id).as_deref(), Some("Boss"));
        assert!(history.undo());
        assert_eq!(read(&scene, &id).as_deref(), Some(""));
    }
}
