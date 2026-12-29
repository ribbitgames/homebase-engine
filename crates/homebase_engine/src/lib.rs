//! What a Homebase game starts with: a window, and its scenes and assets streamed as they are needed.
//!
//! ```no_run
//! use bevy::prelude::*;
//! use homebase_engine::Game;
//!
//! fn main() {
//!     Game::new("Racer").scene("track").run(|app| {
//!         app.add_systems(Update, drive);
//!     });
//! }
//!
//! fn drive(mut car: Query<(&Name, &mut Transform)>, time: Res<Time>) {
//!     for (name, mut transform) in &mut car {
//!         if name.as_str() == "Car" {
//!             transform.translation.z -= time.delta_secs();
//!         }
//!     }
//! }
//! ```
//!
//! In a browser the game plays what Homebase converted for its branch: nothing is downloaded before the
//! game or its scene asks for it, and what a browser already has is not downloaded again. In a window
//! (`cargo run` in the game's folder) it plays the files beside it, converting meshes as they are asked for.
//!
//! A scene's entities carry the [`Name`] and [`EntityGuid`] of their files. Files in `assets/` are loaded by
//! path: `assets.load("assets/horn.ogg")`.
//!
//! In Homebase, F8 pauses the game and captures feedback on it: what was said, the picture and the camera.
//! What the game animates with [`Time`] stops meanwhile.
//!
//! [`Name`]: bevy::prelude::Name
//! [`Time`]: bevy::prelude::Time

#![cfg_attr(
    target_arch = "wasm32",
    expect(
        clippy::future_not_send,
        reason = "browser fetches are JavaScript promises, never Send; a game there runs on one thread"
    )
)]

#[cfg(target_arch = "wasm32")]
extern crate alloc;

#[cfg(not(target_arch = "wasm32"))]
mod folder;
mod game;
#[cfg(target_arch = "wasm32")]
mod page;

pub use game::Game;
pub use homebase_player_assets::SceneStatistics;
pub use homebase_player_camera::{PlayerOptions, StartCamera};
pub use homebase_player_scene::{
    Character, CharacterAnimator, EntityGuid, NpcClock, ProjectScene, SceneCamera, SceneSettings,
};
