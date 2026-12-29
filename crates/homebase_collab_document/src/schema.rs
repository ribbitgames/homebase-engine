//! The layout of a scene inside the yrs document.
//!
//! ```text
//! Doc
//! └── "entities": Map<CrdtEntityId, Entity>
//!     └── Entity: Map
//!         └── "components": Map<type-path, Patch>
//!             └── Patch: Map<field-name, Any>
//! ```
//!
//! A patch stores only the fields that were set: readers start from the type's defaults and
//! apply the patch on top, as BSN does. Each field is its own map entry, so concurrent edits to
//! different fields merge, and concurrent edits to one field resolve to the same value on every
//! peer.
//!
//! Type paths are keys in saved documents. A component's path must never change once a
//! document holds it, which is why Homebase's components pin theirs with `#[type_path]`.

/// Root map holding every entity, keyed by [`crate::CrdtEntityId`].
pub const ENTITIES: &str = "entities";

/// Per-entity sub-map: component type path to patch.
pub const COMPONENTS: &str = "components";
