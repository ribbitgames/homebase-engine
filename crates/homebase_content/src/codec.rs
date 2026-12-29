use foldhash::HashMap;

use crate::Key;

/// Why a manifest blob could not be read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DecodeError {
    #[error("not a manifest of this kind")]
    WrongMagic,
    #[error("the manifest ends early")]
    Truncated,
    #[error("a name in the manifest is not UTF-8")]
    NotUtf8,
    #[error("the manifest names something twice")]
    Duplicate,
    #[error("an index of the manifest mixes prefixes of different lengths")]
    UnevenIndex,
}

/// Writes sorted `(name, key)` entries. Names are front-coded: each stores only what differs from
/// the one before, as a shared length and a suffix, since a directory's names mostly share their
/// start. Lengths are LEB128 varints.
pub fn encode(magic: [u8; 8], entries: &[(&str, Key)]) -> Vec<u8> {
    let mut output = Vec::with_capacity(16 + entries.len() * 48);
    output.extend_from_slice(&magic);
    encode_table(&mut output, entries);
    output
}

/// Appends one table of sorted entries as [`encode`] writes them, without a magic.
pub fn encode_table(output: &mut Vec<u8>, entries: &[(&str, Key)]) {
    write_varint(output, entries.len());
    let mut previous = "";
    for (name, key) in entries {
        let shared = shared_prefix(previous, name);
        let suffix = name.as_bytes().get(shared..).unwrap_or_default();
        write_varint(output, shared);
        write_varint(output, suffix.len());
        output.extend_from_slice(suffix);
        output.extend_from_slice(key.as_bytes());
        previous = name;
    }
}

pub fn decode(magic: [u8; 8], bytes: &[u8]) -> Result<HashMap<Box<str>, Key>, DecodeError> {
    let mut reader = Reader::new(bytes);
    if reader.take(8)? != magic.as_slice() {
        return Err(DecodeError::WrongMagic);
    }
    decode_table(&mut reader)
}

/// Reads one table [`encode_table`] wrote.
pub fn decode_table(reader: &mut Reader<'_>) -> Result<HashMap<Box<str>, Key>, DecodeError> {
    let count = reader.varint()?;
    // Each entry takes at least 34 bytes, so a corrupt count cannot reserve more than the blob.
    let mut entries = HashMap::with_capacity_and_hasher(
        count.min(reader.remaining() / 34),
        foldhash::fast::RandomState::default(),
    );
    let mut name: Vec<u8> = Vec::new();
    for _ in 0..count {
        let shared = reader.varint()?;
        let suffix_length = reader.varint()?;
        if shared > name.len() {
            return Err(DecodeError::Truncated);
        }
        name.truncate(shared);
        name.extend_from_slice(reader.take(suffix_length)?);
        let text = core::str::from_utf8(&name).map_err(|_error| DecodeError::NotUtf8)?;
        let key = reader.key()?;
        entries.insert(Box::from(text), key);
    }
    if entries.len() != count {
        return Err(DecodeError::Duplicate);
    }
    Ok(entries)
}

fn shared_prefix(left: &str, right: &str) -> usize {
    left.bytes()
        .zip(right.bytes())
        .take_while(|(a, b)| a == b)
        .count()
}

pub fn write_varint(output: &mut Vec<u8>, mut value: usize) {
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            output.push(low);
            return;
        }
        output.push(low | 0x80);
    }
}

pub struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    pub const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.at)
    }

    pub fn take(&mut self, length: usize) -> Result<&'a [u8], DecodeError> {
        let end = self.at.checked_add(length).ok_or(DecodeError::Truncated)?;
        let taken = self.bytes.get(self.at..end).ok_or(DecodeError::Truncated)?;
        self.at = end;
        Ok(taken)
    }

    pub fn varint(&mut self) -> Result<usize, DecodeError> {
        let mut value: usize = 0;
        for shift in (0..64).step_by(7) {
            let byte = *self.take(1)?.first().ok_or(DecodeError::Truncated)?;
            value |= usize::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(DecodeError::Truncated)
    }

    pub fn text(&mut self) -> Result<String, DecodeError> {
        let length = self.varint()?;
        let bytes = self.take(length)?;
        String::from_utf8(bytes.to_vec()).map_err(|_error| DecodeError::NotUtf8)
    }

    pub fn key(&mut self) -> Result<Key, DecodeError> {
        let bytes: [u8; 32] = self
            .take(32)?
            .try_into()
            .map_err(|_error| DecodeError::Truncated)?;
        Ok(Key::from_bytes(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::{DecodeError, decode, encode};
    use crate::Key;

    const MAGIC: [u8; 8] = *b"TESTING\0";

    #[test]
    fn round_trips_and_shares_prefixes() {
        let entries = [
            ("rock_albedo.png", Key::of_bytes(b"a")),
            ("rock_normal.png", Key::of_bytes(b"b")),
            ("sand.png", Key::of_bytes(b"c")),
        ];
        let bytes = encode(MAGIC, &entries);
        let names: usize = entries.iter().map(|(name, _)| name.len()).sum();
        assert!(bytes.len() < 8 + 1 + 3 * 34 + names, "prefixes are shared");
        let decoded = decode(MAGIC, &bytes).unwrap();
        for (name, key) in entries {
            assert_eq!(decoded.get(name), Some(&key));
        }
    }

    #[test]
    fn rejects_truncated_and_foreign_blobs() {
        let bytes = encode(MAGIC, &[("a", Key::of_bytes(b"a"))]);
        assert_eq!(
            decode(MAGIC, bytes.get(..bytes.len() - 1).unwrap()),
            Err(DecodeError::Truncated)
        );
        assert_eq!(decode(*b"OTHERS\0\0", &bytes), Err(DecodeError::WrongMagic));
    }
}
