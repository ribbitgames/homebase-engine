//! A reflected component survives a trip through the document, and two peers that edit the
//! same scene concurrently end up identical, keeping every edit that can be kept.

#[cfg(test)]
mod tests {
    extern crate alloc;

    use alloc::sync::Arc;
    use std::collections::HashMap;

    use bevy_reflect::{FromReflect, PartialReflect, Reflect, TypePath, TypeRegistry, Typed};
    use homebase_collab_document::reflect_bridge::{
        component_to_patch, patch_to_reflect, value_to_any,
    };
    use homebase_collab_document::{Any, CrdtEntityId, EditSource, SceneDoc};
    use parking_lot::Mutex;

    #[derive(Reflect, Debug, Clone, PartialEq)]
    struct V3 {
        x: f32,
        y: f32,
        z: f32,
    }

    /// Its top-level fields become separate registers.
    #[derive(Reflect, Debug, Clone, PartialEq)]
    struct Xform {
        translation: V3,
        scale: f32,
    }

    /// Stored whole, under the reserved value key.
    #[derive(Reflect, Debug, Clone, PartialEq)]
    enum Surface {
        Concrete,
        Painted { roughness: f32, metallic: bool },
    }

    fn patch(value: &dyn PartialReflect) -> HashMap<String, Any> {
        component_to_patch(value)
            .expect("encode patch")
            .into_iter()
            .collect()
    }

    fn read_xform(doc: &SceneDoc, id: &CrdtEntityId) -> Xform {
        let fields = doc
            .component(id, Xform::type_path())
            .expect("component present");
        let dynamic =
            patch_to_reflect(Xform::type_info(), &fields, &TypeRegistry::new()).expect("decode");
        Xform::from_reflect(dynamic.as_ref()).expect("from_reflect")
    }

    fn sync_one_way(from: &SceneDoc, into: &SceneDoc) {
        into.merge_from(from).expect("merge");
    }

    fn xform(translation: V3, scale: f32) -> Xform {
        Xform { translation, scale }
    }

    fn v(x: f32, y: f32, z: f32) -> V3 {
        V3 { x, y, z }
    }

    /// Two peers that both hold `e1` with an `Xform`.
    fn two_peers() -> (SceneDoc, SceneDoc, CrdtEntityId) {
        let e = CrdtEntityId::from("e1");
        let a = SceneDoc::with_client_id(1);
        a.insert_entity(
            &e,
            [(
                Xform::type_path().to_owned(),
                patch(&xform(v(0.0, 0.0, 0.0), 1.0)),
            )],
            EditSource::Local,
        );
        let b = SceneDoc::with_client_id(2);
        sync_one_way(&a, &b);
        (a, b, e)
    }

    #[test]
    fn struct_round_trips_through_patch() {
        let value = xform(v(1.0, -2.0, 3.5), 2.5);
        let fields = patch(&value);
        assert_eq!(fields.len(), 2, "one register per top-level field");
        let dynamic =
            patch_to_reflect(Xform::type_info(), &fields, &TypeRegistry::new()).expect("decode");
        let restored = Xform::from_reflect(dynamic.as_ref()).expect("from_reflect");
        assert_eq!(restored, value, "the struct survives");
    }

    #[test]
    fn enum_variants_round_trip() {
        for value in [
            Surface::Concrete,
            Surface::Painted {
                roughness: 0.4,
                metallic: true,
            },
        ] {
            let fields = patch(&value);
            assert_eq!(fields.len(), 1, "an enum is one register");
            let dynamic = patch_to_reflect(Surface::type_info(), &fields, &TypeRegistry::new())
                .expect("decode");
            let restored = Surface::from_reflect(dynamic.as_ref()).expect("from_reflect");
            assert_eq!(restored, value, "the variant survives");
        }
    }

    #[test]
    fn concurrent_edits_to_different_fields_merge() {
        let (a, b, e) = two_peers();
        let moved = v(9.0, 9.0, 9.0);
        a.set_fields(
            &e,
            Xform::type_path(),
            [("translation".to_owned(), value_to_any(&moved).expect("any"))],
            EditSource::Local,
        );
        b.set_fields(
            &e,
            Xform::type_path(),
            [("scale".to_owned(), value_to_any(&5.0f32).expect("any"))],
            EditSource::Local,
        );
        sync_one_way(&a, &b);
        sync_one_way(&b, &a);

        let xa = read_xform(&a, &e);
        assert_eq!(xa, read_xform(&b, &e), "peers converge");
        assert_eq!(xa.translation, moved, "A's edit survived");
        assert!((xa.scale - 5.0).abs() < f32::EPSILON, "B's edit survived");
    }

    #[test]
    fn concurrent_edits_to_same_field_converge() {
        let (a, b, e) = two_peers();
        for (peer, scale) in [(&a, 2.0f32), (&b, 3.0f32)] {
            peer.set_fields(
                &e,
                Xform::type_path(),
                [("scale".to_owned(), value_to_any(&scale).expect("any"))],
                EditSource::Local,
            );
        }
        sync_one_way(&a, &b);
        sync_one_way(&b, &a);
        assert_eq!(
            read_xform(&a, &e),
            read_xform(&b, &e),
            "one value wins everywhere"
        );
    }

    #[test]
    fn an_edit_never_brings_back_a_deleted_entity() {
        let (a, b, e) = two_peers();
        a.remove_entity(&e, EditSource::Local);
        b.set_fields(
            &e,
            Xform::type_path(),
            [("scale".to_owned(), value_to_any(&4.0f32).expect("any"))],
            EditSource::Local,
        );
        sync_one_way(&a, &b);
        sync_one_way(&b, &a);
        assert!(!a.contains(&e), "deleted on A");
        assert!(!b.contains(&e), "deleted on B");
        // Editing after the deletion arrived does nothing.
        b.set_fields(
            &e,
            Xform::type_path(),
            [("scale".to_owned(), value_to_any(&6.0f32).expect("any"))],
            EditSource::Local,
        );
        assert!(!b.contains(&e), "still deleted");
    }

    #[test]
    fn a_fork_merges_back() {
        let (main, _, e) = two_peers();
        let branch = SceneDoc::from_state(&main.encode_full_update()).expect("fork");
        assert_ne!(
            branch.client_id(),
            main.client_id(),
            "the fork edits as its own peer"
        );

        let added = branch.mint_id();
        branch.insert_entity(
            &added,
            [(
                Xform::type_path().to_owned(),
                patch(&xform(v(1.0, 1.0, 1.0), 1.0)),
            )],
            EditSource::Local,
        );
        main.set_fields(
            &e,
            Xform::type_path(),
            [("scale".to_owned(), value_to_any(&7.0f32).expect("any"))],
            EditSource::Local,
        );
        main.merge_from(&branch).expect("merge");

        assert!(main.contains(&added), "the branch's item reached main");
        assert!(
            (read_xform(&main, &e).scale - 7.0).abs() < f32::EPSILON,
            "main's own edit stayed"
        );
    }

    #[test]
    fn observers_see_local_and_remote_edits_apart() {
        let (a, b, e) = two_peers();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = seen.clone();
        let _subscription = b
            .observe_updates(move |_, source| record.lock().push(source))
            .expect("observe");
        a.set_fields(
            &e,
            Xform::type_path(),
            [("scale".to_owned(), value_to_any(&2.0f32).expect("any"))],
            EditSource::Local,
        );
        sync_one_way(&a, &b);
        b.remove_entity(&e, EditSource::Local);
        assert_eq!(
            *seen.lock(),
            vec![Some(EditSource::Remote), Some(EditSource::Local)],
            "each update says where it came from"
        );
    }
}
