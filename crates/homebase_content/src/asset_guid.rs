//! Stable names for a project's assets, so moving or renaming a file breaks nothing that uses it
//! (game engine decision 93).
//!
//! An asset's raw file carries its GUID in its name, `<stem>.<guid>.<extension>`, as
//! `meshes/street/bollard.4d0e…-….glb`. Files refer to each other by GUID only. The GUID-to-path
//! map is never authored: anyone who lists the files has it, and Lore lists a commit without
//! reading a byte, so a converter finds an asset's raw file by GUID without a download.

use alloc::collections::BTreeMap;
use alloc::collections::btree_map::Entry;
use core::fmt;
use core::str::FromStr;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The GUID of a mesh, material, texture, sky, prefab scene, character or animation clip.
///
/// The importer makes it a UUID v5 of the path it first wrote the file at, so a re-import, or the
/// same import on another branch, gives the same GUID. After that the GUID stays with the file
/// wherever it moves. Archives hold it as its 16 bytes.
#[derive(
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    rkyv::Archive,
    rkyv::Serialize,
    rkyv::Deserialize,
)]
#[serde(transparent)]
pub struct AssetGuid(Uuid);

impl AssetGuid {
    pub const fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    pub const fn from_u128(value: u128) -> Self {
        Self(Uuid::from_u128(value))
    }

    pub const fn as_uuid(&self) -> &Uuid {
        &self.0
    }

    /// The GUID a raw file's name carries, if it names an asset: the first dot-separated part
    /// after the stem that is a hyphenated UUID, with an extension after it.
    ///
    /// An entity file (`<guid>.entity.json`) or a baked probe (`<guid>.irradiance.ktx2`) is named
    /// by an entity's GUID, with no stem before it, so it is no asset. An `.index` file is no
    /// asset either.
    pub fn of_path(path: &str) -> Option<Self> {
        let name = file_name(path);
        if name
            .rsplit_once('.')
            .is_some_and(|(_, extension)| extension == "index")
        {
            return None;
        }
        let at = guid_part(name)?;
        let guid = name.get(at..at + GUID_LENGTH)?;
        Uuid::try_parse(guid).ok().map(Self)
    }

    /// `<stem>.<guid>.<extension>`, the name an asset's raw file has.
    pub fn file_name(self, stem: &str, extension: &str) -> String {
        format!("{stem}.{self}.{extension}")
    }
}

/// Every asset of a commit by GUID, from the paths of its files: derived, never authored, so it
/// is never stale and never conflicts in a merge.
#[derive(Clone, Debug, Default)]
pub struct AssetPaths {
    paths: BTreeMap<AssetGuid, String>,
    duplicates: Vec<String>,
}

impl AssetPaths {
    /// Of two files with one GUID, a copy made by hand, the first path in sorted order wins, so
    /// every machine picks the same.
    pub fn from_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut found = Self::default();
        for path in paths {
            let Some(guid) = AssetGuid::of_path(path) else {
                continue;
            };
            match found.paths.entry(guid) {
                Entry::Vacant(vacant) => {
                    vacant.insert(path.to_owned());
                }
                Entry::Occupied(mut occupied) => {
                    let loser = if path < occupied.get().as_str() {
                        occupied.insert(path.to_owned())
                    } else {
                        path.to_owned()
                    };
                    found.duplicates.push(loser);
                }
            }
        }
        found.duplicates.sort_unstable();
        found
    }

    pub fn get(&self, guid: AssetGuid) -> Option<&str> {
        self.paths.get(&guid).map(String::as_str)
    }

    /// Files left out because another file has their GUID: each needs a GUID of its own.
    pub fn duplicates(&self) -> &[String] {
        &self.duplicates
    }

    pub fn iter(&self) -> impl Iterator<Item = (AssetGuid, &str)> {
        self.paths.iter().map(|(guid, path)| (*guid, path.as_str()))
    }

    pub fn len(&self) -> usize {
        self.paths.len()
    }

    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

/// Characters in a hyphenated UUID.
const GUID_LENGTH: usize = 36;

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

/// Where the GUID starts in a file name: after a non-empty stem and a dot, followed by a dot and
/// an extension.
fn guid_part(name: &str) -> Option<usize> {
    name.match_indices('.').find_map(|(dot, _)| {
        let at = dot + 1;
        let end = at + GUID_LENGTH;
        let followed = name.get(end..)?.starts_with('.') && name.len() > end + 1;
        let parses = name
            .get(at..end)
            .is_some_and(|text| Uuid::try_parse(text).is_ok());
        (dot > 0 && followed && parses).then_some(at)
    })
}

/// A path without its GUID, `meshes/street/bollard.glb`: what people read. Paths without one
/// come back as they are.
pub fn readable_path(path: &str) -> String {
    let name = file_name(path);
    let folder = path.len() - name.len();
    guid_part(name).map_or_else(
        || path.to_owned(),
        |at| {
            let mut readable = String::with_capacity(path.len());
            readable.push_str(path.get(..folder + at - 1).unwrap_or_default());
            readable.push_str(name.get(at + GUID_LENGTH..).unwrap_or_default());
            readable
        },
    )
}

impl fmt::Display for AssetGuid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0.hyphenated(), formatter)
    }
}

impl fmt::Debug for AssetGuid {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "AssetGuid({})", self.0.hyphenated())
    }
}

impl FromStr for AssetGuid {
    type Err = uuid::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Uuid::try_parse(text).map(Self)
    }
}

#[cfg(test)]
mod tests {
    use super::{AssetGuid, AssetPaths, readable_path};

    const GUID: &str = "4d0e9a52-8f0e-5d43-9b8e-3d1f5b0a7c21";

    #[test]
    fn a_file_name_carries_its_guid_and_reads_without_it() {
        let guid: AssetGuid = GUID.parse().unwrap();
        let path = format!("meshes/street/{}", guid.file_name("bollard", "glb"));
        assert_eq!(path, format!("meshes/street/bollard.{GUID}.glb"));
        assert_eq!(AssetGuid::of_path(&path), Some(guid));
        assert_eq!(readable_path(&path), "meshes/street/bollard.glb");
        let material = format!("materials/glass.v2.{GUID}.material.json");
        assert_eq!(AssetGuid::of_path(&material), Some(guid));
        assert_eq!(readable_path(&material), "materials/glass.v2.material.json");
    }

    #[test]
    fn a_copy_made_by_hand_is_told_and_the_first_path_wins() {
        let guid: AssetGuid = GUID.parse().unwrap();
        let moved = format!("meshes/street/bollard.{GUID}.glb");
        let copy = format!("meshes/copy/bollard.{GUID}.glb");
        let paths = AssetPaths::from_paths([moved.as_str(), copy.as_str(), "quality.json"]);
        assert_eq!(paths.len(), 1);
        assert_eq!(paths.get(guid), Some(copy.as_str()));
        assert_eq!(paths.duplicates(), [moved]);
    }

    #[test]
    fn entity_files_probes_indexes_and_plain_files_are_no_assets() {
        for path in [
            format!("scenes/exterior/4d/{GUID}.entity.json"),
            format!("probes/exterior/{GUID}.irradiance.ktx2"),
            format!("scenes/prefabs/glass.{GUID}.index"),
            format!("meshes/bollard.{GUID}"),
            "meshes/bollard.glb".to_owned(),
            "quality.json".to_owned(),
        ] {
            assert_eq!(AssetGuid::of_path(&path), None, "{path}");
        }
        assert_eq!(readable_path("quality.json"), "quality.json");
    }
}
