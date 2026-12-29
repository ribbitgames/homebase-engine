//! The `mesh.meshlets` rule: a GLB becomes Bevy meshlet meshes, the same bytes on every run,
//! and a second build, even in a new process through the folder store, converts nothing unless
//! the output's blob is gone.

#![cfg(feature = "meshlet")]

#[cfg(test)]
mod tests {
    extern crate alloc;

    use alloc::sync::Arc;

    use bytesize::ByteSize;
    use homebase_converters_engine::{
        Build, CachedStore, FolderStore, MemoryStore, Rules, Snapshot, Store as _,
    };
    use homebase_converters_meshes::{MeshletMeshes, MeshletOutcome, split_meshlets};

    /// Bevy's `.meshlet_mesh` magic number, little-endian, first in every file.
    const MESHLET_FILE_MAGIC: u64 = 1_717_551_717_668;
    const GRID: u32 = 24;

    /// A flat grid of `GRID`² quads as a GLB with positions, normals, UVs and indices.
    fn grid_glb() -> Vec<u8> {
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut uvs = Vec::new();
        for z in 0..=GRID {
            for x in 0..=GRID {
                let (u, v) = (
                    f32::from(u16::try_from(x).unwrap()),
                    f32::from(u16::try_from(z).unwrap()),
                );
                positions.extend([u * 0.1, 0.0, v * 0.1]);
                normals.extend([0.0_f32, 1.0, 0.0]);
                uvs.extend([u / 24.0, v / 24.0]);
            }
        }
        let mut indices = Vec::new();
        for z in 0..GRID {
            for x in 0..GRID {
                let corner = z * (GRID + 1) + x;
                let below = corner + GRID + 1;
                indices.extend([corner, below, corner + 1, corner + 1, below, below + 1]);
            }
        }
        let vertices = (GRID + 1) * (GRID + 1);
        let mut binary = Vec::new();
        let mut views = Vec::new();
        for part in [
            bytes_of(&positions),
            bytes_of(&normals),
            bytes_of(&uvs),
            indices
                .iter()
                .flat_map(|index| index.to_le_bytes())
                .collect(),
        ] {
            views.push(format!(
                r#"{{"buffer":0,"byteOffset":{},"byteLength":{}}}"#,
                binary.len(),
                part.len()
            ));
            binary.extend(part);
        }
        let extent = f32::from(u16::try_from(GRID).unwrap()) * 0.1;
        let json = format!(
            r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{}}}],"bufferViews":[{}],"accessors":[{{"bufferView":0,"componentType":5126,"count":{vertices},"type":"VEC3","min":[0,0,0],"max":[{extent},0,{extent}]}},{{"bufferView":1,"componentType":5126,"count":{vertices},"type":"VEC3"}},{{"bufferView":2,"componentType":5126,"count":{vertices},"type":"VEC2"}},{{"bufferView":3,"componentType":5125,"count":{},"type":"SCALAR"}}],"meshes":[{{"primitives":[{{"attributes":{{"POSITION":0,"NORMAL":1,"TEXCOORD_0":2}},"indices":3}}]}}]}}"#,
            binary.len(),
            views.join(","),
            indices.len(),
        );
        glb(json.into_bytes(), binary)
    }

    fn bytes_of(values: &[f32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    }

    fn glb(mut json: Vec<u8>, mut binary: Vec<u8>) -> Vec<u8> {
        json.resize(json.len().next_multiple_of(4), b' ');
        binary.resize(binary.len().next_multiple_of(4), 0);
        let length = 12 + 8 + json.len() + 8 + binary.len();
        let mut file = Vec::with_capacity(length);
        file.extend(b"glTF");
        file.extend(2_u32.to_le_bytes());
        file.extend(u32::try_from(length).unwrap().to_le_bytes());
        file.extend(u32::try_from(json.len()).unwrap().to_le_bytes());
        file.extend(b"JSON");
        file.extend(json);
        file.extend(u32::try_from(binary.len()).unwrap().to_le_bytes());
        file.extend(b"BIN\0");
        file.extend(binary);
        file
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_glb_becomes_meshlet_meshes_once_and_the_same_every_time() {
        let path = "meshes/grid.glb";
        let source = Arc::new(Snapshot::default().with(path, grid_glb()));
        let rules = || Rules::default().with(MeshletMeshes::default());
        let task = MeshletMeshes::task(path);

        let store = Arc::new(MemoryStore::default());
        let first = Build::new(source.clone(), store.clone(), rules(), 2);
        let made = first.resolve(task.clone()).await.unwrap();
        assert_eq!(first.statistics().runs(MeshletMeshes::NAME), 1);

        let bytes = store.get(&made.output).await.unwrap();
        let primitives = split_meshlets(bytes).unwrap();
        assert_eq!(primitives.len(), 1);
        let MeshletOutcome::Converted(meshlet) = &primitives[0].outcome else {
            panic!("the grid was skipped: {:?}", primitives[0].outcome);
        };
        assert_eq!(
            u64::from_le_bytes(meshlet[..8].try_into().unwrap()),
            MESHLET_FILE_MAGIC,
            "a primitive is a .meshlet_mesh file Bevy's loader reads"
        );

        let second = Build::new(source.clone(), store.clone(), rules(), 2);
        assert_eq!(second.resolve(task.clone()).await.unwrap(), made);
        assert_eq!(second.statistics().runs(MeshletMeshes::NAME), 0);
        assert_eq!(second.statistics().deep_hits(MeshletMeshes::NAME), 1);
        assert_eq!(second.statistics().files_read, 0);

        let elsewhere = Build::new(source, Arc::new(MemoryStore::default()), rules(), 1);
        assert_eq!(
            elsewhere.resolve(task).await.unwrap().output,
            made.output,
            "another worker converts to the same bytes"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_folder_store_finds_a_conversion_from_an_earlier_process() {
        let folder =
            std::env::temp_dir().join(format!("homebase-meshlet-store-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&folder));
        let path = "meshes/grid.glb";
        let source = Arc::new(Snapshot::default().with(path, grid_glb()));
        let rules = Rules::default().with(MeshletMeshes::default());

        let first_store = Arc::new(CachedStore::new(
            Arc::new(FolderStore::new(&folder)),
            &rules,
            ByteSize::mib(64),
        ));
        let first = Build::new(source.clone(), first_store.clone(), rules.clone(), 1);
        let made = first.resolve(MeshletMeshes::task(path)).await.unwrap();
        let flushed = first_store.flush().await.unwrap();
        assert_eq!((flushed.blobs, flushed.traces), (1, 1));

        let second_store = Arc::new(CachedStore::new(
            Arc::new(FolderStore::new(&folder)),
            &rules,
            ByteSize::mib(64),
        ));
        let (source_again, rules_again) = (source.clone(), rules.clone());
        let second = Build::new(source, second_store.clone(), rules, 1);
        assert_eq!(
            second.resolve(MeshletMeshes::task(path)).await.unwrap(),
            made
        );
        assert_eq!(second.statistics().runs(MeshletMeshes::NAME), 0);
        let bytes = second_store.get(&made.output).await.unwrap();

        // A swept blob leaves its trace behind: the deep key still finds the step, and fetching
        // its output converts it again to the same bytes.
        std::fs::remove_dir_all(folder.join("content")).unwrap();
        let third_store = Arc::new(CachedStore::new(
            Arc::new(FolderStore::new(&folder)),
            &rules_again,
            ByteSize::mib(64),
        ));
        let third = Build::new(source_again, third_store, rules_again, 1);
        let task = MeshletMeshes::task(path);
        let found = third.resolve(task.clone()).await.unwrap();
        assert_eq!(third.statistics().deep_hits(MeshletMeshes::NAME), 1);
        assert_eq!(third.fetch(&task, found).await.unwrap(), bytes);
        assert_eq!(third.statistics().reconverted(MeshletMeshes::NAME), 1);
        drop(std::fs::remove_dir_all(&folder));
    }
}
