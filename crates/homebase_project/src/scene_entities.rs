//! The entities of a scene as they lie on disk: one file per entity, named by its GUID.
//!
//! As Unreal's one file per actor, `scenes/<scene>/<ab>/<guid>.entity.json`, where `ab` is the
//! GUID's first two digits, holds the entity's name and its parent's GUID; the hierarchy is in
//! the files, never in the folders. Renaming or moving an entity edits that one file, and every
//! reference, which names the GUID, still holds.
//!
//! Nobody reads the folders by hand: this reads them back into a tree, for the player and for
//! the `scene` tool that names GUIDs for people and agents.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;
use core::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use uuid::Uuid;

use crate::files::EntityFile;

/// The file name every entity file ends with.
pub const ENTITY_SUFFIX: &str = ".entity.json";

/// Where an entity's file goes in its scene's folder: `<ab>/<guid>.entity.json`.
#[must_use]
pub fn entity_file(scene_folder: &Path, guid: Uuid) -> PathBuf {
    let text = guid.hyphenated().to_string();
    scene_folder
        .join(text.get(..2).unwrap_or_default())
        .join(text + ENTITY_SUFFIX)
}

/// One entity of a scene.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneEntity {
    /// Its GUID, which names its file.
    pub guid: Uuid,
    /// What its file says.
    pub file: EntityFile,
    /// The file it was read from.
    pub path: String,
    /// Its children, ordered by name, then GUID.
    pub children: Vec<Uuid>,
}

/// Something wrong with a scene's files; the rest of the scene still reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SceneProblem {
    /// A file whose name is no GUID, or that is not valid JSON.
    Unreadable(String, String),
    /// An entity whose parent has no file; it is placed at the top of the scene.
    MissingParent(Uuid, Uuid),
    /// Entities whose parents lead back to themselves; none of them is placed.
    Cycle(Vec<Uuid>),
}

impl fmt::Display for SceneProblem {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(path, why) => write!(formatter, "{path}: {why}"),
            Self::MissingParent(guid, parent) => write!(
                formatter,
                "{guid} names the parent {parent}, which has no file; placed at the top"
            ),
            Self::Cycle(guids) => {
                write!(
                    formatter,
                    "these entities are their own ancestors, left out:"
                )?;
                for guid in guids {
                    write!(formatter, " {guid}")?;
                }
                Ok(())
            }
        }
    }
}

/// Every entity of a scene, by GUID, with the hierarchy their files describe.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct SceneEntities {
    /// Every entity read, by GUID.
    pub entities: BTreeMap<Uuid, SceneEntity>,
    /// The entities at the top of the scene, ordered as children are.
    pub roots: Vec<Uuid>,
    /// What could not be read or placed.
    pub problems: Vec<SceneProblem>,
}

impl SceneEntities {
    /// Reads every `<ab>/<guid>.entity.json` under a scene's folder. A scene with no folder has
    /// no entities.
    ///
    /// # Errors
    ///
    /// Only if a folder that exists cannot be listed; a bad file is a [`SceneProblem`].
    pub fn read(scene_folder: &Path) -> io::Result<Self> {
        let files = entity_files(scene_folder)?
            .into_iter()
            .map(|path| {
                let read = fs::read(&path);
                (path.display().to_string(), read)
            })
            .collect::<Vec<_>>();
        Ok(Self::from_json(files))
    }

    /// A scene from its entity files' JSON, each with the path it came from, whose name gives
    /// the GUID. A file whose name is no GUID, that could not be read, or that is not an
    /// entity's JSON is a problem; the rest of the scene still reads.
    #[must_use]
    pub fn from_json<B: AsRef<[u8]>, E: fmt::Display>(
        files: impl IntoIterator<Item = (String, Result<B, E>)>,
    ) -> Self {
        Self::from_files(files.into_iter().map(|(path, bytes)| {
            let file = bytes.map_err(|error| error.to_string()).and_then(|bytes| {
                serde_json::from_slice(bytes.as_ref()).map_err(|error| error.to_string())
            });
            (path, file)
        }))
    }

    /// A scene from its entity files already read, each with the path it came from, whose name
    /// gives the GUID. A file whose name is no GUID, or that could not be read, is a problem.
    #[must_use]
    pub fn from_files<E: fmt::Display>(
        files: impl IntoIterator<Item = (String, Result<EntityFile, E>)>,
    ) -> Self {
        let mut scene = Self::default();
        for (path, file) in files {
            let read = file
                .map_err(|error| error.to_string())
                .and_then(|file| Ok((guid_of(&path)?, file)));
            match read {
                Ok((guid, file)) => {
                    scene.entities.insert(
                        guid,
                        SceneEntity {
                            guid,
                            file,
                            path,
                            children: Vec::new(),
                        },
                    );
                }
                Err(why) => scene.problems.push(SceneProblem::Unreadable(path, why)),
            }
        }
        scene.link();
        scene
    }

    /// Gives every entity its children and finds the roots; parents that are missing or that
    /// lead round in a circle become problems.
    fn link(&mut self) {
        let mut children: BTreeMap<Uuid, Vec<Uuid>> = BTreeMap::new();
        let mut roots = Vec::new();
        for entity in self.entities.values() {
            match entity.file.parent {
                Some(parent) if self.entities.contains_key(&parent) => {
                    children.entry(parent).or_default().push(entity.guid);
                }
                Some(parent) => {
                    self.problems
                        .push(SceneProblem::MissingParent(entity.guid, parent));
                    roots.push(entity.guid);
                }
                None => roots.push(entity.guid),
            }
        }
        for (parent, mut guids) in children {
            self.order(&mut guids);
            if let Some(entity) = self.entities.get_mut(&parent) {
                entity.children = guids;
            }
        }
        self.order(&mut roots);
        self.roots = roots;
        // Every parent is one file, so what the roots reach is a tree; the rest goes round.
        let reached: BTreeSet<Uuid> = self.walk().iter().map(|(_, entity)| entity.guid).collect();
        if reached.len() < self.entities.len() {
            let cycle = self
                .entities
                .keys()
                .filter(|guid| !reached.contains(guid))
                .copied()
                .collect();
            self.problems.push(SceneProblem::Cycle(cycle));
        }
    }

    fn order(&self, guids: &mut [Uuid]) {
        guids.sort_by(|left, right| {
            let name = |guid: &Uuid| self.entities.get(guid).map(|entity| &entity.file.name);
            name(left).cmp(&name(right)).then(left.cmp(right))
        });
    }

    /// The entity's names from the top of the scene down, joined by `/`: what a person calls
    /// it. Not unique, and it changes on a rename; never store it, store the GUID.
    #[must_use]
    pub fn readable_path(&self, guid: Uuid) -> Option<String> {
        let mut names = Vec::new();
        let mut next = Some(guid);
        while let Some(guid) = next {
            let entity = self.entities.get(&guid)?;
            if names.len() > self.entities.len() {
                return None;
            }
            names.push(entity.file.name.as_str());
            next = entity
                .file
                .parent
                .filter(|parent| self.entities.contains_key(parent));
        }
        names.reverse();
        Some(names.join("/"))
    }

    /// Every entity with its readable path, top down, depth first, as the scene is spawned.
    #[must_use]
    pub fn walk(&self) -> Vec<(usize, &SceneEntity)> {
        let mut out = Vec::new();
        let mut stack: Vec<(usize, Uuid)> =
            self.roots.iter().rev().map(|guid| (0, *guid)).collect();
        while let Some((depth, guid)) = stack.pop() {
            if let Some(entity) = self.entities.get(&guid) {
                out.push((depth, entity));
                stack.extend(
                    entity
                        .children
                        .iter()
                        .rev()
                        .map(|child| (depth + 1, *child)),
                );
            }
        }
        out
    }
}

/// The GUID an entity file's name gives. The name is after the last `/` or `\`, so a path from a
/// manifest and one from Windows read alike.
fn guid_of(path: &str) -> Result<Uuid, String> {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let stem = name.strip_suffix(ENTITY_SUFFIX).unwrap_or(name);
    Uuid::parse_str(stem).map_err(|error| format!("not a GUID: {error}"))
}

/// Every `<ab>/<guid>.entity.json` of a scene's folder, sorted; none if there is no folder.
///
/// # Errors
///
/// A folder that exists could not be listed.
pub fn entity_files(scene_folder: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let Ok(folders) = fs::read_dir(scene_folder) else {
        return Ok(files);
    };
    for folder in folders {
        let folder = folder?.path();
        if !folder.is_dir() {
            continue;
        }
        for file in fs::read_dir(&folder)? {
            let path = file?.path();
            if path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().ends_with(ENTITY_SUFFIX))
            {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use uuid::Uuid;

    use super::{SceneEntities, SceneProblem, entity_file};

    fn guid(number: u128) -> Uuid {
        Uuid::from_u128(number)
    }

    fn write(scene: &Path, number: u128, text: &str) {
        let path = entity_file(scene, guid(number));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn files_named_by_guid_read_back_into_a_tree() {
        let scene = std::env::temp_dir().join(format!("homebase-guids-{}", std::process::id()));
        drop(fs::remove_dir_all(&scene));
        let table = guid(1).to_string();
        write(&scene, 1, r#"{"name": "table"}"#);
        write(
            &scene,
            2,
            &format!(r#"{{"name": "glass", "parent": "{table}"}}"#),
        );
        write(
            &scene,
            3,
            &format!(r#"{{"name": "cup", "parent": "{table}"}}"#),
        );
        write(
            &scene,
            4,
            &format!(r#"{{"name": "lost", "parent": "{}"}}"#, guid(9)),
        );
        write(
            &scene,
            5,
            &format!(r#"{{"name": "a", "parent": "{}"}}"#, guid(6)),
        );
        write(
            &scene,
            6,
            &format!(r#"{{"name": "b", "parent": "{}"}}"#, guid(5)),
        );
        fs::write(scene.join("00").join("notes.entity.json"), "{}").unwrap();

        let read = SceneEntities::read(&scene).unwrap();
        assert_eq!(read.entities.len(), 6);
        assert_eq!(read.roots, [guid(4), guid(1)], "ordered by name");
        assert_eq!(read.entities[&guid(1)].children, [guid(3), guid(2)]);
        assert_eq!(read.readable_path(guid(2)).as_deref(), Some("table/glass"));
        assert_eq!(read.walk().len(), 4, "the cycle is left out");
        assert!(
            read.problems
                .contains(&SceneProblem::MissingParent(guid(4), guid(9)))
        );
        assert!(
            read.problems
                .contains(&SceneProblem::Cycle(vec![guid(5), guid(6)]))
        );
        assert!(
            read.problems
                .iter()
                .any(|problem| matches!(problem, SceneProblem::Unreadable(..)))
        );
        drop(fs::remove_dir_all(&scene));
    }
}
