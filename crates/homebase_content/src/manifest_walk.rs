//! What a manifest blob names, so the store can keep every blob a played branch needs
//! (game engine decision 97).

use crate::codec::{Reader, decode, decode_table};
use crate::manifest::{ASSETS_MAGIC, DIRECTORY_MAGIC, INDEX_MAGIC, ROOT_MAGIC};
use crate::{DecodeError, Key};

/// The keys one blob of a manifest tree names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ManifestNode {
    /// Further blobs of the tree, to read in turn.
    pub children: Vec<Key>,
    /// Converted assets: the tree's leaves, never read to walk it.
    pub assets: Vec<Key>,
}

/// What the manifest blob `bytes` names: a root names its chunks, a split directory's index names
/// the chunks below it, and a directory's or a GUID shard's chunk names assets.
///
/// # Errors
///
/// The blob is no manifest blob this version knows, so a walk cannot tell what it keeps alive
/// and must stop rather than let a sweep take what it names.
pub fn manifest_node(bytes: &[u8]) -> Result<ManifestNode, DecodeError> {
    let magic = bytes.get(..8).ok_or(DecodeError::Truncated)?;
    if magic == ROOT_MAGIC.as_slice() {
        let mut reader = Reader::new(bytes);
        reader.take(8)?;
        let directories = decode_table(&mut reader)?;
        let shards = decode_table(&mut reader)?;
        return Ok(ManifestNode {
            children: directories
                .into_values()
                .chain(shards.into_values())
                .collect(),
            assets: Vec::new(),
        });
    }
    if magic == INDEX_MAGIC.as_slice() {
        return Ok(ManifestNode {
            children: decode(INDEX_MAGIC, bytes)?.into_values().collect(),
            assets: Vec::new(),
        });
    }
    for leaves in [DIRECTORY_MAGIC, ASSETS_MAGIC] {
        if magic == leaves.as_slice() {
            return Ok(ManifestNode {
                children: Vec::new(),
                assets: decode(leaves, bytes)?.into_values().collect(),
            });
        }
    }
    Err(DecodeError::WrongMagic)
}

#[cfg(test)]
mod tests {
    use alloc::collections::BTreeSet;
    use std::collections::HashMap;

    use super::manifest_node;
    use crate::{AssetGuid, DecodeError, Key, ManifestBuilder};

    #[test]
    fn a_walk_from_the_root_finds_every_blob() {
        let mut builder = ManifestBuilder::default();
        let rock = Key::of_bytes(b"rock");
        let water = Key::of_bytes(b"water");
        let mip = Key::of_bytes(b"rock, 2048");
        builder.insert("textures/rock.ktx2", rock);
        builder.insert("shaders/water.wgsl", water);
        let guid: AssetGuid = "0b6f2d4e-0000-5000-8000-000000000000".parse().unwrap();
        builder.insert_asset(guid, rock);
        builder.insert_high_mip(guid, 2048, mip);
        let packed = builder.finish();
        let blobs: HashMap<Key, &[u8]> = packed
            .blobs
            .iter()
            .map(|blob| (Key::of_bytes(blob), blob.as_ref()))
            .collect();

        let mut nodes = BTreeSet::new();
        let mut assets = BTreeSet::new();
        let mut next = vec![packed.root];
        while let Some(key) = next.pop() {
            nodes.insert(key);
            let node = manifest_node(blobs.get(&key).unwrap()).unwrap();
            next.extend(node.children);
            assets.extend(node.assets);
        }
        assert_eq!(nodes, blobs.keys().copied().collect(), "every chunk, once");
        assert_eq!(assets, BTreeSet::from([rock, water, mip]));
    }

    #[test]
    fn a_walk_goes_through_a_split_directory_s_index() {
        let mut builder = ManifestBuilder::default();
        let files: BTreeSet<Key> = (0..5000_u32)
            .map(|number| {
                let key = Key::of_bytes(&number.to_le_bytes());
                builder.insert(&format!("textures/{number}.ktx2"), key);
                key
            })
            .collect();
        let packed = builder.finish();
        let blobs: HashMap<Key, &[u8]> = packed
            .blobs
            .iter()
            .map(|blob| (Key::of_bytes(blob), blob.as_ref()))
            .collect();
        assert!(
            packed
                .blobs
                .iter()
                .any(|blob| blob.starts_with(b"HBDIRX1\0")),
            "the directory is split"
        );

        let mut nodes = BTreeSet::new();
        let mut assets = BTreeSet::new();
        let mut next = vec![packed.root];
        while let Some(key) = next.pop() {
            nodes.insert(key);
            let node = manifest_node(blobs.get(&key).unwrap()).unwrap();
            next.extend(node.children);
            assets.extend(node.assets);
        }
        assert_eq!(nodes, blobs.keys().copied().collect(), "every chunk, once");
        assert_eq!(assets, files, "every file under the index");
    }

    #[test]
    fn an_unknown_blob_stops_the_walk() {
        assert_eq!(
            manifest_node(b"KTX 20\xbb\r\n"),
            Err(DecodeError::WrongMagic)
        );
        assert_eq!(manifest_node(b"HB"), Err(DecodeError::Truncated));
    }
}
