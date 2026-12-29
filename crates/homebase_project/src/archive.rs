//! The archive format every converted project file shares.
//!
//! An archive starts with 16 bytes: a magic naming what it holds, then [`SCHEMA_VERSION`] as a
//! little-endian `u32`, then four zero bytes. A player refuses an archive of another kind or
//! another schema version, so bumping the schema makes every archive reconvert rather than be
//! misread. The rest is rkyv, checked by bytecheck before it is read, because published files
//! come from storage.
//!
//! Materials and characters play from one archive per raw file, `<name>.<kind>.rkyv`; a scene's
//! entities play from its cells ([`crate::world`]).

use alloc::string::String;
use alloc::vec::Vec;

use rkyv::api::high::{HighDeserializer, HighSerializer, HighValidator};
use rkyv::bytecheck::CheckBytes;
use rkyv::rancor;
use rkyv::ser::allocator::ArenaHandle;
use rkyv::util::AlignedVec;
use rkyv::{Archive, Deserialize as FromArchive, Serialize};
use serde::de::DeserializeOwned;

use crate::files::{CharacterFile, EntityFile, MaterialFile, SceneFile};

/// The layout of every archive here. Changing a type they hold bumps it, which changes the
/// converters' keys, so everything archived before is reconverted, never misread.
///
/// Version 2: assets are referred to by GUID (decision 93).
pub const SCHEMA_VERSION: u32 = 2;

/// Bytes before the rkyv archive: the magic, the schema version, four zero bytes.
pub(crate) const HEADER: usize = 16;

/// What the converters write and the player reads as an archive.
pub trait ArchiveFile: Sized {
    /// The first 8 bytes of the file.
    const MAGIC: [u8; 8];
}

impl ArchiveFile for EntityFile {
    const MAGIC: [u8; 8] = *b"HBENTITY";
}

impl ArchiveFile for MaterialFile {
    const MAGIC: [u8; 8] = *b"HBMATERL";
}

impl ArchiveFile for SceneFile {
    const MAGIC: [u8; 8] = *b"HBSCENE\0";
}

impl ArchiveFile for CharacterFile {
    const MAGIC: [u8; 8] = *b"HBCHARAC";
}

/// Why an archive could not be written.
#[derive(Debug, thiserror::Error)]
pub enum WriteArchiveError {
    #[error("not valid JSON for this file: {0}")]
    Json(#[from] serde_json::Error),
    #[error("could not archive: {0}")]
    Archive(#[from] rancor::Error),
}

/// Why an archive could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ReadArchiveError {
    #[error("not this kind of archive")]
    NotThisKind,
    #[error("archived by schema {found}, this player reads schema {SCHEMA_VERSION}: reconvert it")]
    OtherSchema { found: u32 },
    #[error("a damaged archive: {0}")]
    Damaged(#[from] rancor::Error),
}

/// The 16 bytes an archive of this kind starts with.
pub(crate) fn header(magic: [u8; 8]) -> [u8; HEADER] {
    let mut header = [0; HEADER];
    let (start, rest) = header.split_at_mut(8);
    start.copy_from_slice(&magic);
    if let Some(version) = rest.get_mut(..4) {
        version.copy_from_slice(&SCHEMA_VERSION.to_le_bytes());
    }
    header
}

/// The bytes after a header with this magic and this schema version.
pub(crate) fn checked_header(bytes: &[u8], magic: [u8; 8]) -> Result<&[u8], ReadArchiveError> {
    let (found_magic, rest) = bytes
        .split_first_chunk::<8>()
        .ok_or(ReadArchiveError::NotThisKind)?;
    if *found_magic != magic {
        return Err(ReadArchiveError::NotThisKind);
    }
    let (version, rest) = rest
        .split_first_chunk::<4>()
        .ok_or(ReadArchiveError::NotThisKind)?;
    let found = u32::from_le_bytes(*version);
    if found != SCHEMA_VERSION {
        return Err(ReadArchiveError::OtherSchema { found });
    }
    rest.get(4..).ok_or(ReadArchiveError::NotThisKind)
}

/// rkyv's bytes of a value, without a header.
pub(crate) fn to_rkyv<T>(value: &T) -> Result<AlignedVec, rancor::Error>
where
    T: for<'a> Serialize<HighSerializer<AlignedVec, ArenaHandle<'a>, rancor::Error>>,
{
    rkyv::to_bytes::<rancor::Error>(value)
}

/// Checks rkyv's bytes and reads them out, wherever they sit in memory.
pub(crate) fn from_rkyv<T>(bytes: &[u8]) -> Result<T, ReadArchiveError>
where
    T: Archive,
    T::Archived: for<'a> CheckBytes<HighValidator<'a, rancor::Error>>
        + FromArchive<T, HighDeserializer<rancor::Error>>,
{
    // rkyv reads in place, so the bytes must sit at their alignment; a fetched buffer need not.
    let mut aligned = AlignedVec::<16>::with_capacity(bytes.len());
    aligned.extend_from_slice(bytes);
    Ok(rkyv::from_bytes::<T, rancor::Error>(&aligned)?)
}

/// The file's bytes: the header, then the archive.
///
/// # Errors
///
/// rkyv could not archive the value.
pub fn write_archive<T>(value: &T) -> Result<Vec<u8>, WriteArchiveError>
where
    T: ArchiveFile + for<'a> Serialize<HighSerializer<AlignedVec, ArenaHandle<'a>, rancor::Error>>,
{
    let archived = to_rkyv(value)?;
    let mut bytes = Vec::with_capacity(HEADER + archived.len());
    bytes.extend_from_slice(&header(T::MAGIC));
    bytes.extend_from_slice(&archived);
    Ok(bytes)
}

/// A raw JSON file's archive: what a converter makes of one file.
///
/// # Errors
///
/// It is not valid JSON for this kind of file.
pub fn archive_json<T>(json: &[u8]) -> Result<Vec<u8>, WriteArchiveError>
where
    T: ArchiveFile
        + DeserializeOwned
        + for<'a> Serialize<HighSerializer<AlignedVec, ArenaHandle<'a>, rancor::Error>>,
{
    write_archive(&serde_json::from_slice::<T>(json)?)
}

/// The suffixes of the raw files archived one by one, each with the suffix of its archive.
pub const ARCHIVED_SUFFIXES: [(&str, &str); 4] = [
    (".entity.json", ".entity.rkyv"),
    (".material.json", ".material.rkyv"),
    (".scene.json", ".scene.rkyv"),
    (".character.json", ".character.rkyv"),
];

/// The archive of a raw file, by the kind its name says, or `None` if no archive plays it.
///
/// # Errors
///
/// It is not valid JSON for its kind.
pub fn archive_raw(path: &str, json: &[u8]) -> Option<Result<Vec<u8>, WriteArchiveError>> {
    let [entity, material, scene, character] = ARCHIVED_SUFFIXES.map(|(raw, _)| raw);
    Some(if path.ends_with(entity) {
        archive_json::<EntityFile>(json)
    } else if path.ends_with(material) {
        archive_json::<MaterialFile>(json)
    } else if path.ends_with(scene) {
        archive_json::<SceneFile>(json)
    } else if path.ends_with(character) {
        archive_json::<CharacterFile>(json)
    } else {
        return None;
    })
}

/// Checks a file [`write_archive`] wrote and reads it out, in one pass and without parsing.
///
/// # Errors
///
/// It is another kind of archive, of another schema version, or damaged.
pub fn read_archive<T>(bytes: &[u8]) -> Result<T, ReadArchiveError>
where
    T: ArchiveFile + Archive,
    T::Archived: for<'a> CheckBytes<HighValidator<'a, rancor::Error>>
        + FromArchive<T, HighDeserializer<rancor::Error>>,
{
    from_rkyv(checked_header(bytes, T::MAGIC)?)
}

/// What a raw path names, as a string: `/` between folders.
pub(crate) fn slashed(path: &std::path::Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use alloc::string::String;

    use uuid::Uuid;

    use super::{ReadArchiveError, SCHEMA_VERSION, archive_json, read_archive};
    use crate::files::{CharacterFile, EntityFile, MaterialFile};

    pub fn entity_json(parent: Uuid) -> String {
        format!(
            r#"{{"name": "glass", "parent": "{parent}", "mesh": "00000000-0000-0000-0000-00000000000c",
                "translation": [1, 2, 3], "rotation": [0, 0, 0, 1], "scale": [-1, 1, 1],
                "light": {{"kind": "spot", "colour": [1, 0.5, 0], "watts": 20, "cone_degrees": 40}},
                "camera": {{"horizontal_fov_degrees": 60, "near": 0.1, "far": 100,
                            "path": {{"keys": [[0, 1, 2, 3, 0, 0, 0, 1]]}}}},
                "path": {{"points": [{{"point": [0, 0, 0], "pause": 1}}], "metres_per_second": 1.2}},
                "overrides": {{"{parent}/x": {{"translation": [0, 9, 0]}}}}}}"#
        )
    }

    #[test]
    fn every_kind_of_file_reads_back_as_its_json_said() {
        let json = entity_json(Uuid::from_u128(1));
        let entity: EntityFile = serde_json::from_str(&json).unwrap();
        let archive = archive_json::<EntityFile>(json.as_bytes()).unwrap();
        assert_eq!(read_archive::<EntityFile>(&archive).unwrap(), entity);

        let json = r#"{"alpha": "blend", "ior": 1.5, "base_colour": [1, 1, 1]}"#;
        let material: MaterialFile = serde_json::from_str(json).unwrap();
        let archive = archive_json::<MaterialFile>(json.as_bytes()).unwrap();
        assert_eq!(read_archive::<MaterialFile>(&archive).unwrap(), material);

        let json = r#"{"mesh": "00000000-0000-0000-0000-00000000000a",
            "clips": {"idle": {"file": "00000000-0000-0000-0000-00000000000b", "seconds": 2}}}"#;
        let character: CharacterFile = serde_json::from_str(json).unwrap();
        let archive = archive_json::<CharacterFile>(json.as_bytes()).unwrap();
        assert_eq!(read_archive::<CharacterFile>(&archive).unwrap(), character);

        assert!(archive_json::<MaterialFile>(b"{").is_err());
    }

    #[test]
    fn another_kind_another_schema_or_damage_is_refused() {
        let bytes = archive_json::<MaterialFile>(br#"{"alpha": "mask"}"#).unwrap();
        assert!(matches!(
            read_archive::<EntityFile>(&bytes),
            Err(ReadArchiveError::NotThisKind)
        ));
        let mut newer = bytes.clone();
        newer[8..12].copy_from_slice(&(SCHEMA_VERSION + 1).to_le_bytes());
        assert!(matches!(
            read_archive::<MaterialFile>(&newer),
            Err(ReadArchiveError::OtherSchema { .. })
        ));
        let mut damaged = bytes;
        damaged.truncate(20);
        assert!(read_archive::<MaterialFile>(&damaged).is_err());
    }
}
