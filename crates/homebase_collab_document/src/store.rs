//! [`Store`]: the reads and writes of a scene, shared by [`crate::SceneDoc`] and
//! [`crate::History`]. A local write first notes what it overwrites, for undo.

use alloc::sync::Arc;
use std::collections::HashMap;

use yrs::{Any, Doc, Map, MapPrelim, MapRef, Out, Transact, TransactionMut};

use crate::doc::{EditSource, Patch};
use crate::history::{Before, Entry, Journal, Place};
use crate::schema;

/// A handle on one scene's document; clones share it.
#[derive(Clone)]
pub struct Store {
    pub doc: Doc,
    pub entities: MapRef,
    pub journal: Arc<Journal>,
}

impl Store {
    /// Creates an entity with all its components in one transaction, so peers never see it
    /// half made.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the transaction is the atomic edit scope; all writes must share it"
    )]
    pub fn insert_entity(
        &self,
        id: &str,
        components: impl IntoIterator<Item = (String, Patch)>,
        source: EditSource,
    ) {
        let components: Vec<(String, Patch)> = components.into_iter().collect();
        let undo = self.noting(source).then(|| {
            if !self.contains(id) {
                return vec![Entry::new(entity_place(id), Before::Absent)];
            }
            components
                .iter()
                .flat_map(|(type_path, fields)| self.befores(id, type_path, fields.keys()))
                .collect()
        });
        {
            let mut transaction = self.doc.transact_mut_with(source.origin());
            let entity = get_or_insert_map(&mut transaction, &self.entities, id);
            let all = get_or_insert_map(&mut transaction, &entity, schema::COMPONENTS);
            for (type_path, fields) in components {
                let patch = get_or_insert_map(&mut transaction, &all, &type_path);
                for (field, value) in fields {
                    patch.insert(&mut transaction, field, value);
                }
            }
        }
        self.note(undo);
    }

    /// Removes an entity and everything under it.
    pub fn remove_entity(&self, id: &str, source: EditSource) {
        let undo = self.noting(source).then(|| {
            if self.contains(id) {
                vec![Entry::new(
                    entity_place(id),
                    Before::Entity(self.components(id)),
                )]
            } else {
                Vec::new()
            }
        });
        {
            let mut transaction = self.doc.transact_mut_with(source.origin());
            self.entities.remove(&mut transaction, id);
        }
        self.note(undo);
    }

    /// Writes some fields of one component. Does nothing when the entity is gone: a peer
    /// deleted it, and an edit must not bring it back.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the transaction is the atomic edit scope; all writes must share it"
    )]
    pub fn set_fields(
        &self,
        id: &str,
        type_path: &str,
        fields: impl IntoIterator<Item = (String, Any)>,
        source: EditSource,
    ) {
        if !self.contains(id) {
            return;
        }
        let fields: Vec<(String, Any)> = fields.into_iter().collect();
        let undo = self
            .noting(source)
            .then(|| self.befores(id, type_path, fields.iter().map(|(field, _)| field)));
        {
            let mut transaction = self.doc.transact_mut_with(source.origin());
            let Some(Out::YMap(entity)) = self.entities.get(&transaction, id) else {
                return;
            };
            let all = get_or_insert_map(&mut transaction, &entity, schema::COMPONENTS);
            let patch = get_or_insert_map(&mut transaction, &all, type_path);
            for (field, value) in fields {
                patch.insert(&mut transaction, field, value);
            }
        }
        self.note(undo);
    }

    /// Removes some fields of one component, as undoing their first write does.
    pub fn remove_fields(&self, id: &str, type_path: &str, fields: &[String], source: EditSource) {
        let Some(patch) = self.component(id, type_path) else {
            return;
        };
        let undo = self.noting(source).then(|| {
            fields
                .iter()
                .filter_map(|field| {
                    let value = patch.get(field)?;
                    Some(Entry::new(
                        field_place(id, type_path, field),
                        Before::Field(value.clone()),
                    ))
                })
                .collect()
        });
        {
            let mut transaction = self.doc.transact_mut_with(source.origin());
            let Some(Out::YMap(patch)) = self.patch_map(&transaction, id, type_path) else {
                return;
            };
            for field in fields {
                patch.remove(&mut transaction, field);
            }
        }
        self.note(undo);
    }

    /// Removes a whole component from an entity.
    pub fn remove_component(&self, id: &str, type_path: &str, source: EditSource) {
        let Some(patch) = self.component(id, type_path) else {
            return;
        };
        let undo = self.noting(source).then(|| {
            vec![Entry::new(
                component_place(id, type_path),
                Before::Component(patch),
            )]
        });
        {
            let mut transaction = self.doc.transact_mut_with(source.origin());
            let Some(Out::YMap(entity)) = self.entities.get(&transaction, id) else {
                return;
            };
            let Some(Out::YMap(all)) = entity.get(&transaction, schema::COMPONENTS) else {
                return;
            };
            all.remove(&mut transaction, type_path);
        }
        self.note(undo);
    }

    /// Puts back what a place held, as an edit of this peer's.
    pub fn restore(&self, entry: &Entry) {
        let local = EditSource::Local;
        match (entry.place.as_slice(), &entry.before) {
            ([id], Before::Absent) => self.remove_entity(id, local),
            ([id], Before::Entity(components)) => {
                self.insert_entity(id, components.clone(), local);
            }
            ([id, _, type_path], Before::Absent) => self.remove_component(id, type_path, local),
            ([id, _, type_path], Before::Component(patch)) => {
                self.set_fields(id, type_path, patch.clone(), local);
            }
            ([id, _, type_path, field], Before::Absent) => {
                self.remove_fields(id, type_path, &[field.to_string()], local);
            }
            ([id, _, type_path, field], Before::Field(value)) => {
                self.set_fields(id, type_path, [(field.to_string(), value.clone())], local);
            }
            _ => {}
        }
    }

    /// What a place holds now, in the terms an entry keeps.
    pub fn read(&self, place: &[Arc<str>]) -> Before {
        match place {
            [id] if self.contains(id) => Before::Entity(self.components(id)),
            [id, _, type_path] => self
                .component(id, type_path)
                .map_or(Before::Absent, Before::Component),
            [id, _, type_path, field] => self
                .component(id, type_path)
                .and_then(|patch| patch.get(field.as_ref()).cloned())
                .map_or(Before::Absent, Before::Field),
            _ => Before::Absent,
        }
    }

    pub fn contains(&self, id: &str) -> bool {
        self.entities.contains_key(&self.doc.transact(), id)
    }

    pub fn component(&self, id: &str, type_path: &str) -> Option<Patch> {
        self.components(id).remove(type_path)
    }

    /// Every component of an entity, by type path. Empty when the entity is gone.
    pub fn components(&self, id: &str) -> HashMap<String, Patch> {
        let transaction = self.doc.transact();
        let Some(Out::YMap(entity)) = self.entities.get(&transaction, id) else {
            return HashMap::new();
        };
        let Some(Out::YMap(all)) = entity.get(&transaction, schema::COMPONENTS) else {
            return HashMap::new();
        };
        all.iter(&transaction)
            .filter_map(|(type_path, patch)| {
                let Out::YMap(patch) = patch else {
                    return None;
                };
                let fields = patch
                    .iter(&transaction)
                    .filter_map(|(field, value)| match value {
                        Out::Any(any) => Some((field.to_owned(), any)),
                        _ => None,
                    })
                    .collect();
                Some((type_path.to_owned(), fields))
            })
            .collect()
    }

    fn patch_map(&self, transaction: &impl yrs::ReadTxn, id: &str, type_path: &str) -> Option<Out> {
        let Some(Out::YMap(entity)) = self.entities.get(transaction, id) else {
            return None;
        };
        let Some(Out::YMap(all)) = entity.get(transaction, schema::COMPONENTS) else {
            return None;
        };
        all.get(transaction, type_path)
    }

    /// What writing `fields` of a component would overwrite.
    fn befores<'a>(
        &self,
        id: &str,
        type_path: &str,
        fields: impl Iterator<Item = &'a String>,
    ) -> Vec<Entry> {
        let Some(patch) = self.component(id, type_path) else {
            return vec![Entry::new(component_place(id, type_path), Before::Absent)];
        };
        fields
            .map(|field| {
                let before = patch
                    .get(field)
                    .cloned()
                    .map_or(Before::Absent, Before::Field);
                Entry::new(field_place(id, type_path, field), before)
            })
            .collect()
    }

    /// Whether a write from `source` is noted for undo: this peer's, with a history.
    fn noting(&self, source: EditSource) -> bool {
        source == EditSource::Local && self.journal.is_on()
    }

    fn note(&self, undo: Option<Vec<Entry>>) {
        if let Some(entries) = undo {
            self.journal.note(entries);
        }
    }
}

pub fn entity_place(id: &str) -> Place {
    vec![id.into()]
}

pub fn component_place(id: &str, type_path: &str) -> Place {
    vec![id.into(), schema::COMPONENTS.into(), type_path.into()]
}

pub fn field_place(id: &str, type_path: &str, field: &str) -> Place {
    vec![
        id.into(),
        schema::COMPONENTS.into(),
        type_path.into(),
        field.into(),
    ]
}

/// The map at `key` under `parent`, made empty if absent.
fn get_or_insert_map(transaction: &mut TransactionMut<'_>, parent: &MapRef, key: &str) -> MapRef {
    if let Some(Out::YMap(existing)) = parent.get(&*transaction, key) {
        existing
    } else {
        parent.insert(transaction, key.to_owned(), MapPrelim::default())
    }
}
