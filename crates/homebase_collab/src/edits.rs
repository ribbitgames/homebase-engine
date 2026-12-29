//! [`CellEdits`]: what an overlay says about a cell's entities, as plain values, and how a player
//! keeps showing what a checkpoint took out of the overlay. See
//! docs/architecture/game-pipeline/live-editing.md.

use alloc::collections::BTreeMap;

use uuid::Uuid;

use crate::overlay::{CellOverlay, CommittedAs};

/// What the overlay says about one entity.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct EntityEdit {
    /// Made since the checkpoint: no base entity lies under it.
    pub added: bool,
    /// Deleted: the base entity, and any field set on it, is gone.
    pub deleted: bool,
    /// Fields of the entity file that changed, by name, each as its JSON text.
    pub fields: BTreeMap<String, String>,
}

/// A cell's edits, by entity GUID, in GUID order.
pub type CellEdits = BTreeMap<Uuid, EntityEdit>;

/// Lays `newer` over `edits`.
pub fn lay_over(edits: &mut CellEdits, newer: CellEdits) {
    for (entity, edit) in newer {
        let under = edits.entry(entity).or_default();
        // An entity made again after its deletion was committed is back.
        under.deleted = edit.deleted || (under.deleted && !edit.added);
        under.added |= edit.added;
        under.fields.extend(edit.fields);
    }
}

/// What `after` says that `before` did not.
#[must_use]
pub fn made_between(before: &CellEdits, after: &CellEdits) -> CellEdits {
    let nothing = EntityEdit::default();
    after
        .iter()
        .filter_map(|(entity, edit)| {
            let old = before.get(entity).unwrap_or(&nothing);
            let made = EntityEdit {
                added: edit.added && !old.added,
                deleted: edit.deleted && !old.deleted,
                fields: edit
                    .fields
                    .iter()
                    .filter(|(field, json)| old.fields.get(*field) != Some(json))
                    .map(|(field, json)| (field.clone(), json.clone()))
                    .collect(),
            };
            (made != nothing).then_some((*entity, made))
        })
        .collect()
}

/// Adds to `kept` what the overlay said in `before` and a checkpoint has taken out since, at the
/// values it committed.
///
/// A player's cells come from the commit it opened, which lacks those edits, so it goes on
/// laying them over. A player that never saw them in the overlay does not: its commit may
/// already hold them, or something newer.
pub fn keep_committed(kept: &mut CellEdits, before: &CellEdits, overlay: &CellOverlay) {
    let after = overlay.edits();
    let nothing = EntityEdit::default();
    let mut committed = CellEdits::new();
    for (entity, was) in before {
        let is = after.get(entity).unwrap_or(&nothing);
        let whole = overlay.committed_as(*entity);
        let edit = EntityEdit {
            added: was.added && !is.added && whole == Some(CommittedAs::Added),
            deleted: was.deleted && !is.deleted && whole == Some(CommittedAs::Deleted),
            fields: was
                .fields
                .keys()
                .filter(|field| !is.fields.contains_key(*field))
                .filter_map(|field| Some((field.clone(), overlay.committed_field(*entity, field)?)))
                .collect(),
        };
        if edit != nothing {
            committed.insert(*entity, edit);
        }
    }
    lay_over(kept, committed);
    // Something kept may have changed and been committed again while this player was away.
    for (entity, edit) in kept {
        for (field, json) in &mut edit.fields {
            if let Some(newer) = overlay.committed_field(*entity, field) {
                *json = newer;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EditSource;

    fn lamp() -> Uuid {
        Uuid::from_u128(1)
    }

    fn moved(overlay: &CellOverlay, to: &str) {
        overlay.set_fields(lamp(), [("translation", to.to_owned())], EditSource::Local);
    }

    #[test]
    fn a_player_keeps_showing_what_was_committed_at_its_last_value() {
        let server = CellOverlay::with_client_id(1);
        moved(&server, "[1,0,0]");
        let player = server.fork();
        // While this player was away, the lamp moved again and was committed.
        moved(&server, "[2,0,0]");
        server.commit(&server.edits(), EditSource::Local);
        let before = player.edits();
        player.merge_from(&server).expect("merge");
        let mut kept = CellEdits::new();
        keep_committed(&mut kept, &before, &player);
        assert!(player.edits().is_empty(), "nothing left to commit");
        assert_eq!(kept[&lamp()].fields["translation"], "[2,0,0]", "as in Lore");

        moved(&player, "[3,0,0]");
        lay_over(&mut kept, player.edits());
        assert_eq!(
            kept[&lamp()].fields["translation"],
            "[3,0,0]",
            "a new edit lies over what was committed"
        );
    }

    #[test]
    fn what_was_made_between_is_only_what_changed() {
        let overlay = CellOverlay::with_client_id(1);
        moved(&overlay, "[1,0,0]");
        let before = overlay.edits();
        assert!(made_between(&before, &before).is_empty(), "nothing made");
        overlay.set_fields(lamp(), [("scale", "[2,2,2]".to_owned())], EditSource::Local);
        let made = made_between(&before, &overlay.edits());
        assert_eq!(made[&lamp()].fields.len(), 1, "the scale alone: {made:?}");
    }
}
