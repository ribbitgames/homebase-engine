//! Spawning a project's scene as the camera moves: cells, probes, characters and their paths.

#![cfg_attr(
    target_arch = "wasm32",
    allow(
        clippy::future_not_send,
        reason = "browser fetches are JavaScript promises, never Send; the wasm player runs on one thread"
    )
)]

extern crate alloc;

mod asset_index;
mod character;
mod npc;
mod probes;
mod project_scene;

pub use asset_index::AssetFiles;
pub use character::{Character, CharacterAnimator, CharacterPlugin};
pub use npc::{NpcClock, NpcPlugin, NpcSystems, PathPose, WalkPath, insert_npc};
pub use probes::{BakedProbe, ProbesPlugin};
pub use project_scene::{
    CellMember, EntityGuid, NITS_PER_BLENDER_UNIT, PendingMesh, ProjectScene, ProjectScenePlugin,
    SceneCamera, SceneSettings,
};
