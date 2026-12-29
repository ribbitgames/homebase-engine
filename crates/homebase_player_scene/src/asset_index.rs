//! Where the player reads each asset a file names by GUID. References never hold a path, so an
//! asset found here plays wherever its file was moved (game engine decision 93).
//!
//! Natively the folder is listed once at start: a file's name carries its GUID, and so does each
//! file converted from it, `<stem>.<guid>.<played extension>`. The browser cannot list a folder,
//! so it asks the branch's manifest by GUID, through `guid/<guid>.<extension>` ([`guid_path`]):
//! the manifest maps each GUID to its played form's key.

use alloc::string::String;
use alloc::sync::Arc;

use bevy::asset::AssetPath;
use bevy::prelude::*;
use homebase_content::formats::{PlayedAs, guid_path};
use homebase_content::{AssetGuid, AssetPaths};
use homebase_player_content::CONVERTED_SOURCE;
use homebase_project::list_folder;

use crate::project_scene::ProjectScene;

/// Where each asset GUID is read from.
#[derive(Resource, Clone)]
pub enum AssetFiles {
    /// A folder on disk, listed once: a checkout, or what `convert_checkout` wrote.
    Folder {
        paths: Arc<AssetPaths>,
        /// Whether the folder holds the converted project. Beside a checkout, what plays
        /// converted comes from the `converted://` source, and textures and skies are read raw.
        converted: bool,
    },
    /// The branch's manifest, asked by GUID.
    Manifest,
}

impl AssetFiles {
    /// Where `project` reads its assets from.
    pub fn of(project: &ProjectScene) -> Self {
        project.root.as_deref().map_or(Self::Manifest, |root| {
            let paths = Arc::new(list_folder(root));
            for copy in paths.duplicates() {
                // A converted folder holds several files of one asset, such as a prefab's world
                // index and its settings' archive; only another stem is another asset.
                let other = AssetGuid::of_path(copy).and_then(|guid| paths.get(guid));
                if other.and_then(stem) != stem(copy) {
                    warn!(
                        "{copy} has the GUID of another file, so it is left out; give it its own"
                    );
                }
            }
            Self::Folder {
                paths,
                converted: project.converted,
            }
        })
    }

    /// The path the asset server loads `guid` from, played as `form`; `None` if no file has it.
    pub fn played(&self, guid: AssetGuid, form: PlayedAs) -> Option<AssetPath<'static>> {
        match self {
            Self::Folder { paths, converted } => {
                let path = paths.get(guid)?;
                let played = format!("{}.{}", stem(path)?, form.played_extension());
                if *converted {
                    return Some(AssetPath::from(played));
                }
                Some(match form {
                    // A checkout's textures, skies and characters' skinned GLBs play raw.
                    PlayedAs::Texture | PlayedAs::SkinnedMesh => {
                        AssetPath::from(String::from(path))
                    }
                    _ => AssetPath::from(played).with_source(CONVERTED_SOURCE),
                })
            }
            Self::Manifest => Some(AssetPath::from(guid_path(guid, form))),
        }
    }

    /// [`Self::played`], or a path no file has, told once, so the asset fails to load as a
    /// missing file does.
    pub fn played_or_missing(&self, guid: AssetGuid, form: PlayedAs) -> AssetPath<'static> {
        self.played(guid, form).unwrap_or_else(|| {
            warn!("no file carries the {form:?} {guid}");
            AssetPath::from(guid_path(guid, form))
        })
    }
}

/// A path up to and with the GUID its name carries: `meshes/a.<guid>` of `meshes/a.<guid>.glb`.
fn stem(path: &str) -> Option<&str> {
    let guid = AssetGuid::of_path(path)?.to_string();
    let at = path.rfind(&guid)?;
    path.get(..at + guid.len())
}

#[cfg(test)]
mod tests {
    use super::stem;

    #[test]
    fn a_converted_file_has_its_raw_file_s_stem() {
        let guid = "6f1c3c52-8f0e-4d43-9b8e-3d1f5b0a7c21";
        for path in [
            format!("scenes/prefabs/glass.{guid}.scene.json"),
            format!("scenes/prefabs/glass.{guid}.world.rkyv"),
        ] {
            assert_eq!(
                stem(&path),
                Some(format!("scenes/prefabs/glass.{guid}").as_str())
            );
        }
        assert_eq!(stem("scenes/street/0a/0a1b.entity.json"), None);
    }
}
