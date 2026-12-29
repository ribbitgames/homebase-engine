//! Spawns a scene of a Homebase project: each entity file one entity, under the parent its file
//! names, and each scene an entity embeds (a prefab) as that entity's children. Every copy of a
//! mesh gets the same mesh and material handles, so Bevy draws all the copies as one instanced
//! batch.
//!
//! A scene streams in cells (`homebase_project::world`). The player reads its world index,
//! `scenes/<scene>.world.rkyv`, asks for the cells near the camera, or near where the scene
//! starts, and lets go of those far behind; a one-cell scene loads whole. As a cell's archive
//! arrives, everything its asset table names is asked for in one burst: meshes, materials,
//! their textures, prefabs and characters. A cell spawns once the prefabs it places are read;
//! a prefab is a scene too, read whole. Files and cells name assets by GUID, found through
//! [`AssetFiles`]. Published, the archives come from the branch Homebase serves; beside a
//! checkout, the converted source makes them on demand ([`homebase_player_content::CheckoutArchives`]).

use alloc::string::{String, ToString as _};
use alloc::sync::Arc;
use alloc::vec::Vec;
use std::path::PathBuf;

use bevy::asset::{AssetPath, LoadState, RenderAssetUsages, UntypedAssetId};
use bevy::color::LinearRgba;
use bevy::image::{ImageAddressMode, ImageLoaderSettings, ImageSampler, ImageSamplerDescriptor};
use bevy::platform::collections::{HashMap, HashSet};
use bevy::prelude::*;
use homebase_content::AssetGuid;
use homebase_content::formats::PlayedAs;
use homebase_player_assets::ConvertedMesh;
use homebase_player_assets::SceneStatistics;
use homebase_player_assets::{
    CellAsset, CharacterAsset, MaterialAsset, ProjectAssetsPlugin, WorldAsset,
};
use homebase_player_content::CONVERTED_SOURCE;
use homebase_player_live::LiveEdits;
use homebase_project::world::{Aabb, cell_name, material_of};
use homebase_project::{
    AssetKind, CameraComponent, CellCoord, CellTable, EntityFile, LightComponent, MaterialFile,
    Overrides, SceneEntities, SceneEntity, SceneFile, WorldIndex, world_path,
};
use uuid::Uuid;

use crate::asset_index::AssetFiles;
use crate::npc::insert_npc;
use crate::probes::BakedProbe;

/// Lumens per watt of a point or spot light as Blender reads it. Cycles gives a light of P watts
/// an intensity of P/4π radiance units per steradian, and a radiance unit is
/// [`NITS_PER_BLENDER_UNIT`] cd/m², so P watts are that many lumens (measured with
/// `tools/import/calibration_project.py`, decision 37). 683 lm/W would assume Blender's units are
/// radiometric at 555 nm, which its renders are not.
const LUMENS_PER_WATT: f32 = NITS_PER_BLENDER_UNIT;
/// Lux per W/m² of a sun as Blender reads it, for the same reason.
const LUX_PER_WATT_PER_SQUARE_METRE: f32 = NITS_PER_BLENDER_UNIT;
/// cd/m² of a Blender radiance of 1: what Blender shows as pixel value 1 at exposure 0, which
/// is Bevy's `Exposure::BLENDER`, EV100 9.7: 1.2 × 2^9.7.
pub const NITS_PER_BLENDER_UNIT: f32 = 998.0;
/// How far light travels inside a transmissive material whose file does not say: a glass wall.
const DEFAULT_THICKNESS_METRES: f32 = 0.01;

/// The scene to spawn, from the project at Bevy's default asset source.
#[derive(Resource, Clone)]
pub struct ProjectScene {
    /// The project's folder, natively: baked probes are read beside it, and the converted
    /// source makes its archives. `None` in the browser, where everything comes through the
    /// asset source.
    pub root: Option<PathBuf>,
    /// The name of the scene, as in `scenes/<name>.scene.json`.
    pub scene: String,
    /// Whether the project was published converted, so it holds the archives and the converted
    /// meshes, and textures and the sky are KTX2 at `converted_path` of their raw path. Beside a
    /// checkout, the archives and meshes come from the `converted://` source, which makes them on
    /// demand, and textures and the sky are read raw.
    pub converted: bool,
}

/// What the scene file says, once read.
#[derive(Resource, Default)]
pub struct SceneSettings {
    /// The scene file.
    pub file: SceneFile,
    /// The scene camera's entity, if the scene names one.
    pub camera: Option<Entity>,
    /// Whether the scene is spawned, so the camera and lights are known.
    pub ready: bool,
}

/// An entity's GUID, which names its file.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct EntityGuid(pub Uuid);

/// An entity of the played scene's own files, not of a prefab it places: the cell whose overlay
/// an edit of it goes to.
#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellMember(pub CellCoord);

/// An entity whose mesh is still loading.
#[derive(Component)]
pub struct PendingMesh(Handle<ConvertedMesh>);

/// A camera entity from the scene, with its lens.
#[derive(Component)]
pub struct SceneCamera {
    /// Horizontal field of view, radians.
    pub horizontal_fov: f32,
    /// Near clip distance.
    pub near: f32,
    /// Far clip distance.
    pub far: f32,
    /// Keys of its path: seconds, translation, rotation.
    pub path: Vec<[f32; 8]>,
}

/// One material per name, shared by every mesh that uses it. A material starts as a placeholder
/// and is filled in once its archive arrives.
#[derive(Resource, Default)]
pub struct Materials {
    by_name: HashMap<String, Handle<StandardMaterial>>,
    /// Each material's archive, by its GUID, asked for once a cell or a mesh names it.
    archives: HashMap<AssetGuid, Handle<MaterialAsset>>,
    pending: Vec<(String, Handle<StandardMaterial>)>,
}

impl Materials {
    /// Asks for the archive of the material `guid`, unless it was asked for already.
    fn ask(
        &mut self,
        guid: AssetGuid,
        files: &AssetFiles,
        assets: &AssetServer,
    ) -> Handle<MaterialAsset> {
        self.archives
            .entry(guid)
            .or_insert_with(|| assets.load(files.played_or_missing(guid, PlayedAs::Material)))
            .clone()
    }

    /// The material a mesh names `name`, its GUID: the one already in use, else a placeholder
    /// filled in from what its file says once its archive arrives.
    pub fn named(
        &mut self,
        name: &str,
        standard_materials: &mut Assets<StandardMaterial>,
        statistics: &mut SceneStatistics,
    ) -> Handle<StandardMaterial> {
        if let Some(handle) = self.by_name.get(name) {
            return handle.clone();
        }
        let handle = standard_materials.add(StandardMaterial::default());
        self.pending.push((name.to_owned(), handle.clone()));
        self.by_name.insert(name.to_owned(), handle.clone());
        statistics.materials += 1;
        handle
    }
}

/// A cell of the played scene.
enum CellState {
    /// Waiting for its archive.
    Loading(Handle<CellAsset>),
    /// Read, waiting for the prefabs it places.
    Read(Arc<SceneEntities>),
    /// Spawned under `entity`, from `base` with the cell's live edits laid over it.
    Spawned {
        entity: Entity,
        base: Arc<SceneEntities>,
    },
}

/// A scene placed as a prefab: its world, then all of its cells, merged.
enum PrefabState {
    World(Handle<WorldAsset>),
    Cells(Vec<(Handle<CellAsset>, Option<SceneEntities>)>),
    Read(Arc<SceneEntities>),
}

/// The played scene's world and cells, and every prefab they place.
#[derive(Resource, Default)]
struct WorldLoading {
    world: Handle<WorldAsset>,
    index: Option<Arc<WorldIndex>>,
    cells: HashMap<CellCoord, CellState>,
    prefabs: HashMap<AssetGuid, PrefabState>,
    /// Every mesh asked for, by GUID, so a mesh is loaded once however many cells place it.
    meshes: HashMap<AssetGuid, Handle<ConvertedMesh>>,
    /// Meshes placed so far, counted once each.
    placed_meshes: HashSet<AssetGuid>,
    /// Textures and characters asked for ahead of need, kept so they stay loaded.
    prefetched: Vec<UntypedHandle>,
    /// The entity every cell spawns under.
    root: Option<Entity>,
    /// When the scene started loading, to log how long reading it took.
    started: Option<bevy::platform::time::Instant>,
}

/// Reads the scene and streams its cells.
pub struct ProjectScenePlugin;

impl Plugin for ProjectScenePlugin {
    fn build(&self, app: &mut App) {
        app.add_plugins(ProjectAssetsPlugin)
            .init_resource::<Materials>()
            .init_resource::<SceneSettings>()
            .init_resource::<SceneStatistics>()
            .init_resource::<WorldLoading>()
            .init_resource::<LiveEdits>()
            .add_systems(Startup, load_world)
            .add_systems(
                Update,
                (
                    read_world,
                    stream_cells,
                    read_cells,
                    follow_live_edits,
                    spawn_cells,
                    attach_meshes,
                    apply_material_files,
                )
                    .chain(),
            );
    }
}

/// Where one of the project's archives plays from: the published project, or beside a checkout
/// the converted source, which makes it on demand.
pub fn archive_path(project: &ProjectScene, path: String) -> AssetPath<'static> {
    let path = AssetPath::from(path);
    if project.converted {
        path
    } else {
        path.with_source(CONVERTED_SOURCE)
    }
}

/// Asks for the played scene's world index, and finds where its assets are.
fn load_world(
    mut commands: Commands<'_, '_>,
    project: Res<'_, ProjectScene>,
    assets: Res<'_, AssetServer>,
    mut loading: ResMut<'_, WorldLoading>,
) {
    loading.started = Some(bevy::platform::time::Instant::now());
    commands.insert_resource(AssetFiles::of(&project));
    loading.world = assets.load(archive_path(&project, world_path(&project.scene)));
}

fn failed(assets: &AssetServer, id: impl Into<UntypedAssetId>) -> bool {
    matches!(assets.get_load_state(id), Some(LoadState::Failed(_)))
}

/// Takes the world index once it arrives: the scene's settings and its cells.
fn read_world(
    mut commands: Commands<'_, '_>,
    project: Res<'_, ProjectScene>,
    assets: Res<'_, AssetServer>,
    worlds: Res<'_, Assets<WorldAsset>>,
    mut loading: ResMut<'_, WorldLoading>,
    mut settings: ResMut<'_, SceneSettings>,
) {
    if loading.index.is_some() {
        return;
    }
    let index = if let Some(WorldAsset(index)) = worlds.get(loading.world.id()).cloned() {
        index
    } else if failed(&assets, loading.world.id()) {
        // A scene that cannot be read still plays, empty and with the default settings.
        warn!(
            "scene {} could not be read, so it has no entities",
            project.scene
        );
        WorldIndex::default()
    } else {
        return;
    };
    for problem in &index.problems {
        warn!("scene {}: {problem}", project.scene);
    }
    settings.file = index.settings.clone();
    loading.root = Some(
        commands
            .spawn((
                Name::new(project.scene.clone()),
                Transform::default(),
                Visibility::default(),
            ))
            .id(),
    );
    if index.cells.is_empty() {
        settings.ready = true;
    }
    loading.index = Some(Arc::new(index));
}

/// How far a point is from a cell's box, across the ground.
fn ground_distance(point: Vec3, bounds: &Aabb) -> f32 {
    let dx = (bounds.min[0] - point.x)
        .max(point.x - bounds.max[0])
        .max(0.0);
    let dz = (bounds.min[2] - point.z)
        .max(point.z - bounds.max[2])
        .max(0.0);
    dx.hypot(dz)
}

/// Asks for the cells near the camera, or near where the scene starts until a camera is
/// placed, and lets go of those far behind. A scene of one cell loads it whole.
fn stream_cells(
    mut commands: Commands<'_, '_>,
    project: Res<'_, ProjectScene>,
    assets: Res<'_, AssetServer>,
    cameras: Query<'_, '_, &GlobalTransform, With<Camera3d>>,
    mut loading: ResMut<'_, WorldLoading>,
) {
    let Some(index) = loading.index.clone() else {
        return;
    };
    let focus = cameras.iter().next().map_or_else(
        || Vec3::from_array(index.start),
        GlobalTransform::translation,
    );
    let reach = index
        .settings
        .cell_metres
        .filter(|metres| *metres > 0.0)
        .unwrap_or(f32::INFINITY);
    for cell in &index.cells {
        let distance = ground_distance(focus, &cell.bounds);
        if distance <= reach && !loading.cells.contains_key(&cell.coord) {
            let handle = assets.load(archive_path(&project, cell.archive.clone()));
            loading.cells.insert(cell.coord, CellState::Loading(handle));
        } else if distance > reach * 1.5
            && let Some(CellState::Spawned { entity, .. }) = loading.cells.get(&cell.coord)
        {
            commands.entity(*entity).despawn();
            loading.cells.remove(&cell.coord);
        }
    }
}

/// Asks at once for everything a cell's table names, by GUID: meshes, materials, their
/// textures, prefabs and characters, so nothing waits for what names it. In the browser each
/// GUID is a key in the branch's manifest, so the burst is one round of fetches.
fn prefetch(
    table: &CellTable,
    files: &AssetFiles,
    assets: &AssetServer,
    materials: &mut Materials,
    loading: &mut WorldLoading,
) {
    for (asset, kind) in table.assets.iter().copied().zip(&table.kinds) {
        match kind {
            AssetKind::Mesh => {
                loading
                    .meshes
                    .entry(asset)
                    .or_insert_with(|| assets.load(files.played_or_missing(asset, PlayedAs::Mesh)));
            }
            AssetKind::Material => {
                materials.ask(asset, files, assets);
            }
            AssetKind::ColourTexture | AssetKind::DataTexture => {
                let srgb = *kind == AssetKind::ColourTexture;
                let texture = load_texture(assets, files, asset, srgb);
                loading.prefetched.push(texture.untyped());
            }
            AssetKind::Prefab => {
                if !loading.prefabs.contains_key(&asset) {
                    let world = assets.load(files.played_or_missing(asset, PlayedAs::Prefab));
                    loading.prefabs.insert(asset, PrefabState::World(world));
                }
            }
            AssetKind::Character => {
                let character: Handle<CharacterAsset> =
                    assets.load(files.played_or_missing(asset, PlayedAs::Character));
                loading.prefetched.push(character.untyped());
            }
        }
    }
}

/// A cell's entities once its archive is read, its problems told and its assets asked for.
fn take_cell(
    handle: &Handle<CellAsset>,
    cells: &Assets<CellAsset>,
    assets: &AssetServer,
    files: &AssetFiles,
    materials: &mut Materials,
    loading: &mut WorldLoading,
) -> Option<SceneEntities> {
    if let Some(CellAsset(cell)) = cells.get(handle.id()).cloned() {
        prefetch(&cell.table, files, assets, materials, loading);
        let entities = cell.scene_entities();
        for problem in &cell.body.problems {
            warn!("scene {}: {problem}", cell.table.scene);
        }
        for problem in &entities.problems {
            warn!("scene {}: {problem}", cell.table.scene);
        }
        Some(entities)
    } else if failed(assets, handle.id()) {
        warn!("a cell could not be read, so it has no entities");
        Some(SceneEntities::default())
    } else {
        None
    }
}

/// Merges the cells of a prefab into one scene.
fn merged(cells: Vec<SceneEntities>) -> SceneEntities {
    let mut scene = SceneEntities::default();
    for cell in cells {
        scene.entities.extend(cell.entities);
        scene.roots.extend(cell.roots);
        scene.problems.extend(cell.problems);
    }
    scene
}

/// Reads each cell, and each prefab's world and cells, as they arrive.
fn read_cells(
    project: Res<'_, ProjectScene>,
    files: Res<'_, AssetFiles>,
    assets: Res<'_, AssetServer>,
    worlds: Res<'_, Assets<WorldAsset>>,
    cells: Res<'_, Assets<CellAsset>>,
    mut loading: ResMut<'_, WorldLoading>,
    mut materials: ResMut<'_, Materials>,
) {
    let loading = &mut *loading;
    let coords: Vec<CellCoord> = loading.cells.keys().copied().collect();
    for coord in coords {
        let Some(CellState::Loading(handle)) = loading.cells.get(&coord).map(|state| match state {
            CellState::Loading(handle) => CellState::Loading(handle.clone()),
            CellState::Read(entities) => CellState::Read(Arc::clone(entities)),
            CellState::Spawned { entity, base } => CellState::Spawned {
                entity: *entity,
                base: Arc::clone(base),
            },
        }) else {
            continue;
        };
        if let Some(entities) = take_cell(&handle, &cells, &assets, &files, &mut materials, loading)
        {
            loading
                .cells
                .insert(coord, CellState::Read(Arc::new(entities)));
        }
    }
    let names: Vec<AssetGuid> = loading.prefabs.keys().copied().collect();
    for name in names {
        let next = match loading.prefabs.get_mut(&name) {
            Some(PrefabState::World(world)) => {
                let index = if let Some(WorldAsset(index)) = worlds.get(world.id()).cloned() {
                    index
                } else if failed(&assets, world.id()) {
                    warn!("prefab {name} could not be read, so it has no entities");
                    WorldIndex::default()
                } else {
                    continue;
                };
                PrefabState::Cells(
                    index
                        .cells
                        .iter()
                        .map(|cell| {
                            (
                                assets.load(archive_path(&project, cell.archive.clone())),
                                None,
                            )
                        })
                        .collect(),
                )
            }
            Some(PrefabState::Cells(parts)) => {
                let mut parts = core::mem::take(parts);
                for (handle, read) in &mut parts {
                    if read.is_none() {
                        *read = take_cell(handle, &cells, &assets, &files, &mut materials, loading);
                    }
                }
                if parts.iter().all(|(_, read)| read.is_some()) {
                    PrefabState::Read(Arc::new(merged(
                        parts.into_iter().filter_map(|(_, read)| read).collect(),
                    )))
                } else {
                    PrefabState::Cells(parts)
                }
            }
            Some(PrefabState::Read(_)) | None => continue,
        };
        loading.prefabs.insert(name, next);
    }
}

/// Takes in the live edits of the loaded cells, watches the cells that loaded and lets go of
/// those that unloaded, with their overlays. A spawned cell whose edits changed goes back to
/// read, so it spawns again with them; meshes it was still waiting for count as placed.
fn follow_live_edits(
    mut commands: Commands<'_, '_>,
    mut live: ResMut<'_, LiveEdits>,
    mut loading: ResMut<'_, WorldLoading>,
    mut statistics: ResMut<'_, SceneStatistics>,
    children: Query<'_, '_, &Children>,
    pending: Query<'_, '_, (), With<PendingMesh>>,
) {
    let loaded: HashSet<CellCoord> = loading.cells.keys().copied().collect();
    live.follow(&loaded);
    live.receive(&loaded);
    if let Some((cell, arrived)) = live.take_received() {
        info!(
            "live edit: a peer's edit of cell {} arrived at {arrived:.0} ms (wall clock), shown this frame",
            cell_name(cell)
        );
    }
    for coord in live.take_changed() {
        if !matches!(loading.cells.get(&coord), Some(CellState::Spawned { .. })) {
            // Not spawned yet: it spawns with its edits when it does.
            continue;
        }
        let Some(CellState::Spawned { entity, base }) = loading.cells.remove(&coord) else {
            continue;
        };
        let waiting = children
            .iter_descendants(entity)
            .filter(|child| pending.contains(*child))
            .count();
        statistics.meshes_ready += waiting;
        commands.entity(entity).despawn();
        loading.cells.insert(coord, CellState::Read(base));
    }
}

/// Whether every prefab `entities` place, and every prefab those place, is read.
fn prefabs_read(entities: &SceneEntities, prefabs: &HashMap<AssetGuid, PrefabState>) -> bool {
    let mut seen = HashSet::new();
    let mut stack: Vec<&SceneEntities> = vec![entities];
    while let Some(scene) = stack.pop() {
        for entity in scene.entities.values() {
            let Some(prefab) = entity.file.scene else {
                continue;
            };
            if !seen.insert(prefab) {
                continue;
            }
            match prefabs.get(&prefab) {
                Some(PrefabState::Read(read)) => stack.push(read),
                _ => return false,
            }
        }
    }
    true
}

/// Spawns each read cell whose prefabs are read, under the scene's entity.
fn spawn_cells(
    mut commands: Commands<'_, '_>,
    project: Res<'_, ProjectScene>,
    files: Res<'_, AssetFiles>,
    assets: Res<'_, AssetServer>,
    mut loading: ResMut<'_, WorldLoading>,
    mut settings: ResMut<'_, SceneSettings>,
    mut statistics: ResMut<'_, SceneStatistics>,
    live: Res<'_, LiveEdits>,
) {
    let loading = &mut *loading;
    let Some(root) = loading.root else {
        return;
    };
    let ready: Vec<(CellCoord, Arc<SceneEntities>)> = loading
        .cells
        .iter()
        .filter_map(|(coord, state)| match state {
            CellState::Read(entities) if prefabs_read(entities, &loading.prefabs) => {
                Some((*coord, Arc::clone(entities)))
            }
            _ => None,
        })
        .collect();
    if ready.is_empty() {
        return;
    }
    let read: HashMap<AssetGuid, Arc<SceneEntities>> = loading
        .prefabs
        .iter()
        .filter_map(|(guid, state)| match state {
            PrefabState::Read(entities) => Some((*guid, Arc::clone(entities))),
            _ => None,
        })
        .collect();
    for (coord, base) in ready {
        let entities = live.shown(coord, &base, &project.scene);
        let cell = commands
            .spawn((
                Name::new(format!("cell {}", cell_name(coord))),
                Transform::default(),
                Visibility::default(),
                ChildOf(root),
            ))
            .id();
        let mut spawner = Spawner {
            cell: coord,
            read: read.clone(),
            embedding: vec![project.scene.clone()],
            commands: &mut commands,
            assets: &assets,
            meshes: &mut loading.meshes,
            placed_meshes: &mut loading.placed_meshes,
            files: &files,
            statistics: &mut statistics,
            camera_guid: settings.file.camera,
            camera: settings.camera,
        };
        for guid in &entities.roots {
            spawner.entity(&entities, *guid, cell, &Overrides::new());
        }
        // A cell spawned again for an edit keeps the camera the player already looks through.
        if !settings.ready {
            settings.camera = spawner.camera;
        }
        loading
            .cells
            .insert(coord, CellState::Spawned { entity: cell, base });
    }
    if !settings.ready
        && loading
            .cells
            .values()
            .all(|state| matches!(state, CellState::Spawned { .. }))
    {
        settings.ready = true;
        info!(
            "scene {} read and spawned: {} entities in {} cells, {:.3} s after it started loading",
            project.scene,
            statistics.entities,
            loading.cells.len(),
            loading
                .started
                .map_or(0.0, |started| started.elapsed().as_secs_f64())
        );
    }
}

struct Spawner<'a, 'w, 's> {
    /// The cell being spawned.
    cell: CellCoord,
    /// Every prefab the cell places, read: a prefab placed a hundred times is read once.
    read: HashMap<AssetGuid, Arc<SceneEntities>>,
    /// The scenes being spawned, outermost first, to refuse one that embeds itself: the played
    /// scene by its name, prefabs by their GUIDs.
    embedding: Vec<String>,
    commands: &'a mut Commands<'w, 's>,
    assets: &'a AssetServer,
    meshes: &'a mut HashMap<AssetGuid, Handle<ConvertedMesh>>,
    placed_meshes: &'a mut HashSet<AssetGuid>,
    files: &'a AssetFiles,
    statistics: &'a mut SceneStatistics,
    camera_guid: Option<Uuid>,
    camera: Option<Entity>,
}

impl Spawner<'_, '_, '_> {
    /// Spawns a scene's top entities under `parent`, with the changes `overrides` makes to them,
    /// unless that scene is already being spawned further out, which would never end.
    fn scene(&mut self, prefab: AssetGuid, parent: Entity, overrides: &Overrides) {
        let scene = prefab.to_string();
        if self.embedding.contains(&scene) {
            error!(
                "{} would embed itself; left out",
                self.embedding.join(" → ") + " → " + &scene
            );
            self.statistics.refused_cycles += 1;
            return;
        }
        self.statistics.embedded_scenes += 1;
        let entities = self.read(prefab);
        self.embedding.push(scene);
        for guid in &entities.roots {
            self.entity(&entities, *guid, parent, overrides);
        }
        self.embedding.pop();
    }

    fn read(&self, prefab: AssetGuid) -> Arc<SceneEntities> {
        self.read.get(&prefab).cloned().unwrap_or_default()
    }

    fn entity(&mut self, scene: &SceneEntities, guid: Uuid, parent: Entity, overrides: &Overrides) {
        let Some(SceneEntity { file, children, .. }) = scene.entities.get(&guid) else {
            return;
        };
        self.statistics.entities += 1;
        let changed = overrides.get(&guid.to_string());
        if changed.is_some() {
            self.statistics.overridden += 1;
        }
        let transform = Transform {
            translation: Vec3::from_array(
                changed
                    .and_then(|changed| changed.translation)
                    .unwrap_or(file.translation),
            ),
            rotation: changed
                .and_then(|changed| changed.rotation)
                .or(file.rotation)
                .map_or(Quat::IDENTITY, |rotation| {
                    Quat::from_array(rotation).normalize()
                }),
            scale: changed
                .and_then(|changed| changed.scale)
                .or(file.scale)
                .map_or(Vec3::ONE, Vec3::from_array),
        };
        let mut entity = self.commands.spawn((
            Name::new(file.name.clone()),
            EntityGuid(guid),
            transform,
            Visibility::default(),
            ChildOf(parent),
        ));
        if self.embedding.len() == 1 {
            entity.insert(CellMember(self.cell));
        }
        if let Some(probe) = BakedProbe::from_file(file, guid) {
            entity.insert(probe);
        }
        insert_npc(&mut entity, file);
        if let Some(mesh) = file.mesh {
            self.statistics.mesh_entities += 1;
            let handle = self
                .meshes
                .entry(mesh)
                .or_insert_with(|| {
                    self.assets
                        .load(self.files.played_or_missing(mesh, PlayedAs::Mesh))
                })
                .clone();
            if self.placed_meshes.insert(mesh) {
                self.statistics.mesh_files += 1;
            }
            entity.insert(PendingMesh(handle));
        }
        if let Some(light) = changed
            .and_then(|changed| changed.light.as_ref())
            .or(file.light.as_ref())
        {
            insert_light(&mut entity, light);
        }
        if let Some(camera) = &file.camera {
            entity.insert(scene_camera(camera));
            let outermost = self.embedding.len() == 1;
            if self.camera.is_none() || (outermost && self.camera_guid == Some(guid)) {
                self.camera = Some(entity.id());
            }
        }
        let id = entity.id();
        for child in children {
            self.entity(scene, *child, id, overrides);
        }
        if let Some(embedded) = file.scene {
            self.scene(embedded, id, &inner_overrides(guid, file, overrides));
        }
    }
}

/// The changes to a prefab placed by `guid`: its own, then those made further out through it,
/// which win.
fn inner_overrides(guid: Uuid, file: &EntityFile, outer: &Overrides) -> Overrides {
    let mut inner = file.overrides.clone();
    let prefix = format!("{guid}/");
    for (path, changed) in outer {
        if let Some(rest) = path.strip_prefix(&prefix) {
            inner.insert(rest.to_owned(), changed.clone());
        }
    }
    inner
}

fn insert_light(entity: &mut EntityCommands<'_>, light: &LightComponent) {
    let color = Color::linear_rgb(light.colour[0], light.colour[1], light.colour[2]);
    let shadows = light.shadows.unwrap_or(true);
    match light.kind.as_str() {
        "sun" => {
            entity.insert(DirectionalLight {
                color,
                illuminance: light.watts * LUX_PER_WATT_PER_SQUARE_METRE,
                shadow_maps_enabled: shadows,
                ..default()
            });
        }
        "spot" => {
            let outer = light.cone_degrees.unwrap_or(45.0).to_radians() / 2.0;
            entity.insert(SpotLight {
                color,
                intensity: light.watts * LUMENS_PER_WATT,
                outer_angle: outer,
                inner_angle: outer * 0.8,
                shadow_maps_enabled: shadows,
                range: 40.0,
                ..default()
            });
        }
        _ => {
            entity.insert(PointLight {
                color,
                intensity: light.watts * LUMENS_PER_WATT,
                shadow_maps_enabled: shadows,
                range: 40.0,
                ..default()
            });
        }
    }
}

fn scene_camera(camera: &CameraComponent) -> SceneCamera {
    SceneCamera {
        horizontal_fov: camera.horizontal_fov_degrees.to_radians(),
        near: camera.near,
        far: camera.far,
        path: camera
            .path
            .as_ref()
            .map_or_else(Vec::new, |path| path.keys.clone()),
    }
}

/// Gives each entity whose mesh has loaded one child per primitive, with shared handles.
fn attach_meshes(
    mut commands: Commands<'_, '_>,
    pending: Query<'_, '_, (Entity, &PendingMesh)>,
    meshes: Res<'_, Assets<ConvertedMesh>>,
    assets: Res<'_, AssetServer>,
    mut materials: ResMut<'_, Materials>,
    mut standard_materials: ResMut<'_, Assets<StandardMaterial>>,
    mut statistics: ResMut<'_, SceneStatistics>,
) {
    for (entity, PendingMesh(handle)) in &pending {
        let Some(mesh) = meshes.get(handle) else {
            if matches!(
                assets.get_load_state(handle.id()),
                Some(LoadState::Failed(_))
            ) {
                commands.entity(entity).remove::<PendingMesh>();
                statistics.meshes_ready += 1;
            }
            continue;
        };
        commands.entity(entity).remove::<PendingMesh>();
        statistics.meshes_ready += 1;
        for primitive in &mesh.primitives {
            let material = primitive
                .material
                .as_deref()
                .map_or_else(Handle::default, |name| {
                    materials.named(name, &mut standard_materials, &mut statistics)
                });
            commands.spawn((
                Mesh3d(primitive.mesh.clone()),
                MeshMaterial3d(material),
                ChildOf(entity),
            ));
        }
    }
}

/// Fills in each material waiting for its archive, once it has arrived.
fn apply_material_files(
    archives: Res<'_, Assets<MaterialAsset>>,
    settings: Res<'_, SceneSettings>,
    files: Res<'_, AssetFiles>,
    assets: Res<'_, AssetServer>,
    mut materials: ResMut<'_, Materials>,
    mut standard_materials: ResMut<'_, Assets<StandardMaterial>>,
    mut statistics: ResMut<'_, SceneStatistics>,
) {
    let mut waiting = Vec::new();
    for (name, material) in core::mem::take(&mut materials.pending) {
        let Some(guid) = material_of(&name) else {
            statistics.materials_ready += 1;
            warn!("a mesh names the material {name}, which is no GUID; its material is left plain");
            continue;
        };
        let archive = materials.ask(guid, &files, &assets);
        let file = archives.get(&archive).map(|archive| &archive.0);
        if file.is_none() && !failed(&assets, archive.id()) {
            waiting.push((name, material));
            continue;
        }
        statistics.materials_ready += 1;
        let Some(file) = file else {
            warn!("the material {guid} could not be read; its material is left plain");
            continue;
        };
        if let Some(mut target) = standard_materials.get_mut(&material) {
            *target = build_material(
                file,
                &assets,
                &files,
                &settings.file,
                &mut statistics.textures,
            );
        }
    }
    materials.pending = waiting;
}

/// A material's texture, as both a cell's prefetch and the material ask for it, so they share
/// one handle.
fn load_texture(
    assets: &AssetServer,
    files: &AssetFiles,
    texture: AssetGuid,
    srgb: bool,
) -> Handle<Image> {
    assets
        .load_builder()
        .with_settings(move |settings: &mut ImageLoaderSettings| {
            settings.is_srgb = srgb;
            // Only the GPU needs the pixels; keeping a copy in RAM would double them.
            settings.asset_usage = RenderAssetUsages::RENDER_WORLD;
            settings.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
                address_mode_u: ImageAddressMode::Repeat,
                address_mode_v: ImageAddressMode::Repeat,
                anisotropy_clamp: 16,
                ..ImageSamplerDescriptor::linear()
            });
        })
        .load(files.played_or_missing(texture, PlayedAs::Texture))
}

fn build_material(
    file: &MaterialFile,
    assets: &AssetServer,
    files: &AssetFiles,
    scene: &SceneFile,
    textures: &mut Vec<UntypedHandle>,
) -> StandardMaterial {
    let mut texture = |guid: &Option<AssetGuid>, srgb: bool| {
        guid.map(|guid| {
            let handle = load_texture(assets, files, guid, srgb);
            textures.push(handle.clone().untyped());
            handle
        })
    };
    let packed = texture(&file.occlusion_roughness_metal, false);
    let thickness = file.thickness.unwrap_or(DEFAULT_THICKNESS_METRES);
    // A drink absorbs, and sits inside a glass. Bevy draws transmissive meshes in layers ordered
    // by distance, so the drink could land behind its glass's depth and vanish. It is drawn
    // opaque instead, in the colour light keeps after crossing it; the clear glass around it
    // shows it through (decision 49). Cycles keeps the real volume.
    let kept = file.absorption_per_metre.map(|sigma| {
        Color::linear_rgb(
            (-sigma[0] * thickness).exp(),
            (-sigma[1] * thickness).exp(),
            (-sigma[2] * thickness).exp(),
        )
    });
    let transmission = if kept.is_some() {
        0.0
    } else {
        file.specular_transmission.unwrap_or(0.0)
    };
    let emissive_strength = file.emissive_strength.unwrap_or(0.0)
        * scene.emissive_scale.unwrap_or(1.0)
        * NITS_PER_BLENDER_UNIT;
    let emissive = file.emissive_colour.map_or(LinearRgba::BLACK, |colour| {
        LinearRgba::rgb(colour[0], colour[1], colour[2]) * emissive_strength
    });
    StandardMaterial {
        // Glass is clear: Bevy tints transmitted light by the base colour, and the Bistro's glass
        // colour is a flat grey that turned glasses into smoked shells (decision 49).
        base_color: kept.unwrap_or_else(|| {
            file.base_colour.map_or(Color::WHITE, |colour| {
                Color::linear_rgb(colour[0], colour[1], colour[2])
            })
        }),
        base_color_texture: if transmission > 0.0 || kept.is_some() {
            None
        } else {
            texture(&file.base_color, true)
        },
        emissive_texture: texture(&file.emissive, true),
        emissive,
        // Physical, like every other light: daylight exposure dims a lamp, as in Cycles.
        emissive_exposure_weight: 1.0,
        // Bevy multiplies the texture's roughness and metalness by these.
        perceptual_roughness: file.roughness.unwrap_or(1.0),
        metallic: file.metallic.unwrap_or(1.0),
        // The Bistro writes 0 in the red channel the README calls occlusion, so it is not used.
        metallic_roughness_texture: if file.roughness.is_some() {
            None
        } else {
            packed
        },
        normal_map_texture: texture(&file.normal_directx, false),
        flip_normal_map_y: true,
        double_sided: file.double_sided,
        cull_mode: if file.double_sided {
            None
        } else {
            Some(bevy::render::render_resource::Face::Back)
        },
        alpha_mode: match file.alpha.as_str() {
            "mask" => AlphaMode::Mask(0.5),
            "blend" => AlphaMode::Blend,
            _ => AlphaMode::Opaque,
        },
        specular_transmission: transmission,
        ior: file.ior.unwrap_or(1.5),
        thickness: if transmission > 0.0 { thickness } else { 0.0 },
        ..default()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use bevy::prelude::*;
    use homebase_content::AssetGuid;
    use homebase_content::formats::{PlayedAs, guid_path};
    use homebase_player_content::CONVERTED_SOURCE;
    use homebase_player_content::checkout_archives_source;
    use homebase_player_live::LiveEdits;
    use homebase_project::{cell_path, entity_file, list_folder, world_from_folder, world_path};
    use uuid::Uuid;

    use homebase_collab::EditSource;

    use super::{EntityGuid, ProjectScene, ProjectScenePlugin, SceneSettings, SceneStatistics};

    /// The glass and table prefabs' GUIDs, which their files' names carry.
    const GLASS: &str = "00000000-0000-0000-0000-00000000a001";
    const TABLE: &str = "00000000-0000-0000-0000-00000000a002";

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("a folder")).expect("a folder written");
        fs::write(path, text).expect("a file written");
    }

    /// Writes an entity's file in a scene's folder, named by a GUID made of `number`.
    fn entity(root: &Path, scene: &str, number: u128, text: &str) {
        let path = entity_file(&root.join("scenes").join(scene), Uuid::from_u128(number));
        fs::create_dir_all(path.parent().expect("a folder")).expect("a folder written");
        fs::write(path, text).expect("a file written");
    }

    /// Writes the scenes' world indices and cells, as publishing does for the browser, and
    /// each prefab's world index where the manifest files it, under its GUID.
    fn publish(root: &Path, scenes: &[&str]) {
        let assets = list_folder(root);
        for scene in scenes {
            let world = world_from_folder(root, scene, &assets).expect("the scene's world made");
            if let Some(guid) = AssetGuid::of_path(&format!("{scene}.scene.json")) {
                let path = root.join(guid_path(guid, PlayedAs::Prefab));
                fs::create_dir_all(path.parent().expect("a folder")).expect("a folder written");
                fs::write(path, &world.world).expect("written");
            }
            fs::write(root.join(world_path(scene)), world.world).expect("written");
            for (cell, bytes) in world.cells {
                let path = root.join(cell_path(scene, cell));
                fs::create_dir_all(path.parent().expect("a folder")).expect("a folder written");
                fs::write(path, bytes).expect("written");
            }
        }
    }

    /// Plays `scene` until it is spawned: from a checkout, whose worlds the converted source
    /// makes on demand, or from the worlds publishing wrote, as the browser does.
    fn spawn(root: &Path, scene: &str, checkout: bool) -> App {
        let mut app = App::new();
        app.register_asset_source(
            CONVERTED_SOURCE,
            checkout_archives_source(root, &root.join("converted")),
        );
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin {
                file_path: root.to_string_lossy().into_owned(),
                ..default()
            },
        ))
        .init_asset::<Image>()
        .init_asset::<StandardMaterial>()
        .init_asset::<Mesh>()
        .insert_resource(ProjectScene {
            root: checkout.then(|| root.to_path_buf()),
            scene: scene.to_owned(),
            converted: !checkout,
        })
        .add_plugins(ProjectScenePlugin);
        let started = std::time::Instant::now();
        while !app.world().resource::<SceneSettings>().ready {
            assert!(started.elapsed().as_secs() < 10, "the scene never spawned");
            app.update();
            std::thread::sleep(core::time::Duration::from_millis(1));
        }
        app
    }

    #[test]
    fn a_scene_embeds_another_and_never_itself() {
        let root = std::env::temp_dir().join(format!("homebase-embed-{}", std::process::id()));
        drop(fs::remove_dir_all(&root));
        let glass_scene = format!("prefabs/glass.{GLASS}");
        let parent = |number: u128| Uuid::from_u128(number).to_string();
        write(&root, "scenes/street.scene.json", "{}");
        entity(&root, "street", 1, r#"{"name": "table"}"#);
        let glass = format!(
            r#"{{"name": "glass", "parent": "{}", "scene": "{GLASS}", "translation": [1, 0, 0]}}"#,
            parent(1)
        );
        entity(&root, "street", 2, &glass);
        let glass_2 = format!(
            r#"{{"name": "glass_2", "parent": "{}", "scene": "{GLASS}", "translation": [2, 0, 0]}}"#,
            parent(1)
        );
        entity(&root, "street", 3, &glass_2);
        write(&root, &format!("scenes/{glass_scene}.scene.json"), "{}");
        entity(&root, glass_scene.as_str(), 10, r#"{"name": "glass"}"#);
        let wine = format!(r#"{{"name": "wine", "parent": "{}"}}"#, parent(10));
        entity(&root, glass_scene.as_str(), 11, &wine);
        // The wine embeds the glass it is in: a cycle, refused at the wine. A prefab embeds
        // only prefabs, by GUID, so this is the only way round.
        let back = format!(
            r#"{{"name": "loop", "parent": "{}", "scene": "{GLASS}"}}"#,
            parent(11)
        );
        entity(&root, glass_scene.as_str(), 12, &back);
        // Played from the checkout first, then from what publishing writes: the manifest's
        // files would otherwise carry the prefabs' GUIDs in the checkout too.
        for checkout in [true, false] {
            if !checkout {
                publish(&root, &["street", glass_scene.as_str()]);
            }
            let mut app = spawn(&root, "street", checkout);
            let statistics = app.world().resource::<SceneStatistics>();
            assert_eq!(statistics.embedded_scenes, 2, "the glass, twice");
            assert_eq!(statistics.refused_cycles, 2, "once in each glass");
            assert_eq!(
                statistics.entities,
                3 + 2 * 3,
                "the table, two placements, three entities in each glass"
            );
            let world = app.world_mut();
            let wines = world
                .query::<&Name>()
                .iter(world)
                .filter(|name| name.as_str() == "wine")
                .count();
            assert_eq!(wines, 2);
            let guids: Vec<EntityGuid> =
                world.query::<&EntityGuid>().iter(world).copied().collect();
            assert_eq!(guids.len(), 9, "every entity has its GUID");
            assert_eq!(
                guids
                    .iter()
                    .filter(|guid| guid.0 == Uuid::from_u128(11))
                    .count(),
                2,
                "each copy of a prefab spawns the same GUIDs, under its own placement"
            );
        }
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn a_prefab_copy_changes_its_entities_and_the_outermost_change_wins() {
        let root = std::env::temp_dir().join(format!("homebase-override-{}", std::process::id()));
        drop(fs::remove_dir_all(&root));
        let glass_scene = format!("prefabs/glass.{GLASS}");
        let table_scene = format!("prefabs/table.{TABLE}");
        let guid = |number: u128| Uuid::from_u128(number).to_string();
        // A table prefab holds a glass prefab that it moves up to 5; the street places the
        // table twice and moves the first table's glass on to 9, and turns its light red.
        write(&root, "scenes/street.scene.json", "{}");
        let moved = format!(
            r#"{{"name": "table", "scene": "{TABLE}", "overrides": {{"{}/{}": {{"translation": [0, 9, 0]}}, "{}": {{"light": {{"kind": "point", "colour": [1, 0, 0], "watts": 10}}}}}}}}"#,
            guid(21),
            guid(10),
            guid(22)
        );
        entity(&root, "street", 1, &moved);
        entity(
            &root,
            "street",
            2,
            r#"{"name": "table_2", "scene": "00000000-0000-0000-0000-00000000a002"}"#,
        );
        write(&root, &format!("scenes/{table_scene}.scene.json"), "{}");
        entity(&root, table_scene.as_str(), 20, r#"{"name": "top"}"#);
        let glass = format!(
            r#"{{"name": "glass", "scene": "{GLASS}", "overrides": {{"{}": {{"translation": [0, 5, 0]}}}}}}"#,
            guid(10)
        );
        entity(&root, table_scene.as_str(), 21, &glass);
        let lamp =
            r#"{"name": "lamp", "light": {"kind": "point", "colour": [1, 1, 1], "watts": 10}}"#;
        entity(&root, table_scene.as_str(), 22, lamp);
        write(&root, &format!("scenes/{glass_scene}.scene.json"), "{}");
        entity(
            &root,
            glass_scene.as_str(),
            10,
            r#"{"name": "glass", "translation": [0, 1, 0]}"#,
        );
        for checkout in [true, false] {
            if !checkout {
                publish(
                    &root,
                    &["street", table_scene.as_str(), glass_scene.as_str()],
                );
            }
            let mut app = spawn(&root, "street", checkout);
            assert_eq!(
                app.world().resource::<SceneStatistics>().overridden,
                2 + 1,
                "the first table's glass and lamp, and the second's glass"
            );
            let world = app.world_mut();
            let mut heights: Vec<f32> = world
                .query::<(&EntityGuid, &Transform)>()
                .iter(world)
                .filter(|(entity, _)| entity.0 == Uuid::from_u128(10))
                .map(|(_, transform)| transform.translation.y)
                .collect();
            heights.sort_by(f32::total_cmp);
            assert_eq!(
                heights,
                [5.0, 9.0],
                "the second table's glass, then the first's"
            );
            let mut reds: Vec<f32> = world
                .query::<&PointLight>()
                .iter(world)
                .map(|light| light.color.to_linear().green)
                .collect();
            reds.sort_by(f32::total_cmp);
            assert_eq!(reds, [0.0, 1.0], "only the first table's lamp turned red");
        }
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn only_the_cells_near_the_start_are_streamed_in() {
        let root = std::env::temp_dir().join(format!("homebase-cells-{}", std::process::id()));
        drop(fs::remove_dir_all(&root));
        write(&root, "scenes/town.scene.json", r#"{"cell_metres": 10}"#);
        entity(
            &root,
            "town",
            1,
            r#"{"name": "here", "translation": [2, 0, 2]}"#,
        );
        entity(
            &root,
            "town",
            2,
            r#"{"name": "next door", "translation": [15, 0, 2]}"#,
        );
        entity(
            &root,
            "town",
            3,
            r#"{"name": "far", "translation": [55, 0, 2]}"#,
        );
        publish(&root, &["town"]);
        for checkout in [true, false] {
            let mut app = spawn(&root, "town", checkout);
            let world = app.world_mut();
            let mut names: Vec<String> = world
                .query_filtered::<&Name, With<EntityGuid>>()
                .iter(world)
                .map(|name| name.as_str().to_owned())
                .collect();
            names.sort();
            assert_eq!(names, ["here", "next door"], "the far cell is not loaded");
        }
        drop(fs::remove_dir_all(&root));
    }

    #[test]
    fn live_edits_lay_over_their_cells_and_leave_with_them() {
        let root = std::env::temp_dir().join(format!("homebase-live-{}", std::process::id()));
        drop(fs::remove_dir_all(&root));
        write(&root, "scenes/town.scene.json", r#"{"cell_metres": 10}"#);
        entity(
            &root,
            "town",
            1,
            r#"{"name": "here", "translation": [2, 0, 2]}"#,
        );
        let under = format!(r#"{{"name": "under", "parent": "{}"}}"#, Uuid::from_u128(2));
        entity(
            &root,
            "town",
            2,
            r#"{"name": "next door", "translation": [15, 0, 2]}"#,
        );
        entity(&root, "town", 3, &under);
        publish(&root, &["town"]);
        let mut app = spawn(&root, "town", false);
        let names = |app: &mut App| {
            let world = app.world_mut();
            let mut found: Vec<(String, f32)> = world
                .query_filtered::<(&Name, &Transform), With<EntityGuid>>()
                .iter(world)
                .map(|(name, transform)| (name.as_str().to_owned(), transform.translation.y))
                .collect();
            found.sort_by(|left, right| left.0.cmp(&right.0));
            found
        };
        {
            let mut live = app.world_mut().resource_mut::<LiveEdits>();
            live.edit([0, 0], |overlay| {
                overlay.set_fields(
                    Uuid::from_u128(1),
                    [("translation", "[2, 5, 2]".to_owned())],
                    EditSource::Local,
                );
                overlay.add_entity(
                    Uuid::from_u128(9),
                    [("name", "\"crate\"".to_owned())],
                    EditSource::Local,
                );
            });
            live.edit([1, 0], |overlay| {
                overlay.delete_entity(Uuid::from_u128(2), EditSource::Local);
            });
        }
        for _ in 0..3 {
            app.update();
        }
        assert_eq!(
            names(&mut app),
            [("crate".to_owned(), 0.0), ("here".to_owned(), 5.0)],
            "here moved up, the crate is new, next door went with what hangs under it"
        );
        assert_eq!(app.world().resource::<LiveEdits>().overlays().len(), 2);
        // The camera goes far away: both cells unload. No server saved the edits, so this player
        // keeps them.
        app.world_mut().spawn((
            Camera3d::default(),
            GlobalTransform::from_translation(Vec3::new(500.0, 0.0, 500.0)),
        ));
        for _ in 0..3 {
            app.update();
        }
        assert!(names(&mut app).is_empty(), "nothing spawned out there");
        assert_eq!(
            app.world().resource::<LiveEdits>().overlays().len(),
            2,
            "edits nobody saved outlive their cells"
        );
        drop(fs::remove_dir_all(&root));
    }
}
