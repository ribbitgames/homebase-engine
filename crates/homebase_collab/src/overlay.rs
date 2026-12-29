//! [`CellOverlay`]: the live edits of one spatial cell of a scene, as a yrs document of sparse
//! overrides keyed by entity GUID. See docs/architecture/game-pipeline/live-editing.md.
//!
//! The cell's converted archive is the base and is never copied in: the document holds only
//! what people and agents changed since the last checkpoint. An untouched entity costs nothing,
//! so a cell with five edited entities holds five entities' worth of overrides whatever its size.
//!
//! ```text
//! Doc
//! ├── "fields":  Map<"<guid>/<field>", JSON text>   a field of the entity file, overridden
//! ├── "added":   Map<guid, true>                    an entity made since the checkpoint
//! ├── "deleted": Map<guid, true>                    a tombstone; it wins over any field
//! └── "committed": Map<"<guid>/<field>", JSON text>, Map<guid, "added" | "deleted">
//!                                                   what a checkpoint took out of the others
//! ```
//!
//! The maps are flat on purpose: every override is one register in a root map, never a map
//! nested under the entity. Two peers that each create the same nested map concurrently keep
//! only one of them, which would drop the other peer's first edit of that entity.

use anyhow::{Result, anyhow};
use uuid::Uuid;
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{
    Any, Doc, Map, MapRef, Out, ReadTxn, StateVector, Subscription, Transact, Update, WriteTxn,
};

use crate::EditSource;
use crate::edits::CellEdits;

const FIELDS: &str = "fields";
const ADDED: &str = "added";
const DELETED: &str = "deleted";
const COMMITTED: &str = "committed";

/// One cell's live edits.
pub struct CellOverlay {
    doc: Doc,
    fields: MapRef,
    added: MapRef,
    deleted: MapRef,
    committed: MapRef,
}

impl core::fmt::Debug for CellOverlay {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("CellOverlay")
            .field("client_id", &self.doc.client_id().get())
            .finish_non_exhaustive()
    }
}

impl Default for CellOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl CellOverlay {
    /// An empty overlay with a random client id.
    #[must_use]
    pub fn new() -> Self {
        Self::wrap(Doc::new())
    }

    /// An empty overlay with a fixed client id, for tests.
    #[must_use]
    pub fn with_client_id(client_id: u64) -> Self {
        Self::wrap(Doc::with_client_id(client_id))
    }

    /// An overlay holding `state` (a v1 update), under a client id of its own: how a peer loads
    /// a saved cell, and how a branch forks one so the two merge later.
    ///
    /// # Errors
    ///
    /// Fails when `state` is not a yrs update.
    pub fn from_state(state: &[u8]) -> Result<Self> {
        let overlay = Self::new();
        overlay.apply_remote_update(state)?;
        Ok(overlay)
    }

    /// A copy under a client id of its own, sharing this overlay's history: an agent's branch.
    #[must_use]
    pub fn fork(&self) -> Self {
        let fork = Self::new();
        // Our own full update always decodes.
        let _same_history: Result<()> = fork.apply_remote_update(&self.encode_full_update());
        fork
    }

    fn wrap(doc: Doc) -> Self {
        Self {
            fields: doc.get_or_insert_map(FIELDS),
            added: doc.get_or_insert_map(ADDED),
            deleted: doc.get_or_insert_map(DELETED),
            committed: doc.get_or_insert_map(COMMITTED),
            doc,
        }
    }

    #[must_use]
    pub fn client_id(&self) -> u64 {
        self.doc.client_id().get()
    }

    /// Overrides fields of an entity file, each given as its JSON text. A field already
    /// overridden takes the new value; the others keep theirs.
    pub fn set_fields<'a>(
        &self,
        entity: Uuid,
        fields: impl IntoIterator<Item = (&'a str, String)>,
        source: EditSource,
    ) {
        let mut transaction = self.doc.transact_mut_with(source.origin());
        for (field, json) in fields {
            self.fields
                .insert(&mut transaction, field_key(entity, field), json);
        }
    }

    /// Takes a field's override away, so the base file's value shows again.
    pub fn revert_field(&self, entity: Uuid, field: &str, source: EditSource) {
        let mut transaction = self.doc.transact_mut_with(source.origin());
        self.fields
            .remove(&mut transaction, &field_key(entity, field));
    }

    /// Makes an entity, with all its fields, in one transaction so no peer sees it half made.
    pub fn add_entity<'a>(
        &self,
        entity: Uuid,
        fields: impl IntoIterator<Item = (&'a str, String)>,
        source: EditSource,
    ) {
        let mut transaction = self.doc.transact_mut_with(source.origin());
        self.added
            .insert(&mut transaction, entity.to_string(), Any::Bool(true));
        for (field, json) in fields {
            self.fields
                .insert(&mut transaction, field_key(entity, field), json);
        }
    }

    /// Deletes an entity: a tombstone, which wins over its fields wherever they were written.
    /// The caller tombstones each child too, as a file's children are files of their own.
    pub fn delete_entity(&self, entity: Uuid, source: EditSource) {
        let mut transaction = self.doc.transact_mut_with(source.origin());
        self.deleted
            .insert(&mut transaction, entity.to_string(), Any::Bool(true));
    }

    /// Makes every one of `edits`: a player's own, made again on a fresh overlay.
    pub fn apply_edits(&self, edits: &CellEdits, source: EditSource) {
        for (entity, edit) in edits {
            let fields = edit
                .fields
                .iter()
                .map(|(field, json)| (field.as_str(), json.clone()));
            if edit.added {
                self.add_entity(*entity, fields, source);
            } else {
                self.set_fields(*entity, fields, source);
            }
            if edit.deleted {
                self.delete_entity(*entity, source);
            }
        }
    }

    /// Takes out what a checkpoint wrote to Lore, noting each value under `committed`, so later
    /// checkpoints never write it again. What was edited since `written` was read stays: only a
    /// field still holding the value written is taken.
    ///
    /// The document and its history stay, so a player holding it goes on editing; one that sees
    /// a value go and its note come keeps showing it ([`crate::edits::keep_committed`]).
    pub fn commit(&self, written: &CellEdits, source: EditSource) {
        let mut transaction = self.doc.transact_mut_with(source.origin());
        for (entity, edit) in written {
            let guid = entity.to_string();
            if edit.deleted {
                // The file is gone, and with it whatever was set on the entity.
                let gone: Vec<String> = self
                    .fields
                    .keys(&transaction)
                    .filter(|key| split_key(key).is_some_and(|(of, _)| of == *entity))
                    .map(ToString::to_string)
                    .collect();
                for key in gone {
                    self.fields.remove(&mut transaction, &key);
                }
                self.added.remove(&mut transaction, &guid);
                self.deleted.remove(&mut transaction, &guid);
                self.committed.insert(&mut transaction, guid, DELETED);
                continue;
            }
            if edit.added && self.added.remove(&mut transaction, &guid).is_some() {
                self.committed.insert(&mut transaction, guid, ADDED);
            }
            for (field, json) in &edit.fields {
                let key = field_key(*entity, field);
                if text(self.fields.get(&transaction, &key)).as_ref() == Some(json) {
                    self.fields.remove(&mut transaction, &key);
                    self.committed.insert(&mut transaction, key, json.as_str());
                }
            }
        }
    }

    /// The value a checkpoint last committed for a field.
    #[must_use]
    pub fn committed_field(&self, entity: Uuid, field: &str) -> Option<String> {
        let transaction = self.doc.transact();
        text(self.committed.get(&transaction, &field_key(entity, field)))
    }

    /// Whether a checkpoint committed the entity as added or as deleted; `None` for neither.
    #[must_use]
    pub fn committed_as(&self, entity: Uuid) -> Option<CommittedAs> {
        let transaction = self.doc.transact();
        match text(self.committed.get(&transaction, &entity.to_string()))?.as_str() {
            ADDED => Some(CommittedAs::Added),
            DELETED => Some(CommittedAs::Deleted),
            _ => None,
        }
    }

    /// Every entity with edits not yet in Lore, with what the overlay says about each. A field
    /// set on an entity whose deletion is committed is not one: a deletion wins.
    #[must_use]
    pub fn edits(&self) -> CellEdits {
        let transaction = self.doc.transact();
        let mut edits = CellEdits::new();
        for (key, value) in self.fields.iter(&transaction) {
            let (Some((entity, field)), Out::Any(Any::String(json))) = (split_key(key), value)
            else {
                continue;
            };
            edits
                .entry(entity)
                .or_default()
                .fields
                .insert(field.to_owned(), json.to_string());
        }
        for (key, _) in self.added.iter(&transaction) {
            if let Ok(entity) = key.parse() {
                edits.entry(entity).or_default().added = true;
            }
        }
        for (key, _) in self.deleted.iter(&transaction) {
            if let Ok(entity) = key.parse() {
                edits.entry(entity).or_default().deleted = true;
            }
        }
        edits.retain(|entity, edit| {
            edit.added
                || edit.deleted
                || text(self.committed.get(&transaction, &entity.to_string())).as_deref()
                    != Some(DELETED)
        });
        edits
    }

    /// Whether the overlay holds nothing that is not in Lore.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.edits().is_empty()
    }

    // --- sync -------------------------------------------------------------

    #[must_use]
    pub fn state_vector(&self) -> StateVector {
        self.doc.transact().state_vector()
    }

    /// The state vector as bytes, to hand to a checkpoint and compare later with
    /// [`Self::unchanged_since`].
    #[must_use]
    pub fn encoded_state_vector(&self) -> Vec<u8> {
        self.state_vector().encode_v1()
    }

    /// How many changes this overlay's own peer made: its clock in the state vector.
    #[must_use]
    pub fn own_clock(&self) -> u32 {
        self.own_clock_in(&self.state_vector())
    }

    /// How many of this overlay's own peer's changes `remote` has.
    #[must_use]
    pub fn own_clock_in(&self, remote: &StateVector) -> u32 {
        remote.get(&self.doc.client_id())
    }

    /// Whether `remote`, the server's state, lacks something it once had: another peer's change,
    /// which came from the server, or one of this peer's first `acknowledged`. Then the server
    /// has dropped the document since, its edits committed, and what it holds now is another.
    #[must_use]
    pub fn outlived(&self, remote: &StateVector, acknowledged: u32) -> bool {
        let own = self.doc.client_id();
        self.state_vector().iter().any(|(client, clock)| {
            let known = if *client == own { acknowledged } else { *clock };
            remote.get(client) < known
        })
    }

    /// Whether an applied update waits for changes this overlay never received. It shows in no
    /// edit until they come.
    #[must_use]
    pub fn has_missing_updates(&self) -> bool {
        self.doc.transact().has_missing_updates()
    }

    /// Forgets the updates that wait for changes never received. Returns whether there were any.
    #[must_use]
    pub fn forget_waiting_updates(&self) -> bool {
        self.doc.transact_mut().prune_pending().is_some()
    }

    /// Whether nothing was edited since the overlay's state vector was `encoded`.
    #[must_use]
    pub fn unchanged_since(&self, encoded: &[u8]) -> bool {
        StateVector::decode_v1(encoded).is_ok_and(|then| then == self.state_vector())
    }

    /// The whole overlay as one v1 update: what a new peer needs, and what is saved.
    #[must_use]
    pub fn encode_full_update(&self) -> Vec<u8> {
        self.encode_update_for(&StateVector::default())
    }

    /// Everything this overlay knows that `remote` does not, as a v1 update.
    #[must_use]
    pub fn encode_update_for(&self, remote: &StateVector) -> Vec<u8> {
        self.doc.transact().encode_state_as_update_v1(remote)
    }

    /// Applies a v1 update from a peer.
    ///
    /// # Errors
    ///
    /// Fails when the bytes are not a yrs update.
    pub fn apply_remote_update(&self, update: &[u8]) -> Result<()> {
        let decoded =
            Update::decode_v1(update).map_err(|error| anyhow!("decode update: {error}"))?;
        let mut transaction = self.doc.transact_mut_with(EditSource::Remote.origin());
        transaction
            .apply_update(decoded)
            .map_err(|error| anyhow!("apply update: {error}"))
    }

    /// Brings in every edit `other` has that this overlay lacks. `other` must share this
    /// overlay's history: a fork, or what it was forked from.
    ///
    /// # Errors
    ///
    /// Fails when `other` cannot be encoded as an update this overlay reads.
    pub fn merge_from(&self, other: &Self) -> Result<()> {
        self.apply_remote_update(&other.encode_update_for(&self.state_vector()))
    }

    /// Calls `listener` with each committed change as a v1 update, and who made it.
    ///
    /// # Errors
    ///
    /// Fails when the overlay is in a transaction, which a caller holding `&self` never is.
    pub fn observe_updates(
        &self,
        listener: impl Fn(&[u8], Option<EditSource>) + Send + Sync + 'static,
    ) -> Result<Subscription> {
        self.doc
            .observe_update_v1(move |transaction, event| {
                listener(&event.update, EditSource::from_origin(transaction.origin()));
            })
            .map_err(|error| anyhow!("observe updates: {error}"))
    }
}

/// Whether a v1 update changes nothing, as a peer's reply to a sync often does. A cell's
/// overlay is made on its first edit, and such an update is none.
#[must_use]
pub fn is_empty_update(update: &[u8]) -> bool {
    Update::decode_v1(update).is_ok_and(|decoded| decoded.is_empty())
}

/// What a checkpoint made of an entity's file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommittedAs {
    Added,
    Deleted,
}

fn text(value: Option<Out>) -> Option<String> {
    match value {
        Some(Out::Any(Any::String(text))) => Some(text.to_string()),
        _ => None,
    }
}

fn field_key(entity: Uuid, field: &str) -> String {
    format!("{entity}/{field}")
}

fn split_key(key: &str) -> Option<(Uuid, &str)> {
    let (entity, field) = key.split_once('/')?;
    Some((entity.parse().ok()?, field))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guid(number: u128) -> Uuid {
        Uuid::from_u128(number)
    }

    fn sync(from: &CellOverlay, into: &CellOverlay) {
        into.merge_from(from).expect("merge");
    }

    #[test]
    fn an_overlay_holds_only_what_changed() {
        let overlay = CellOverlay::with_client_id(1);
        assert!(overlay.is_empty(), "a new overlay changes nothing");
        overlay.set_fields(
            guid(1),
            [("translation", "[1,2,3]".to_owned())],
            EditSource::Local,
        );
        overlay.add_entity(
            guid(2),
            [("name", "\"crate\"".to_owned())],
            EditSource::Local,
        );
        overlay.delete_entity(guid(3), EditSource::Local);
        let edits = overlay.edits();
        assert_eq!(edits.len(), 3, "three entities touched");
        assert_eq!(
            edits
                .get(&guid(1))
                .and_then(|edit| edit.fields.get("translation")),
            Some(&"[1,2,3]".to_owned()),
            "a field override reads back as its JSON"
        );
        assert!(edits.get(&guid(2)).is_some_and(|edit| edit.added), "added");
        assert!(
            edits.get(&guid(3)).is_some_and(|edit| edit.deleted),
            "deleted"
        );
        overlay.revert_field(guid(1), "translation", EditSource::Local);
        assert!(
            !overlay.edits().contains_key(&guid(1)),
            "a reverted field leaves nothing behind"
        );
    }

    #[test]
    fn two_peers_first_editing_one_entity_both_keep_their_field() {
        let left = CellOverlay::with_client_id(1);
        let right = CellOverlay::with_client_id(2);
        left.set_fields(
            guid(7),
            [("translation", "[1,0,0]".to_owned())],
            EditSource::Local,
        );
        right.set_fields(
            guid(7),
            [("scale", "[2,2,2]".to_owned())],
            EditSource::Local,
        );
        sync(&left, &right);
        sync(&right, &left);
        assert_eq!(left.edits(), right.edits(), "both peers agree");
        let fields = &left.edits()[&guid(7)].fields;
        assert_eq!(fields.len(), 2, "neither peer's first edit is lost");
    }

    #[test]
    fn a_tombstone_survives_a_concurrent_edit() {
        let left = CellOverlay::with_client_id(1);
        let right = CellOverlay::with_client_id(2);
        left.delete_entity(guid(4), EditSource::Local);
        right.set_fields(
            guid(4),
            [("name", "\"lamp\"".to_owned())],
            EditSource::Local,
        );
        sync(&left, &right);
        sync(&right, &left);
        assert_eq!(left.edits(), right.edits(), "both peers agree");
        assert!(left.edits()[&guid(4)].deleted, "the delete stands");
    }

    #[test]
    fn a_fork_merges_back() {
        let main = CellOverlay::with_client_id(1);
        main.set_fields(guid(1), [("name", "\"a\"".to_owned())], EditSource::Local);
        let branch = main.fork();
        branch.set_fields(guid(2), [("name", "\"b\"".to_owned())], EditSource::Local);
        main.set_fields(guid(3), [("name", "\"c\"".to_owned())], EditSource::Local);
        sync(&branch, &main);
        assert_eq!(main.edits().len(), 3, "main has its edits and the branch's");
    }

    #[test]
    fn a_commit_takes_only_what_was_written_and_keeps_the_history() {
        let server = CellOverlay::with_client_id(1);
        for (field, json) in [("translation", "[1,0,0]"), ("scale", "[2,2,2]")] {
            server.set_fields(guid(1), [(field, json.to_owned())], EditSource::Local);
        }
        server.add_entity(guid(2), [("name", "\"a\"".to_owned())], EditSource::Local);
        server.delete_entity(guid(3), EditSource::Local);
        let player = server.fork();
        let written = server.edits();
        // Between the checkpoint's reading and its commit, the lamp moves on.
        server.set_fields(
            guid(1),
            [("translation", "[9,0,0]".to_owned())],
            EditSource::Local,
        );
        // And this player, who has not heard of the commit, renames entity 2.
        player.set_fields(guid(2), [("name", "\"b\"".to_owned())], EditSource::Local);
        server.commit(&written, EditSource::Local);
        let left = server.edits();
        assert_eq!(left.len(), 1, "only the later move is left: {left:?}");
        assert_eq!(left[&guid(1)].fields["translation"], "[9,0,0]", "the move");
        assert_eq!(
            [server.committed_as(guid(2)), server.committed_as(guid(3))],
            [Some(CommittedAs::Added), Some(CommittedAs::Deleted)],
            "both are noted"
        );
        assert_eq!(
            server.committed_field(guid(1), "scale").as_deref(),
            Some("[2,2,2]"),
            "with the value written"
        );
        sync(&player, &server);
        assert!(!server.has_missing_updates(), "the history is shared");
        assert_eq!(
            server.edits()[&guid(2)].fields["name"],
            "\"b\"",
            "an edit made without hearing of the commit survives it"
        );
        server.set_fields(guid(3), [("name", "\"c\"".to_owned())], EditSource::Local);
        assert!(
            !server.edits().contains_key(&guid(3)),
            "a committed deletion still wins"
        );
    }

    #[test]
    fn an_update_without_its_history_is_seen_to_wait() {
        let player = CellOverlay::with_client_id(1);
        player.set_fields(guid(1), [("name", "\"a\"".to_owned())], EditSource::Local);
        let before = player.state_vector();
        player.set_fields(guid(1), [("name", "\"b\"".to_owned())], EditSource::Local);
        let server = CellOverlay::with_client_id(2);
        server
            .apply_remote_update(&player.encode_update_for(&before))
            .expect("apply");
        assert!(server.has_missing_updates(), "it waits");
        assert!(server.edits().is_empty(), "it shows in no edit");
        let vector = server.state_vector();
        assert!(player.outlived(&vector, 1), "the server had the first");
        assert!(!player.outlived(&vector, 0), "it never had either");
        assert!(server.forget_waiting_updates(), "there was one");
        assert!(!server.has_missing_updates(), "nothing waits");
    }
}
