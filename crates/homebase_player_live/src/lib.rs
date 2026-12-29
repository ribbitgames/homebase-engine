//! A scene's live edits in the player, and the socket that carries them.

#![cfg_attr(
    target_arch = "wasm32",
    allow(
        clippy::future_not_send,
        reason = "browser fetches are JavaScript promises, never Send; the wasm player runs on one thread"
    )
)]

extern crate alloc;

mod live_edits;
mod live_socket;

pub use live_edits::{LiveEdits, LiveLink, Received, wall_clock_millis};
#[cfg(target_arch = "wasm32")]
pub use live_socket::BrowserLiveSocket;
#[cfg(not(target_arch = "wasm32"))]
pub use live_socket::NativeLiveSocket;
pub use live_socket::live_path;
