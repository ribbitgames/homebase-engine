//! Converted formats the converters write and the player reads.

use crate::AssetGuid;

/// The first bytes of a converted texture: a full mip chain as RGBA8. A stand-in for KTX2.
pub const MIPS_MAGIC: &[u8; 8] = b"HBMIPS1\0";

/// What a scene's entity files are named with: `<ab>/<entity>.entity.json`.
pub const ENTITY_SUFFIX: &str = ".entity.json";

/// What a scene's settings file is named with: `scenes/<scene>.scene.json`.
pub const SCENE_SUFFIX: &str = ".scene.json";

/// The JSON files played from an archive of their own: `<name>.<kind>.json` plays as
/// `<name>.<kind>.rkyv`.
const ARCHIVED_KINDS: [&str; 4] = ["entity", "material", "scene", "character"];

/// The scene an entity file belongs to: `scenes/<scene>/<ab>/<guid>.entity.json`.
pub fn scene_of_entity(path: &str) -> Option<&str> {
    let folder = path.strip_suffix(ENTITY_SUFFIX)?.rsplit_once('/')?.0;
    folder.rsplit_once('/')?.0.strip_prefix("scenes/")
}

/// What an asset GUID is played as. Bevy picks a loader by extension, so asking for an asset by
/// GUID alone names the extension its played form has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayedAs {
    /// A GLB played as a converted [`crate::mesh_file`], its materials named by their GUIDs.
    Mesh,
    /// A character's skinned GLB, played as it is until it has a converter.
    SkinnedMesh,
    /// A material file's archive.
    Material,
    /// A texture or a sky, converted to KTX2.
    Texture,
    /// A prefab scene, played from its world index.
    Prefab,
    /// A character file's archive.
    Character,
    /// An animation clip, compressed by ACL.
    Clip,
}

impl PlayedAs {
    /// Every played form, so a publisher files each converted file under its GUID once.
    pub const ALL: [Self; 7] = [
        Self::Mesh,
        Self::SkinnedMesh,
        Self::Material,
        Self::Texture,
        Self::Prefab,
        Self::Character,
        Self::Clip,
    ];

    pub const fn played_extension(self) -> &'static str {
        match self {
            Self::Mesh => "mesh",
            Self::SkinnedMesh => "glb",
            Self::Material => "material.rkyv",
            Self::Texture => "ktx2",
            Self::Prefab => "world.rkyv",
            Self::Character => "character.rkyv",
            Self::Clip => "acl",
        }
    }

    /// Whether a played file at `path` is an asset's played form, the one its GUID stands for:
    /// a prefab's world index, not its settings' archive.
    pub fn is_played_form(path: &str) -> bool {
        Self::ALL
            .iter()
            .any(|form| path.ends_with(&format!(".{}", form.played_extension())))
    }
}

/// The folder the player reads assets by GUID from, through the manifest's GUID table.
const GUID_FOLDER: &str = "guid/";

/// Where the player asks for an asset by GUID alone: `guid/<guid>.<played extension>`.
pub fn guid_path(guid: AssetGuid, kind: PlayedAs) -> String {
    format!("{GUID_FOLDER}{guid}.{}", kind.played_extension())
}

/// The GUID a path [`guid_path`] made asks for.
pub fn guid_of_guid_path(path: &str) -> Option<AssetGuid> {
    guid_entry(path).map(|(guid, _)| guid)
}

/// The GUID a path under `guid/` asks for, and its entry in the manifest's GUID table.
///
/// The entry is `<guid>` for the asset's played form, and `<guid>.<side>` for one of a texture's
/// high mips, which sits beside its tail as [`crate::split_mips::high_mip_path`] says:
/// `guid/<guid>.2048.mip`.
pub fn guid_entry(path: &str) -> Option<(AssetGuid, String)> {
    let name = path.strip_prefix(GUID_FOLDER)?;
    let (guid, rest) = name.split_once('.')?;
    let guid: AssetGuid = guid.parse().ok()?;
    let entry = rest
        .strip_suffix(".mip")
        .filter(|side| side.parse::<u32>().is_ok())
        .map_or_else(|| guid.to_string(), |side| format!("{guid}.{side}"));
    Some((guid, entry))
}

/// Where a raw file the player never reads as it is sits, converted, in a branch's manifest.
///
/// A DDS texture becomes its KTX2 mip tail, with the same blocks, its larger levels beside it
/// ([`crate::split_mips::high_mip_path`]); an HDR sky a KTX2 cubemap, an ACL SJSON clip ACL's
/// compressed tracks, a GLB a [`crate::mesh_file`]. An entity, material, scene or character file
/// becomes an rkyv archive of its own; a scene's entities play from its cells, under its world
/// index (`homebase_project::world`).
pub fn converted_path(raw: &str) -> Option<String> {
    if let Some(mesh) = raw.strip_suffix(".glb") {
        return Some(format!("{mesh}.mesh"));
    }
    if let Some(clip) = raw.strip_suffix(".acl.sjson") {
        return Some(format!("{clip}.acl"));
    }
    if let Some(stem) = raw.strip_suffix(".json")
        && let Some((_, kind)) = stem.rsplit_once('.')
        && ARCHIVED_KINDS.contains(&kind)
    {
        return Some(format!("{stem}.rkyv"));
    }
    [".dds", ".hdr"]
        .iter()
        .find_map(|extension| raw.strip_suffix(extension))
        .map(|stem| format!("{stem}.ktx2"))
}

#[cfg(test)]
mod tests {
    use super::{PlayedAs, converted_path, guid_of_guid_path, guid_path, scene_of_entity};
    use crate::AssetGuid;

    #[test]
    fn an_asset_is_asked_for_by_guid_with_its_played_extension() {
        let guid = AssetGuid::from_u128(7);
        let path = guid_path(guid, PlayedAs::Material);
        assert_eq!(
            path,
            "guid/00000000-0000-0000-0000-000000000007.material.rkyv"
        );
        assert_eq!(guid_of_guid_path(&path), Some(guid));
        assert_eq!(guid_of_guid_path("materials/glass.material.json"), None);
    }

    #[test]
    fn textures_and_skies_are_played_as_ktx2() {
        assert_eq!(
            converted_path("textures/a.dds").as_deref(),
            Some("textures/a.ktx2")
        );
        assert_eq!(converted_path("sky/b.hdr").as_deref(), Some("sky/b.ktx2"));
    }

    #[test]
    fn meshes_are_played_converted() {
        assert_eq!(
            converted_path("meshes/street/lamp.glb").as_deref(),
            Some("meshes/street/lamp.mesh")
        );
        assert_eq!(converted_path("meshes/street/lamp.blend"), None);
    }

    #[test]
    fn animation_clips_are_played_compressed() {
        assert_eq!(
            converted_path("animations/mannequin/walk.acl.sjson").as_deref(),
            Some("animations/mannequin/walk.acl")
        );
    }

    #[test]
    fn entities_materials_scenes_and_characters_play_from_archives() {
        for (raw, archive) in [
            (
                "scenes/prefabs/glass/0a/0a1b.entity.json",
                "scenes/prefabs/glass/0a/0a1b.entity.rkyv",
            ),
            (
                "materials/glass.material.json",
                "materials/glass.material.rkyv",
            ),
            (
                "scenes/prefabs/glass.scene.json",
                "scenes/prefabs/glass.scene.rkyv",
            ),
            (
                "characters/mannequin.character.json",
                "characters/mannequin.character.rkyv",
            ),
        ] {
            assert_eq!(converted_path(raw).as_deref(), Some(archive));
        }
        assert_eq!(converted_path("notes/plan.json"), None);
        assert_eq!(
            scene_of_entity("scenes/street/0a/0a1b.entity.json"),
            Some("street")
        );
        assert_eq!(scene_of_entity("elsewhere/0a/0a1b.entity.json"), None);
    }
}
