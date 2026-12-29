//! The folder store keeps blobs where object storage would, under `content/ab/cd/`, and its
//! sweep forgets old blobs and traces as the shared store's does.

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use homebase_content::Key;
    use homebase_content::{RowOutcome, SharedStore as _, StepName, SweepPolicy, TraceRow};
    use homebase_converters_engine::FolderStore;

    #[tokio::test]
    async fn blobs_fan_out_and_a_sweep_forgets_what_is_old() {
        let folder =
            std::env::temp_dir().join(format!("homebase-folder-store-{}", std::process::id()));
        drop(std::fs::remove_dir_all(&folder));
        let store = FolderStore::new(&folder);
        let grid = StepName {
            rule: "mesh.meshlets".to_owned(),
            argument: "meshes/grid.glb".to_owned(),
        };
        let bytes = Bytes::from_static(b"converted");
        let hash = Key::of_bytes(&bytes);
        store.put_blobs(vec![bytes.clone()]).await.unwrap();
        let hex = hash.to_string();
        let (first, second) = (hex.get(..2).unwrap(), hex.get(2..4).unwrap());
        let path = folder.join("content").join(first).join(second).join(&hex);
        assert!(path.is_file());
        store
            .record_traces(vec![TraceRow {
                rule: "mesh.meshlets".to_owned(),
                argument: "meshes/grid.glb".to_owned(),
                deep_key: Key::of_bytes(b"deep"),
                outcome: RowOutcome::Made(hash),
                dependencies: Vec::new(),
            }])
            .await
            .unwrap();
        assert_eq!(store.get_blob(hash).await, Some(bytes));
        assert_eq!(store.traces_of(vec![grid.clone()]).await.unwrap().len(), 1);
        let other = StepName {
            rule: "mesh.meshlets".to_owned(),
            argument: "meshes/other.glb".to_owned(),
        };
        assert_eq!(
            store.traces_of(vec![other]).await.unwrap().len(),
            0,
            "only the steps asked for"
        );

        let kept = store.sweep(SweepPolicy::default()).await.unwrap();
        assert_eq!(
            (kept.blobs, kept.traces),
            (0, 0),
            "nothing is a day old yet"
        );

        let everything = SweepPolicy {
            unused_days: 0,
            trace_days: 0,
            batch: 10,
        };
        let swept = store.sweep(everything).await.unwrap();
        assert_eq!((swept.blobs, swept.traces), (1, 1));
        assert_eq!(store.get_blob(hash).await, None);
        assert_eq!(store.traces_of(vec![grid.clone()]).await.unwrap().len(), 0);
        drop(std::fs::remove_dir_all(&folder));
    }
}
