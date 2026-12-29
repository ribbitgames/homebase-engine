//! [`SceneDoc`]: a typed facade over a yrs [`Doc`].
//!
//! Every write goes through this API, so the layout in [`crate::schema`] stays in one place, and
//! every write is tagged with an [`EditSource`], so an observer can tell an edit made here from
//! one received from a peer and never sends a peer's edit back to it.

use alloc::sync::Arc;
use std::collections::HashMap;

use anyhow::{Result, anyhow};
use yrs::updates::decoder::Decode;
use yrs::{
    Any, DeepObservable, Doc, Map, MapRef, Origin, ReadTxn, StateVector, Subscription, Transact,
    Update,
};

use crate::history::{History, Journal};
use crate::id::{CrdtEntityId, IdGenerator};
use crate::schema;
use crate::store::Store;

/// Who made an edit. Carried as the yrs transaction's origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditSource {
    /// Made on this peer.
    Local,
    /// Received from another peer.
    Remote,
}

impl EditSource {
    const LOCAL: u64 = 1;
    const REMOTE: u64 = 2;

    pub fn origin(self) -> Origin {
        Origin::from(match self {
            Self::Local => Self::LOCAL,
            Self::Remote => Self::REMOTE,
        })
    }

    /// The source of a transaction, if it is one of ours.
    #[must_use]
    pub fn from_origin(origin: Option<&Origin>) -> Option<Self> {
        let bytes = origin?.as_ref();
        match u64::from_be_bytes(bytes.try_into().ok()?) {
            Self::LOCAL => Some(Self::Local),
            Self::REMOTE => Some(Self::Remote),
            _ => None,
        }
    }
}

/// One component's patch: field name to value.
pub type Patch = HashMap<String, Any>;

/// A collaborative scene document.
pub struct SceneDoc {
    doc: Doc,
    entities: MapRef,
    id_generator: IdGenerator,
    store: Store,
    /// Feeds the journal; kept for as long as the scene.
    _journal: Subscription,
}

impl core::fmt::Debug for SceneDoc {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("SceneDoc")
            .field("client_id", &self.client_id())
            .finish_non_exhaustive()
    }
}

impl SceneDoc {
    /// An empty document with a random client id.
    #[must_use]
    pub fn new() -> Self {
        Self::wrap(Doc::new())
    }

    /// An empty document with a fixed client id, for tests.
    #[must_use]
    pub fn with_client_id(client_id: u64) -> Self {
        Self::wrap(Doc::with_client_id(client_id))
    }

    /// A document holding `state` (a v1 update, such as [`Self::encode_full_update`] made),
    /// under a client id of its own. This is how a peer loads a saved scene, and how a branch
    /// forks one: the copy shares the original's history, so the two merge later.
    ///
    /// # Errors
    ///
    /// Fails when `state` is not a yrs update.
    pub fn from_state(state: &[u8]) -> Result<Self> {
        let scene = Self::new();
        scene.apply_remote_update(state)?;
        Ok(scene)
    }

    fn wrap(doc: Doc) -> Self {
        let entities = doc.get_or_insert_map(schema::ENTITIES);
        let id_generator = IdGenerator::new(doc.client_id().get());
        let journal = Arc::new(Journal::default());
        let watch = {
            let journal = journal.clone();
            entities.observe_deep(move |transaction, events| journal.observe(transaction, events))
        };
        let store = Store {
            doc: doc.clone(),
            entities: entities.clone(),
            journal,
        };
        Self {
            doc,
            entities,
            id_generator,
            store,
            _journal: watch,
        }
    }

    #[must_use]
    pub fn client_id(&self) -> u64 {
        self.doc.client_id().get()
    }

    /// A fresh id, unique across peers without asking any of them.
    pub fn mint_id(&self) -> CrdtEntityId {
        self.id_generator.mint()
    }

    /// Creates an entity with all its components in one transaction, so peers never see it
    /// half made. Creating it whole also matters for merging: two peers that each create the
    /// same nested map keep only one of them.
    pub fn insert_entity(
        &self,
        id: &CrdtEntityId,
        components: impl IntoIterator<Item = (String, Patch)>,
        source: EditSource,
    ) {
        self.store.insert_entity(id.as_str(), components, source);
    }

    /// Removes an entity and everything under it.
    pub fn remove_entity(&self, id: &CrdtEntityId, source: EditSource) {
        self.store.remove_entity(id.as_str(), source);
    }

    /// Writes some fields of one component. Fields not named keep their value, as a patch
    /// should. Does nothing when the entity is gone: a peer deleted it, and an edit must not
    /// bring it back.
    pub fn set_fields(
        &self,
        id: &CrdtEntityId,
        type_path: &str,
        fields: impl IntoIterator<Item = (String, Any)>,
        source: EditSource,
    ) {
        self.store
            .set_fields(id.as_str(), type_path, fields, source);
    }

    /// Removes a whole component from an entity.
    pub fn remove_component(&self, id: &CrdtEntityId, type_path: &str, source: EditSource) {
        self.store.remove_component(id.as_str(), type_path, source);
    }

    /// Every entity id, sorted so every peer lists them in the same order.
    #[must_use]
    pub fn entity_ids(&self) -> Vec<CrdtEntityId> {
        let transaction = self.doc.transact();
        let mut ids: Vec<CrdtEntityId> = self
            .entities
            .keys(&transaction)
            .map(CrdtEntityId::from)
            .collect();
        ids.sort();
        ids
    }

    #[must_use]
    pub fn contains(&self, id: &CrdtEntityId) -> bool {
        self.store.contains(id.as_str())
    }

    /// One component's patch, if the entity has it.
    #[must_use]
    pub fn component(&self, id: &CrdtEntityId, type_path: &str) -> Option<Patch> {
        self.store.component(id.as_str(), type_path)
    }

    /// Every component of an entity, by type path. Empty when the entity is gone.
    #[must_use]
    pub fn components(&self, id: &CrdtEntityId) -> HashMap<String, Patch> {
        self.store.components(id.as_str())
    }

    // --- sync -------------------------------------------------------------

    /// What this document already knows.
    #[must_use]
    pub fn state_vector(&self) -> StateVector {
        self.doc.transact().state_vector()
    }

    /// The whole document as one v1 update: what a new peer needs, and what is saved.
    #[must_use]
    pub fn encode_full_update(&self) -> Vec<u8> {
        self.encode_update_for(&StateVector::default())
    }

    /// Everything this document knows that `remote` does not, as a v1 update.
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

    /// Brings in every edit `other` has that this document lacks. `other` must share this
    /// document's history (a fork, or the original it was forked from).
    ///
    /// # Errors
    ///
    /// Fails when `other` cannot be encoded as an update this document reads.
    pub fn merge_from(&self, other: &Self) -> Result<()> {
        self.apply_remote_update(&other.encode_update_for(&self.state_vector()))
    }

    /// This peer's undo history, from now on: undo and redo of its own edits, never a peer's
    /// (see [`History`]). `now` is a clock in milliseconds. Undo and redo are edits of this peer,
    /// so [`Self::observe_updates`] reports them as [`EditSource::Local`]. A later call starts
    /// the history over.
    pub fn history(&self, now: impl Fn() -> u64 + Send + Sync + 'static) -> History {
        History::new(self.store.clone(), Arc::new(now))
    }

    /// Calls `listener` with each committed change as a v1 update, and who made it. The
    /// returned subscription stops the calls when dropped.
    ///
    /// # Errors
    ///
    /// Fails when the document is in a transaction, which a caller holding `&self` never is.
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

impl Default for SceneDoc {
    fn default() -> Self {
        Self::new()
    }
}
