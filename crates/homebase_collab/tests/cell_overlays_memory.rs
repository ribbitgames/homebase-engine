//! Cell overlays at open-world size: five live edits in a 100,000-entity, 100-cell world hold
//! only the edited cells' documents, and what they hold does not grow with the world (decision
//! 92; docs/architecture/game-pipeline/live-editing.md).
//!
//! One test per file: the allocator counts every thread, so a test beside it would be counted.

#[cfg(test)]
mod tests {
    extern crate alloc;

    use alloc::collections::BTreeMap;
    use std::alloc::System;

    use homebase_collab::cell_sync::Cell;
    use homebase_collab::{CellOverlay, CellOverlays, EditSource};
    use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
    use uuid::Uuid;

    #[global_allocator]
    static ALLOCATOR: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

    const CELLS_PER_SIDE: i32 = 10;

    /// Bytes allocated and not yet freed since `region` began.
    fn held(region: &Region<'_, System>) -> isize {
        let change = region.change();
        let allocated = change.bytes_allocated + change.bytes_reallocated.max(0).unsigned_abs();
        let freed = change.bytes_deallocated + change.bytes_reallocated.min(0).unsigned_abs();
        isize::try_from(allocated).unwrap_or(isize::MAX)
            - isize::try_from(freed).unwrap_or(isize::MAX)
    }

    /// A world of `entities` spread evenly over 100 cells, as GUIDs by cell: the converted cell
    /// archives, which live edits never copy.
    fn world(entities: u32) -> BTreeMap<Cell, Vec<Uuid>> {
        let mut cells: BTreeMap<Cell, Vec<Uuid>> = BTreeMap::new();
        for number in 0..entities {
            let index = i32::try_from(number % 100).unwrap_or_default();
            cells
                .entry([index % CELLS_PER_SIDE, index / CELLS_PER_SIDE])
                .or_default()
                .push(Uuid::from_u128(u128::from(number)));
        }
        cells
    }

    /// Five edits in four cells: two moves in one cell, a light change, a delete and a new
    /// entity. Returns the bytes the overlays hold after.
    fn edit_five(world: &BTreeMap<Cell, Vec<Uuid>>, overlays: &mut CellOverlays<Cell>) -> isize {
        let pick = |cell: Cell, index: usize| {
            world
                .get(&cell)
                .and_then(|guids| guids.get(index))
                .copied()
                .unwrap_or_default()
        };
        let region = Region::new(ALLOCATOR);
        for (cell, index) in [([3, 0], 5), ([3, 0], 9)] {
            overlays.edit(cell).set_fields(
                pick(cell, index),
                [("translation", "[1.0,2.0,3.0]".to_owned())],
                EditSource::Local,
            );
        }
        overlays.edit([7, 1]).set_fields(
            pick([7, 1], 0),
            [(
                "light",
                r#"{"kind":"point","colour":[1,0.5,0],"watts":60}"#.to_owned(),
            )],
            EditSource::Local,
        );
        overlays
            .edit([2, 4])
            .delete_entity(pick([2, 4], 3), EditSource::Local);
        overlays.edit([9, 9]).add_entity(
            Uuid::from_u128(u128::MAX),
            [
                ("name", "\"crate\"".to_owned()),
                ("translation", "[95.0,0.0,95.0]".to_owned()),
            ],
            EditSource::Local,
        );
        held(&region)
    }

    #[test]
    fn five_edits_in_a_hundred_thousand_entity_world_hold_only_their_cells() {
        let small = world(1_000);
        let large = world(100_000);
        assert_eq!(large.len(), 100, "100 cells");
        assert_eq!(
            large.values().map(Vec::len).sum::<usize>(),
            100_000,
            "100,000 entities"
        );

        let mut small_overlays = CellOverlays::default();
        let small_bytes = edit_five(&small, &mut small_overlays);
        let mut overlays = CellOverlays::default();
        let bytes = edit_five(&large, &mut overlays);

        assert_eq!(
            overlays.len(),
            4,
            "only the four edited cells have a document"
        );
        let touched: usize = overlays
            .iter()
            .map(|(_, overlay)| overlay.edits().len())
            .sum();
        assert_eq!(touched, 5, "the documents hold the five edited entities");
        let saved: usize = overlays
            .iter()
            .map(|(_, overlay)| overlay.encode_full_update().len())
            .sum();
        println!(
            "5 edits in 4 of 100 cells hold {bytes} bytes over a 100,000-entity world, \
             {small_bytes} over a 1,000-entity one; saved, {saved} bytes"
        );
        assert!(
            bytes < 32 * 1024,
            "live edits hold {bytes} bytes, past 32 KiB"
        );
        assert!(
            bytes.abs_diff(small_bytes) < 1024,
            "what live edits hold does not grow with the world"
        );
        assert!(saved < 1024, "the four saved documents are {saved} bytes");

        let region = Region::new(ALLOCATOR);
        for cell in [[3, 0], [7, 1], [2, 4], [9, 9]] {
            overlays.drop_cell(&cell);
        }
        assert!(overlays.is_empty(), "unloaded cells hold no document");
        assert!(
            held(&region) <= -(bytes / 2),
            "dropping the documents gives their memory back"
        );
    }

    /// For the docs: one document mirroring every entity, as decision 92 rejects. Run with
    /// `cargo nextest run -p homebase_collab --release --test cell_overlays_memory
    /// --run-ignored only --no-capture`.
    #[test]
    #[ignore = "a measurement for the docs, seconds in release"]
    fn one_document_for_the_whole_world_for_comparison() {
        let large = world(100_000);
        let region = Region::new(ALLOCATOR);
        let whole = CellOverlay::new();
        for guids in large.values() {
            for guid in guids {
                whole.add_entity(
                    *guid,
                    [("translation", "[1.0,2.0,3.0]".to_owned())],
                    EditSource::Local,
                );
            }
        }
        println!(
            "one document mirroring 100,000 entities, one field each, holds {} bytes, saves \
             as {}",
            held(&region),
            whole.encode_full_update().len()
        );
    }
}
