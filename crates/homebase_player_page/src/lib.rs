//! What the page around a game asks of it, in a browser: to pause while feedback is captured, and where
//! its camera is. The page owns the keys, the picture (the canvas) and everything shown. See
//! docs/architecture/feedback-captures.md.

#[cfg(target_arch = "wasm32")]
mod page;

#[cfg(target_arch = "wasm32")]
pub use page::{PagePlugin, feedback_pause, start_camera};
