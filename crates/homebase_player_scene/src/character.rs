//! Skinned characters, animated by clips compressed with `acl_rust`.
//!
//! A character file, played from its archive, names a skinned GLB and its clips, all read
//! through the asset server, so the browser plays characters as the native player does. The GLB
//! is spawned as a world asset, so Bevy skins it; its materials are the scene's materials, named
//! by GUID. The file names its mesh and clips by GUID too, found through [`AssetFiles`]. Each
//! clip is the converter's compressed output: from the `converted://` source beside a checkout,
//! or its played form in a published project. Each
//! frame, before transforms propagate, the idle and walk clips are decompressed at their times
//! straight into poses, blended, and written into the joints' transforms: Bevy's own
//! `AnimationClip` and `AnimationPlayer` are never used.

use alloc::string::String;
use alloc::vec::Vec;

use bevy::asset::LoadState;
use bevy::gltf::{GltfAssetLabel, GltfMaterialName};
use bevy::platform::collections::HashMap;
use bevy::prelude::*;
use bevy::transform::TransformSystems;
use bevy::world_serialization::{WorldAsset, WorldAssetRoot};
use bevy_acl::{AclClip, AclPlugin, SampleLoopingPolicy, map_tracks_by_name, sample_clip};
use homebase_player_assets::CharacterAsset;
use homebase_player_assets::SceneStatistics;

use crate::asset_index::AssetFiles;
use crate::npc::NpcClock;
use crate::project_scene::Materials;
use homebase_content::AssetGuid;
use homebase_content::formats::PlayedAs;
use homebase_project::{CharacterComponent, CharacterFile};

/// A character an entity asks for, until it is spawned.
#[derive(Component, Debug, Clone)]
pub struct Character {
    file: AssetGuid,
    idle: String,
    walk: Option<String>,
}

impl Character {
    /// The character of an entity file.
    #[must_use]
    pub fn new(component: &CharacterComponent) -> Self {
        Self {
            file: component.file,
            idle: component.idle.clone(),
            walk: component.walk.clone(),
        }
    }
}

/// Plays a spawned character's clips on its joints.
#[derive(Component, Debug)]
pub struct CharacterAnimator {
    idle: Handle<AclClip>,
    walk: Option<Handle<AclClip>>,
    /// The speed of the walk clip's planted foot.
    walk_metres_per_second: f32,
    /// Where the idle clip starts, so characters standing together do not move as one.
    idle_offset: f32,
    /// The scene the GLB spawned, whose descendants are the joints.
    skeleton: Entity,
    /// The joint each track drives, once the scene has spawned.
    targets: Option<Vec<Option<Entity>>>,
    /// Metres walked: the walk clip plays by distance.
    walk_metres: f32,
    /// 0 plays the idle clip, 1 the walk clip, between blends them.
    walk_weight: f32,
}

impl CharacterAnimator {
    /// Sets how far the character has walked, and how much it walks rather than stands.
    pub const fn set_walk(&mut self, metres: f32, weight: f32) {
        self.walk_metres = metres;
        self.walk_weight = weight;
    }
}

/// Spawns characters and plays their clips.
pub struct CharacterPlugin;

impl Plugin for CharacterPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<AclPlugin>() {
            app.add_plugins(AclPlugin);
        }
        app.init_resource::<Library>()
            .add_systems(Update, (spawn_characters, dress_characters))
            .add_systems(
                PostUpdate,
                (map_skeletons, pose_characters)
                    .chain()
                    .before(TransformSystems::Propagate),
            );
    }
}

/// Character files read so far, each loaded once however many entities use it.
#[derive(Resource, Default)]
struct Library {
    characters: HashMap<AssetGuid, CharacterLoad>,
}

/// A character file on its way, then read.
enum CharacterLoad {
    Reading(Handle<CharacterAsset>),
    Read(Option<LoadedCharacter>),
}

#[derive(Clone)]
struct LoadedCharacter {
    scene: Handle<WorldAsset>,
    clips: HashMap<String, LoadedClip>,
}

#[derive(Clone)]
struct LoadedClip {
    handle: Handle<AclClip>,
    metres_per_second: Option<f32>,
}

/// What a read character file plays: its GLB and its clips.
fn load_character(
    files: &AssetFiles,
    character: &CharacterFile,
    assets: &AssetServer,
) -> LoadedCharacter {
    let clips = character
        .clips
        .iter()
        .map(|(name, clip)| {
            let loaded = LoadedClip {
                handle: assets.load(files.played_or_missing(clip.file, PlayedAs::Clip)),
                metres_per_second: clip.metres_per_second,
            };
            (name.clone(), loaded)
        })
        .collect();
    LoadedCharacter {
        scene: assets.load(
            GltfAssetLabel::Scene(0)
                .from_asset(files.played_or_missing(character.mesh, PlayedAs::SkinnedMesh)),
        ),
        clips,
    }
}

fn spawn_characters(
    mut commands: Commands<'_, '_>,
    characters: Query<'_, '_, (Entity, &Character, Option<&Name>), Without<CharacterAnimator>>,
    asset_files: Res<'_, AssetFiles>,
    assets: Res<'_, AssetServer>,
    files: Res<'_, Assets<CharacterAsset>>,
    mut library: ResMut<'_, Library>,
) {
    for (entity, character, name) in &characters {
        let load = library.characters.entry(character.file).or_insert_with(|| {
            CharacterLoad::Reading(
                assets.load(asset_files.played_or_missing(character.file, PlayedAs::Character)),
            )
        });
        if let CharacterLoad::Reading(handle) = load {
            if let Some(CharacterAsset(file)) = files.get(&*handle) {
                *load = CharacterLoad::Read(Some(load_character(&asset_files, file, &assets)));
            } else if matches!(
                assets.get_load_state(handle.id()),
                Some(LoadState::Failed(_))
            ) {
                *load = CharacterLoad::Read(None);
            } else {
                continue;
            }
        }
        let CharacterLoad::Read(loaded) = load else {
            continue;
        };
        let Some(loaded) = loaded.clone() else {
            warn!("character {} could not be read", character.file);
            commands.entity(entity).remove::<Character>();
            continue;
        };
        let Some(idle) = loaded.clips.get(&character.idle) else {
            warn!(
                "character {} has no clip {}",
                character.file, character.idle
            );
            commands.entity(entity).remove::<Character>();
            continue;
        };
        let walk = character
            .walk
            .as_ref()
            .and_then(|walk| loaded.clips.get(walk));
        let skeleton = commands
            .spawn((WorldAssetRoot(loaded.scene.clone()), ChildOf(entity)))
            .id();
        commands.entity(entity).insert(CharacterAnimator {
            idle: idle.handle.clone(),
            walk: walk.map(|clip| clip.handle.clone()),
            walk_metres_per_second: walk.and_then(|clip| clip.metres_per_second).unwrap_or(1.0),
            idle_offset: name.map_or(0.0, |name| offset_of(name.as_str())),
            skeleton,
            targets: None,
            walk_metres: 0.0,
            walk_weight: 0.0,
        });
    }
}

/// Seconds from 0 to 10, the same for a name on every run.
fn offset_of(name: &str) -> f32 {
    let hash = name.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
        (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
    });
    #[expect(
        clippy::cast_precision_loss,
        reason = "a value under 10,000 is exact in a f32"
    )]
    let thousandths = (hash % 10_000) as f32;
    thousandths / 1000.0
}

/// Gives each primitive a character GLB spawns the project's material of the same name, shared
/// by every character.
fn dress_characters(
    mut commands: Commands<'_, '_>,
    primitives: Query<'_, '_, (Entity, &GltfMaterialName), Added<GltfMaterialName>>,
    mut materials: ResMut<'_, Materials>,
    mut standard_materials: ResMut<'_, Assets<StandardMaterial>>,
    mut statistics: ResMut<'_, SceneStatistics>,
) {
    for (entity, name) in &primitives {
        let handle = materials.named(&name.0, &mut standard_materials, &mut statistics);
        commands.entity(entity).insert(MeshMaterial3d(handle));
    }
}

/// Finds the joint each track drives, by name, once the clip is loaded and the scene spawned.
fn map_skeletons(
    mut animators: Query<'_, '_, &mut CharacterAnimator>,
    clips: Res<'_, Assets<AclClip>>,
    children: Query<'_, '_, &Children>,
    names: Query<'_, '_, &Name>,
) {
    for mut animator in &mut animators {
        if animator.targets.is_some() {
            continue;
        }
        let Some(clip) = clips.get(&animator.idle) else {
            continue;
        };
        let targets = map_tracks_by_name(clip, animator.skeleton, &children, &names);
        if targets.iter().all(Option::is_some) {
            animator.targets = Some(targets);
        }
    }
}

/// Poses decompressed this frame, reused from frame to frame.
#[derive(Default)]
struct Poses {
    idle: Vec<Transform>,
    walk: Vec<Transform>,
}

fn pose_characters(
    animators: Query<'_, '_, &CharacterAnimator>,
    clips: Res<'_, Assets<AclClip>>,
    clock: Res<'_, NpcClock>,
    mut transforms: Query<'_, '_, &mut Transform>,
    mut poses: Local<'_, Poses>,
) {
    let poses = &mut *poses;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "an idle clip's time only needs a f32"
    )]
    let seconds = clock.seconds as f32;
    for animator in &animators {
        let Some(targets) = &animator.targets else {
            continue;
        };
        let walk = animator
            .walk
            .as_ref()
            .and_then(|walk| clips.get(walk))
            .filter(|_| animator.walk_weight > 0.0);
        let weight = if walk.is_some() {
            animator.walk_weight.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if weight < 1.0 {
            let Some(idle) = clips.get(&animator.idle) else {
                continue;
            };
            sample(
                idle,
                seconds + animator.idle_offset,
                targets,
                &mut poses.idle,
            );
        }
        if let Some(walk) = walk {
            let time = animator.walk_metres / animator.walk_metres_per_second;
            sample(walk, time, targets, &mut poses.walk);
        }
        for (index, target) in targets.iter().enumerate() {
            let Some(target) = target else {
                continue;
            };
            let pose = if weight <= 0.0 {
                poses.idle.get(index).copied()
            } else if weight >= 1.0 {
                poses.walk.get(index).copied()
            } else {
                poses
                    .idle
                    .get(index)
                    .zip(poses.walk.get(index))
                    .map(|(idle, walk)| blend(idle, walk, weight))
            };
            if let (Some(pose), Ok(mut transform)) = (pose, transforms.get_mut(*target)) {
                transform.set_if_neq(pose);
            }
        }
    }
}

/// Decompresses a clip at a time, wrapped into its length, into one transform per track.
fn sample(clip: &AclClip, seconds: f32, targets: &[Option<Entity>], pose: &mut Vec<Transform>) {
    let looping = clip.tracks().looping_policy();
    let duration = clip.duration(looping);
    let time = if duration > 0.0 {
        seconds.rem_euclid(duration)
    } else {
        0.0
    };
    pose.clear();
    pose.resize(clip.num_tracks() as usize, Transform::IDENTITY);
    let looping = if looping == SampleLoopingPolicy::Wrap {
        SampleLoopingPolicy::Wrap
    } else {
        SampleLoopingPolicy::Clamp
    };
    sample_clip(clip, time, looping, targets, pose);
}

fn blend(from: &Transform, to: &Transform, weight: f32) -> Transform {
    Transform {
        translation: from.translation.lerp(to.translation, weight),
        rotation: from.rotation.slerp(to.rotation, weight),
        scale: from.scale.lerp(to.scale, weight),
    }
}
