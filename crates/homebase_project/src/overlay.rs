//! Live edits over a cell's entities, as `homebase_collab`'s cell overlays hold them.
//!
//! The player lays them over a cell it read ([`edited_scene`]), and a checkpoint writes them into
//! the entity files ([`checkpoint_entity`]). See docs/architecture/game-pipeline/live-editing.md.
//!
//! An edit names fields of [`EntityFile`] by their JSON names, each with its value as JSON text,
//! so an override reads exactly as the file would: `"translation"` → `[1.0, 2.0, 3.0]`.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::files::EntityFile;
use crate::scene_entities::{SceneEntities, SceneEntity, SceneProblem, entity_file};

/// What a live edit says about one entity.
#[derive(Debug, Clone, Copy)]
pub struct EntityEdit<'a> {
    /// Made since the checkpoint: no file lies under it.
    pub added: bool,
    /// Deleted, with its file; this wins over any field.
    pub deleted: bool,
    /// Fields of its file that changed, by JSON name, each as JSON text.
    pub fields: &'a BTreeMap<String, String>,
}

/// What a checkpoint does to one entity's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EntityFileChange {
    /// Write these bytes to it.
    Write(Vec<u8>),
    /// Remove it.
    Delete,
}

/// Sets one field of an entity file from its JSON text; `null` clears an optional field.
///
/// # Errors
///
/// The field is not one of [`EntityFile`]'s, or the text is not a value of its type.
pub fn apply_field(file: &mut EntityFile, field: &str, json: &str) -> Result<(), String> {
    fn set<T: DeserializeOwned>(slot: &mut T, json: &str) -> Result<(), String> {
        *slot = serde_json::from_str(json).map_err(|error| error.to_string())?;
        Ok(())
    }
    match field {
        "name" => set(&mut file.name, json),
        "parent" => set(&mut file.parent, json),
        "scene" => set(&mut file.scene, json),
        "translation" => set(&mut file.translation, json),
        "rotation" => set(&mut file.rotation, json),
        "scale" => set(&mut file.scale, json),
        "mesh" => set(&mut file.mesh, json),
        "light" => set(&mut file.light, json),
        "camera" => set(&mut file.camera, json),
        "irradiance_volume" => set(&mut file.irradiance_volume, json),
        "reflection_probe" => set(&mut file.reflection_probe, json),
        "character" => set(&mut file.character, json),
        "path" => set(&mut file.path, json),
        "overrides" => set(&mut file.overrides, json),
        other => Err(format!("an entity has no field {other}")),
    }
}

/// Whether every field would read into an entity file: what an edit from outside, an agent's,
/// must pass before it goes into an overlay the checkpoint commits.
///
/// # Errors
///
/// The first field that is not one of [`EntityFile`]'s, or whose text is not a value of its type.
pub fn check_fields<'a>(
    fields: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Result<(), String> {
    let mut file = empty_entity();
    for (field, json) in fields {
        apply_field(&mut file, field, json).map_err(|why| format!("{field}: {why}"))?;
    }
    Ok(())
}

/// A cell's entities with its live edits laid over them.
///
/// Fields are overridden, entities added, and deleted ones gone with every entity under them. The
/// edits touch only the entities they name; the rest are the cell's, cloned. A field that does
/// not read is a problem, and left as it was.
#[must_use]
pub fn edited_scene<'a>(
    base: &SceneEntities,
    scene: &str,
    edits: impl IntoIterator<Item = (Uuid, EntityEdit<'a>)>,
) -> SceneEntities {
    let folder = Path::new("scenes").join(scene);
    let mut files: BTreeMap<Uuid, (String, EntityFile)> = base
        .entities
        .iter()
        .map(|(guid, entity)| (*guid, (entity.path.clone(), entity.file.clone())))
        .collect();
    let mut deleted = BTreeSet::new();
    let mut problems = Vec::new();
    for (guid, edit) in edits {
        if edit.deleted {
            deleted.insert(guid);
            continue;
        }
        if let Some((_, file)) = files.get_mut(&guid) {
            apply_fields(file, guid, edit.fields, &mut problems);
        } else if edit.added {
            let path = slashed(&entity_file(&folder, guid));
            let mut file = empty_entity();
            apply_fields(&mut file, guid, edit.fields, &mut problems);
            files.insert(guid, (path, file));
        }
        // Otherwise the edit names an entity this cell does not hold, as when an older base is
        // still loaded; the checkpoint writes it all the same.
    }
    let gone = with_descendants(base, &files, &deleted);
    let mut scene = SceneEntities::from_files(
        files
            .into_iter()
            .filter(|(guid, _)| !gone.contains(guid))
            .map(|(_, (path, file))| (path, Ok::<_, String>(file))),
    );
    scene.problems.extend(problems);
    scene
}

fn apply_fields(
    file: &mut EntityFile,
    guid: Uuid,
    fields: &BTreeMap<String, String>,
    problems: &mut Vec<SceneProblem>,
) {
    for (field, json) in fields {
        if let Err(why) = apply_field(file, field, json) {
            problems.push(SceneProblem::Unreadable(
                format!("live edit of {guid}"),
                format!("{field}: {why}"),
            ));
        }
    }
}

/// The deleted entities and every entity under them, by the parents their files name now.
fn with_descendants(
    base: &SceneEntities,
    files: &BTreeMap<Uuid, (String, EntityFile)>,
    deleted: &BTreeSet<Uuid>,
) -> BTreeSet<Uuid> {
    let mut children: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
    for (guid, (_, file)) in files {
        if let Some(parent) = file.parent {
            children.entry(parent).or_default().push(*guid);
        }
    }
    let mut gone = BTreeSet::new();
    let mut stack: Vec<Uuid> = deleted.iter().copied().collect();
    while let Some(guid) = stack.pop() {
        if !gone.insert(guid) {
            continue;
        }
        stack.extend(children.get(&guid).into_iter().flatten().copied());
        if let Some(SceneEntity { children, .. }) = base.entities.get(&guid) {
            stack.extend(children.iter().copied());
        }
    }
    gone
}

/// What a checkpoint writes for one edited entity.
///
/// `base` is its file as it is in the checkout, `None` if it has none. Fields the edit leaves
/// alone keep their text, unknown ones included; keys come out sorted with two-space indents, as
/// the importer writes them.
///
/// # Errors
///
/// The file is not a JSON object, a field's text is not JSON, or the result is no entity file:
/// the checkpoint must never commit a file the player cannot read.
pub fn checkpoint_entity(
    base: Option<&[u8]>,
    edit: EntityEdit<'_>,
) -> Result<EntityFileChange, String> {
    if edit.deleted {
        return Ok(EntityFileChange::Delete);
    }
    let mut object: Map<String, Value> = match base {
        Some(bytes) => serde_json::from_slice(bytes).map_err(|error| error.to_string())?,
        None => Map::new(),
    };
    for (field, json) in edit.fields {
        let value: Value =
            serde_json::from_str(json).map_err(|error| format!("{field}: {error}"))?;
        if value.is_null() {
            object.remove(field);
        } else {
            object.insert(field.clone(), value);
        }
    }
    let value = Value::Object(object);
    serde_json::from_value::<EntityFile>(value.clone())
        .map_err(|error| format!("the edited file does not read: {error}"))?;
    let mut bytes = serde_json::to_vec_pretty(&value).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    Ok(EntityFileChange::Write(bytes))
}

/// The cell of `scene` whose overlay holds edits of `entity`, and the entity's name, read from
/// a checkout at `project`.
///
/// The cell is the one its tree's top entity stands in, as [`crate::Partition`] puts it. Only the
/// scene's settings and the files from the entity up to its tree's top are read, never the whole
/// scene, so it costs the same in a world of millions of entities.
///
/// # Errors
///
/// The entity has no file in the checkout, or a file on the way up does not read.
pub fn cell_of_entity(
    project: &Path,
    scene: &str,
    entity: Uuid,
) -> Result<(crate::CellCoord, String), String> {
    let scenes = project.join("scenes");
    let settings = scenes.join(format!("{scene}.scene.json"));
    let cell_metres = if settings.is_file() {
        let json = std::fs::read(&settings).map_err(|error| error.to_string())?;
        serde_json::from_slice::<crate::SceneFile>(&json)
            .map_err(|error| format!("{}: {error}", settings.display()))?
            .cell_metres
    } else {
        None
    };
    let folder = scenes.join(scene);
    let read = |guid: Uuid| -> Result<Option<EntityFile>, String> {
        let path = entity_file(&folder, guid);
        if !path.is_file() {
            return Ok(None);
        }
        let json = std::fs::read(&path).map_err(|error| error.to_string())?;
        serde_json::from_slice(&json)
            .map(Some)
            .map_err(|error| format!("{}: {error}", path.display()))
    };
    let first = read(entity)?.ok_or_else(|| format!("{scene} has no entity {entity}"))?;
    let name = first.name.clone();
    let mut top = first;
    let mut seen = BTreeSet::from([entity]);
    // An entity whose parent has no file stands at the top of the scene, as when it is read whole.
    while let Some(parent) = top.parent {
        if !seen.insert(parent) {
            return Err(format!("{entity}'s parents lead back to themselves"));
        }
        match read(parent)? {
            Some(file) => top = file,
            None => break,
        }
    }
    Ok((crate::world::cell_of(top.translation, cell_metres), name))
}

/// An entity file with nothing set, as `{}` reads.
const fn empty_entity() -> EntityFile {
    EntityFile {
        name: String::new(),
        parent: None,
        scene: None,
        translation: [0.0; 3],
        rotation: None,
        scale: None,
        mesh: None,
        light: None,
        camera: None,
        irradiance_volume: None,
        reflection_probe: None,
        character: None,
        path: None,
        overrides: BTreeMap::new(),
    }
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guid(number: u128) -> Uuid {
        Uuid::from_u128(number)
    }

    fn base() -> SceneEntities {
        let file = |name: &str, parent: Option<Uuid>| EntityFile {
            name: name.to_owned(),
            parent,
            ..empty_entity()
        };
        let folder = Path::new("scenes").join("s");
        SceneEntities::from_files(
            [
                (guid(1), file("table", None)),
                (guid(2), file("cup", Some(guid(1)))),
                (guid(3), file("lamp", None)),
            ]
            .map(|(guid, file)| (slashed(&entity_file(&folder, guid)), Ok::<_, String>(file))),
        )
    }

    fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(field, json)| ((*field).to_owned(), (*json).to_owned()))
            .collect()
    }

    #[test]
    fn edits_lay_over_the_cell() {
        let moved = fields(&[("translation", "[1.0, 2.0, 3.0]")]);
        let made = fields(&[
            ("name", "\"chair\""),
            ("parent", &format!("\"{}\"", guid(3))),
        ]);
        let none = BTreeMap::new();
        let edited = edited_scene(
            &base(),
            "s",
            [
                (
                    guid(3),
                    EntityEdit {
                        added: false,
                        deleted: false,
                        fields: &moved,
                    },
                ),
                (
                    guid(9),
                    EntityEdit {
                        added: true,
                        deleted: false,
                        fields: &made,
                    },
                ),
                (
                    guid(1),
                    EntityEdit {
                        added: false,
                        deleted: true,
                        fields: &none,
                    },
                ),
            ],
        );
        assert!(edited.problems.is_empty(), "{:?}", edited.problems);
        assert!(
            !edited.entities.contains_key(&guid(1)) && !edited.entities.contains_key(&guid(2)),
            "the deleted table takes its cup with it"
        );
        assert_eq!(
            edited.entities[&guid(3)].file.translation,
            [1.0, 2.0, 3.0],
            "the lamp moved"
        );
        assert_eq!(
            edited.entities[&guid(3)].children,
            vec![guid(9)],
            "the new chair hangs under the lamp"
        );
    }

    #[test]
    fn a_checkpoint_keeps_what_the_edit_leaves_alone() {
        let base = br#"{"name": "lamp", "future_field": 7, "translation": [0, 0, 0]}"#;
        let moved = fields(&[("translation", "[1.5, 0.0, 0.0]"), ("rotation", "null")]);
        let change = checkpoint_entity(
            Some(base),
            EntityEdit {
                added: false,
                deleted: false,
                fields: &moved,
            },
        )
        .expect("checkpoint");
        let EntityFileChange::Write(bytes) = change else {
            panic!("an edit writes the file");
        };
        let text = String::from_utf8(bytes).expect("utf-8");
        assert_eq!(
            text,
            "{\n  \"future_field\": 7,\n  \"name\": \"lamp\",\n  \"translation\": [\n    1.5,\n    0.0,\n    0.0\n  ]\n}\n",
            "sorted keys, two-space indents, the unknown field kept"
        );
    }

    #[test]
    fn an_entity_is_edited_in_the_cell_its_tree_stands_in() {
        let project = std::env::temp_dir().join(format!("homebase-cell-of-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&project));
        let folder = project.join("scenes").join("town");
        let write = |path: std::path::PathBuf, json: String| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, json).unwrap();
        };
        write(
            project.join("scenes").join("town.scene.json"),
            r#"{"cell_metres": 10}"#.to_owned(),
        );
        write(
            entity_file(&folder, guid(1)),
            r#"{"name": "house", "translation": [25, 0, -3]}"#.to_owned(),
        );
        write(
            entity_file(&folder, guid(2)),
            format!(
                r#"{{"name": "door", "parent": "{}", "translation": [-30, 0, 0]}}"#,
                guid(1)
            ),
        );
        assert_eq!(
            cell_of_entity(&project, "town", guid(2)),
            Ok(([2, -1], "door".to_owned())),
            "the house's cell, wherever the door is"
        );
        assert!(
            cell_of_entity(&project, "town", guid(3)).is_err(),
            "no file"
        );
        drop(std::fs::remove_dir_all(&project));
    }
    #[test]
    fn a_checkpoint_refuses_a_file_the_player_cannot_read() {
        let bad = fields(&[("translation", "\"north\"")]);
        let edit = EntityEdit {
            added: true,
            deleted: false,
            fields: &bad,
        };
        assert!(checkpoint_entity(None, edit).is_err(), "refused");
    }
}
