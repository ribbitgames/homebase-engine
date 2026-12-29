use core::fmt;

/// A BLAKE3 digest: of some content, or of a build step and what it read.
///
/// Lore addresses files up to 256 KiB by the BLAKE3 of their bytes, so for those a file's key is
/// the hash Lore already stores.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key([u8; 32]);

impl Key {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Reads 64 hex digits, as Lore and this type's `Display` write them.
    pub fn from_hex(hex: &str) -> Option<Self> {
        blake3::Hash::from_hex(hex)
            .ok()
            .map(|hash| Self(*hash.as_bytes()))
    }

    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(blake3::Hash::from_bytes(self.0).to_hex().as_str())
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hex = blake3::Hash::from_bytes(self.0).to_hex();
        let short = hex.as_str().get(..12).unwrap_or_default();
        write!(formatter, "Key({short})")
    }
}

/// Builds a [`Key`] from a sequence of fields. Every field is length-prefixed, so
/// `("ab", "c")` and `("a", "bc")` never collide.
pub struct KeyBuilder(blake3::Hasher);

impl KeyBuilder {
    /// `domain` separates kinds of key, so a deep key can never equal an early-cutoff key.
    pub fn new(domain: &str) -> Self {
        Self(blake3::Hasher::new_derive_key(domain))
    }

    #[must_use]
    pub fn text(mut self, text: &str) -> Self {
        self.0.update(&(text.len() as u64).to_le_bytes());
        self.0.update(text.as_bytes());
        self
    }

    #[must_use]
    pub fn number(mut self, number: u64) -> Self {
        self.0.update(&number.to_le_bytes());
        self
    }

    #[must_use]
    pub fn key(mut self, key: &Key) -> Self {
        self.0.update(key.as_bytes());
        self
    }

    pub fn finish(&self) -> Key {
        Key(*self.0.finalize().as_bytes())
    }
}
