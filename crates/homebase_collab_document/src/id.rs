//! Stable collaborative identity for scene entities.

use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

/// A globally-unique, stable identity for a scene entity inside the CRDT
/// document.
///
/// This is deliberately *not* Bevy's `Entity` (which is a per-process
/// generational index, meaningless across peers) and *not* BSN's `Name` (which
/// is a user-facing label that may collide or change). It is the key under
/// which an entity lives in the `entities` map of the document, and it must be
/// identical on every peer for the same logical object.
///
/// Two flavours are produced:
/// - *named* ids (`CrdtEntityId::named("floor")`) for the deterministic seed
///   scene, so every peer that seeds from the same code agrees on them;
/// - *generated* ids ([`IdGenerator::next`]) for entities created at runtime,
///   namespaced by the document's `client_id` so concurrent peers never clash.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CrdtEntityId(String);

impl CrdtEntityId {
    /// A stable, human-meaningful id — use for seeded/deterministic entities.
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// Borrow the underlying string (this is the document map key).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume into the owned key string.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl From<String> for CrdtEntityId {
    fn from(value: String) -> Self {
        Self(value)
    }
}

impl From<&str> for CrdtEntityId {
    fn from(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Display for CrdtEntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for CrdtEntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CrdtEntityId({:?})", self.0)
    }
}

/// Mints [`CrdtEntityId`]s that are unique across peers without coordination.
///
/// Ids are `e{client_id:x}-{n}`: the `client_id` namespace (the yrs document's
/// random client id) guarantees two peers never generate the same id, and the
/// monotonic `n` keeps them unique within a peer. Cheap, dependency-free, and
/// good enough — we do not need the full 128 bits of a UUID here.
#[derive(Debug)]
pub struct IdGenerator {
    client_id: u64,
    next: AtomicU64,
}

impl IdGenerator {
    /// Create a generator namespaced by a document's client id.
    #[must_use]
    pub const fn new(client_id: u64) -> Self {
        Self {
            client_id,
            next: AtomicU64::new(0),
        }
    }

    /// Mint the next unique id. Takes `&self` so the whole document API can be
    /// `&self` (yrs is interior-mutable); the counter is atomic.
    pub fn mint(&self) -> CrdtEntityId {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        CrdtEntityId(format!("e{:x}-{n}", self.client_id))
    }
}
