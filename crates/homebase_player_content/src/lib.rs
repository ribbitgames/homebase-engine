//! How the player reads a branch's converted files: Bevy's asset reader over the content store,
//! and its textures.

#![cfg_attr(
    target_arch = "wasm32",
    allow(
        clippy::future_not_send,
        reason = "browser fetches are JavaScript promises, never Send; the wasm player runs on one thread"
    )
)]

extern crate alloc;

#[cfg(not(target_arch = "wasm32"))]
mod checkout_archives;
mod content_reader;
mod converted_folder;
mod converted_texture;
mod gpu_textures;
#[cfg(target_arch = "wasm32")]
mod web_tier;

#[cfg(not(target_arch = "wasm32"))]
pub use checkout_archives::{CheckoutArchives, checkout_archives_source};
pub use content_reader::{ContentStoreReader, content_store_source};
pub use converted_folder::{CONVERTED_SOURCE, converted_folder};
pub use converted_texture::{ConvertedTextureError, ConvertedTextureLoader};
pub use gpu_textures::{GpuTextures, decode_blocks};
#[cfg(target_arch = "wasm32")]
pub use web_tier::WebTier;
