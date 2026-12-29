//! Two people and an agent's branch editing the same cell at once merge per cell, and checkpoint
//! one file per edited entity without a conflict (decision 92; see
//! docs/architecture/game-pipeline/live-editing.md).

#[cfg(test)]
mod tests {
    extern crate alloc;

    use alloc::collections::BTreeMap;

    use homebase_collab::cell_sync::Cell;
    use homebase_collab::{CellEdits, CellOverlay, CellOverlays, EditSource};
    use homebase_project::overlay::{EntityEdit, EntityFileChange, checkpoint_entity};
    use uuid::Uuid;

    /// The server's copy of one cell, and a peer's: each applies what the other sends.
    fn relay(from: &CellOverlay, into: &CellOverlay) {
        into.apply_remote_update(&from.encode_update_for(&into.state_vector()))
            .expect("relay");
    }

    fn checkpoint(edits: &CellEdits) -> BTreeMap<Uuid, EntityFileChange> {
        edits
            .iter()
            .map(|(guid, edit)| {
                let base = (!edit.added).then_some(&br#"{"name":"base"}"#[..]);
                let change = checkpoint_entity(
                    base,
                    EntityEdit {
                        added: edit.added,
                        deleted: edit.deleted,
                        fields: &edit.fields,
                    },
                )
                .expect("every edited file reads");
                (*guid, change)
            })
            .collect()
    }

    #[test]
    fn two_people_and_an_agent_branch_merge_per_cell_and_checkpoint() {
        let lamp = Uuid::from_u128(1);
        let table = Uuid::from_u128(2);
        let chair = Uuid::from_u128(3);
        let crate_ = Uuid::from_u128(4);
        let cell: Cell = [0, 0];

        // Main's cell, as the server holds it, and two people's copies of it.
        let mut server: CellOverlays<Cell> = CellOverlays::default();
        server
            .edit(cell)
            .set_fields(table, [("name", "\"table\"".to_owned())], EditSource::Local);
        let alice = CellOverlay::from_state(&server.edit(cell).encode_full_update()).expect("load");
        let bob = CellOverlay::from_state(&server.edit(cell).encode_full_update()).expect("load");

        // The agent's branch forks main's cell before anyone edits on.
        let agent = server.edit(cell).fork();

        // At once: both move the lamp (one field, two values), Alice turns it, Bob deletes
        // the chair, and the agent adds a crate and renames the table.
        alice.set_fields(
            lamp,
            [
                ("translation", "[1.0,0.0,0.0]".to_owned()),
                ("rotation", "[0.0,0.7071,0.0,0.7071]".to_owned()),
            ],
            EditSource::Local,
        );
        bob.set_fields(
            lamp,
            [("translation", "[2.0,0.0,0.0]".to_owned())],
            EditSource::Local,
        );
        bob.delete_entity(chair, EditSource::Local);
        agent.add_entity(
            crate_,
            [("name", "\"crate\"".to_owned())],
            EditSource::Local,
        );
        agent.set_fields(
            table,
            [("name", "\"long table\"".to_owned())],
            EditSource::Local,
        );

        // The relay: each person's edits reach the server, and the server's reach each person.
        let Some(main) = server.get(&cell) else {
            panic!("main's cell has a document");
        };
        relay(&alice, main);
        relay(&bob, main);
        relay(main, &alice);
        relay(main, &bob);
        // Accept merges the branch's cell into main's.
        main.merge_from(&agent).expect("merge the branch");
        relay(main, &alice);
        relay(main, &bob);

        let merged = main.edits();
        assert_eq!(alice.edits(), merged, "Alice sees main");
        assert_eq!(bob.edits(), merged, "Bob sees main");
        let lamp_fields = &merged[&lamp].fields;
        assert_eq!(
            lamp_fields.len(),
            2,
            "the turn survives the concurrent move"
        );
        assert!(
            ["[1.0,0.0,0.0]", "[2.0,0.0,0.0]"].contains(&lamp_fields["translation"].as_str()),
            "the move is one of the two"
        );
        assert!(merged[&chair].deleted, "the chair is gone");
        assert!(merged[&crate_].added, "the agent's crate is in");
        assert_eq!(
            merged[&table].fields["name"], "\"long table\"",
            "the agent's rename, made after main's, wins"
        );

        // The checkpoint writes one file per edited entity, the same from every copy.
        let files = checkpoint(&merged);
        assert_eq!(
            files,
            checkpoint(&alice.edits()),
            "the same files from Alice's copy"
        );
        assert_eq!(files.len(), 4, "four entity files change");
        assert_eq!(
            files[&chair],
            EntityFileChange::Delete,
            "the chair's file goes"
        );
        // Committed: the cell's document is dropped, so the clean cell holds nothing.
        server.drop_cell(&cell);
        assert!(server.is_empty(), "a checkpointed cell holds no document");
    }
}
