//! A scene as the player streams it: a world index and the cells it lists (decision 91).
//!
//! A scene partitions into square cells on a fixed grid, `cell_metres` on a side
//! ([`SceneFile::cell_metres`]); a scene without it, such as each Bistro scene, is one cell.
//! Each tree of entities goes whole to the cell its top entity stands in, so a cell spawns
//! without any other.
//!
//! - **The world index,** `scenes/<scene>.world.rkyv`: the scene's settings and, for each cell,
//!   its coordinates, bounds, optional HLOD and the path and BLAKE3 of its archive.
//! - **A cell archive,** `scenes/<scene>.cells/<x>_<z>.cell.rkyv`: its asset table first, then
//!   its entities. The table interns every asset the cell needs, meshes, materials, their
//!   textures, prefabs and characters, by [`AssetGuid`], and entities refer to it by index; the
//!   player asks for all of them in one burst as soon as the table is read, each by its GUID,
//!   which the branch's manifest maps to the converted file's key.
//!
//! A cell is made from its own entity files only, so moving an entity in one cell leaves every
//! other cell's archive, and so its key, as it was.

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::{String, ToString as _};
use alloc::vec::Vec;
use std::fs;
use std::io;
use std::path::Path;

use homebase_content::{AssetGuid, AssetPaths};
use rkyv::{Archive, Deserialize as FromArchive, Serialize};
use uuid::Uuid;

use crate::archive::{
    ArchiveFile, HEADER, ReadArchiveError, WriteArchiveError, archive_json, checked_header,
    from_rkyv, header, read_archive, slashed, to_rkyv, write_archive,
};
use crate::files::{AssetRef, EntityFile, MaterialFile, SceneFile};
use crate::gltf::material_names_on_disk;
use crate::scene_entities::{SceneEntities, entity_file, entity_files};

/// A cell's place on its scene's grid: x, then z.
pub type CellCoord = [i32; 2];

/// An index into a cell's asset table.
pub type AssetIndex = u32;

/// Where a scene's world index is.
#[must_use]
pub fn world_path(scene: &str) -> String {
    format!("scenes/{scene}.world.rkyv")
}

/// Where one of a scene's cells is.
#[must_use]
pub fn cell_path(scene: &str, cell: CellCoord) -> String {
    format!("scenes/{scene}.cells/{}.cell.rkyv", cell_name(cell))
}

/// A cell's name, `<x>_<z>`, as in its path and in the converters' arguments.
#[must_use]
pub fn cell_name([x, z]: CellCoord) -> String {
    format!("{x}_{z}")
}

/// The cell a name made by [`cell_name`] names.
#[must_use]
pub fn parse_cell(name: &str) -> Option<CellCoord> {
    let (x, z) = name.split_once('_')?;
    Some([x.parse().ok()?, z.parse().ok()?])
}

/// The material a mesh names: its name in the GLB is the material's GUID.
#[must_use]
pub fn material_of(name: &str) -> Option<AssetGuid> {
    name.parse().ok()
}

/// The cell a point stands in.
#[must_use]
pub fn cell_of(point: [f32; 3], cell_metres: Option<f32>) -> CellCoord {
    let Some(metres) = cell_metres.filter(|metres| *metres > 0.0) else {
        return [0, 0];
    };
    let [x, _, z] = point;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a world past 2^31 cells is not one"
    )]
    let on_grid = |value: f32| (value / metres).floor() as i32;
    [on_grid(x), on_grid(z)]
}

/// What an asset in a cell's table is, so the player loads it right.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Archive, Serialize, FromArchive)]
pub enum AssetKind {
    Mesh,
    Material,
    /// A texture a material shows as colour or light, so sRGB.
    ColourTexture,
    /// A texture of numbers: roughness, metalness, normals.
    DataTexture,
    /// Another scene placed as a prefab.
    Prefab,
    Character,
}

/// A cell's asset table, at the top of its archive.
#[derive(Debug, Default, Clone, PartialEq, Eq, Archive, Serialize, FromArchive)]
pub struct CellTable {
    /// The scene it belongs to.
    pub scene: String,
    pub coord: CellCoord,
    /// Every asset the cell needs, each once.
    pub assets: Vec<AssetRef>,
    /// What each of `assets` is.
    pub kinds: Vec<AssetKind>,
}

impl ArchiveFile for CellTable {
    const MAGIC: [u8; 8] = *b"HBCELL\0\0";
}

/// An entity of a cell, referring to assets by their index in the cell's table.
#[derive(Debug, Clone, PartialEq, Archive, Serialize, FromArchive)]
pub struct CellEntity {
    pub guid: Uuid,
    pub file: EntityFile<AssetIndex>,
}

/// A cell's entities and the problems met making it, after its table.
#[derive(Debug, Default, Clone, PartialEq, Archive, Serialize, FromArchive)]
pub struct CellBody {
    pub entities: Vec<CellEntity>,
    pub problems: Vec<String>,
}

/// One cell of a scene.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Cell {
    pub table: CellTable,
    pub body: CellBody,
}

impl Cell {
    /// The cell's entities with their asset references, linked into trees, as the player
    /// spawns them.
    #[must_use]
    pub fn scene_entities(&self) -> SceneEntities {
        let folder = Path::new("scenes").join(&self.table.scene);
        let mut problems = Vec::new();
        let mut entities = SceneEntities::from_files(self.body.entities.iter().map(|entity| {
            let file = entity.file.clone().map_refs(|index| {
                let asset = usize::try_from(index)
                    .ok()
                    .and_then(|index| self.table.assets.get(index));
                asset.copied().unwrap_or_else(|| {
                    problems.push(format!("{} names no asset {index}", entity.guid));
                    AssetGuid::from_u128(0)
                })
            });
            (
                slashed(&entity_file(&folder, entity.guid)),
                Ok::<_, String>(file),
            )
        }));
        entities.problems.extend(
            problems
                .into_iter()
                .map(|why| crate::SceneProblem::Unreadable(self.table.scene.clone(), why)),
        );
        entities
    }
}

/// A cell's file: the header, the table's length as a `u64`, the table, then the body, each
/// archive at a multiple of 16 bytes, so a reader can act on the table before the body.
///
/// # Errors
///
/// rkyv could not archive the cell.
pub fn write_cell(cell: &Cell) -> Result<Vec<u8>, WriteArchiveError> {
    let table = to_rkyv(&cell.table)?;
    let body = to_rkyv(&cell.body)?;
    let mut bytes = Vec::with_capacity(HEADER + 16 + table.len() + body.len());
    bytes.extend_from_slice(&header(CellTable::MAGIC));
    bytes.extend_from_slice(&(table.len() as u64).to_le_bytes());
    bytes.resize(HEADER + 16, 0);
    bytes.extend_from_slice(&table);
    bytes.resize(bytes.len().next_multiple_of(16), 0);
    bytes.extend_from_slice(&body);
    Ok(bytes)
}

/// The table and the rest of a cell's file.
fn cell_parts(bytes: &[u8]) -> Result<(&[u8], &[u8]), ReadArchiveError> {
    let rest = checked_header(bytes, CellTable::MAGIC)?;
    let (length, _) = rest
        .split_first_chunk::<8>()
        .ok_or(ReadArchiveError::NotThisKind)?;
    let length = usize::try_from(u64::from_le_bytes(*length)).unwrap_or(usize::MAX);
    let start = HEADER + 16;
    let end = start.saturating_add(length);
    let table = bytes.get(start..end).ok_or(ReadArchiveError::NotThisKind)?;
    let body = bytes
        .get(end.next_multiple_of(16)..)
        .ok_or(ReadArchiveError::NotThisKind)?;
    Ok((table, body))
}

/// Reads only a cell's asset table.
///
/// # Errors
///
/// It is not a cell, of another schema version, or damaged.
pub fn read_cell_table(bytes: &[u8]) -> Result<CellTable, ReadArchiveError> {
    from_rkyv(cell_parts(bytes)?.0)
}

/// Reads a cell [`write_cell`] wrote.
///
/// # Errors
///
/// It is not a cell, of another schema version, or damaged.
pub fn read_cell(bytes: &[u8]) -> Result<Cell, ReadArchiveError> {
    let (table, body) = cell_parts(bytes)?;
    Ok(Cell {
        table: from_rkyv(table)?,
        body: from_rkyv(body)?,
    })
}

/// A box in world space.
#[derive(Debug, Default, Clone, Copy, PartialEq, Archive, Serialize, FromArchive)]
pub struct Aabb {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

/// What the world index says of one cell.
#[derive(Debug, Clone, PartialEq, Archive, Serialize, FromArchive)]
pub struct WorldCell {
    pub coord: CellCoord,
    /// Where the cell's entities stand: its square on the grid, as high as its top entities
    /// reach. A one-cell world's box holds its top entities.
    pub bounds: Aabb,
    /// A stand-in shown from afar, once HLODs are made.
    pub hlod: Option<AssetRef>,
    /// The cell archive's path.
    pub archive: String,
    /// The BLAKE3 of the cell archive.
    pub key: [u8; 32],
}

/// A scene's world index.
#[derive(Debug, Default, Clone, PartialEq, Archive, Serialize, FromArchive)]
pub struct WorldIndex {
    pub scene: String,
    /// What the scene's settings file says.
    pub settings: SceneFile,
    /// Where the player starts: the top entity of the scene's camera, else the origin.
    pub start: [f32; 3],
    pub cells: Vec<WorldCell>,
    /// Files that could not be read or placed.
    pub problems: Vec<String>,
}

impl ArchiveFile for WorldIndex {
    const MAGIC: [u8; 8] = *b"HBWORLD\0";
}

/// Which cell each entity file of a scene goes to.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Partition {
    /// Each cell's entity files.
    pub cells: BTreeMap<CellCoord, Vec<String>>,
    /// See [`WorldIndex::start`].
    pub start: [f32; 3],
    /// Files that could not be read or placed.
    pub problems: Vec<String>,
}

impl Partition {
    /// Sends each tree of `entities` to the cell its top entity stands in.
    #[must_use]
    pub fn new(entities: &SceneEntities, settings: &SceneFile) -> Self {
        let mut partition = Self {
            problems: entities
                .problems
                .iter()
                .map(|problem| one_line(&problem.to_string()))
                .collect(),
            ..Self::default()
        };
        for root in &entities.roots {
            let Some(top) = entities.entities.get(root) else {
                continue;
            };
            let cell = cell_of(top.file.translation, settings.cell_metres);
            let members = partition.cells.entry(cell).or_default();
            let mut stack = vec![*root];
            while let Some(guid) = stack.pop() {
                let Some(entity) = entities.entities.get(&guid) else {
                    continue;
                };
                if Some(guid) == settings.camera {
                    partition.start = top.file.translation;
                }
                members.push(entity.path.clone());
                stack.extend(entity.children.iter().copied());
            }
            members.sort_unstable();
        }
        partition
    }

    /// The partition as text, one line each: `start <x> <y> <z>`, `cell <x>_<z> <path>`,
    /// `problem <text>`. What the converters store.
    #[must_use]
    pub fn encode(&self) -> String {
        let [x, y, z] = self.start;
        let mut text = format!("start {x} {y} {z}\n");
        for (cell, members) in &self.cells {
            for member in members {
                text.push_str("cell ");
                text.push_str(&cell_name(*cell));
                text.push(' ');
                text.push_str(member);
                text.push('\n');
            }
        }
        for problem in &self.problems {
            text.push_str("problem ");
            text.push_str(problem);
            text.push('\n');
        }
        text
    }

    /// Reads what [`Partition::encode`] wrote.
    #[must_use]
    pub fn decode(text: &str) -> Self {
        let mut partition = Self::default();
        for line in text.lines() {
            match line.split_once(' ') {
                Some(("start", point)) => {
                    let mut numbers = point.split(' ').filter_map(|number| number.parse().ok());
                    partition.start = [0; 3].map(|_| numbers.next().unwrap_or_default());
                }
                Some(("cell", rest)) => {
                    if let Some((cell, path)) = rest.split_once(' ')
                        && let Some(cell) = parse_cell(cell)
                    {
                        partition
                            .cells
                            .entry(cell)
                            .or_default()
                            .push(path.to_owned());
                    }
                }
                Some(("problem", problem)) => partition.problems.push(problem.to_owned()),
                _ => {}
            }
        }
        partition
    }
}

fn one_line(text: &str) -> String {
    text.replace(['\n', '\r'], " ")
}

/// The meshes a cell's entities place.
pub fn meshes<'a>(members: impl IntoIterator<Item = &'a EntityFile>) -> BTreeSet<AssetGuid> {
    members.into_iter().filter_map(|file| file.mesh).collect()
}

/// The textures a material shows, each with whether it is colour: a texture shown as colour
/// anywhere is decoded as sRGB.
#[must_use]
pub fn material_textures(material: &MaterialFile) -> Vec<(AssetGuid, bool)> {
    let mut textures: BTreeMap<AssetGuid, bool> = BTreeMap::new();
    for texture in [material.occlusion_roughness_metal, material.normal_directx]
        .into_iter()
        .flatten()
    {
        textures.entry(texture).or_insert(false);
    }
    for texture in [material.base_color, material.emissive]
        .into_iter()
        .flatten()
    {
        textures.insert(texture, true);
    }
    textures.into_iter().collect()
}

/// What a cell is made from: its entity files, each mesh's materials and each material's
/// textures, as read; a failed read is why.
pub struct CellInputs<'a> {
    pub scene: &'a str,
    pub coord: CellCoord,
    pub members: Vec<(String, Result<EntityFile, String>)>,
    /// The names of each mesh's materials, by mesh.
    pub mesh_materials: &'a BTreeMap<AssetGuid, Result<Vec<String>, String>>,
    /// Each material's textures, by material; a material with no file is an error.
    pub material_textures: &'a BTreeMap<AssetGuid, Result<Vec<(AssetGuid, bool)>, String>>,
}

/// Interns assets into a table, each once, in the order first asked for.
#[derive(Default)]
struct Interner {
    indices: BTreeMap<AssetRef, AssetIndex>,
    table: CellTable,
}

impl Interner {
    fn intern(&mut self, asset: AssetRef, kind: AssetKind) -> AssetIndex {
        if let Some(index) = self.indices.get(&asset) {
            return *index;
        }
        let index = AssetIndex::try_from(self.table.assets.len()).unwrap_or(AssetIndex::MAX);
        self.indices.insert(asset, index);
        self.table.assets.push(asset);
        self.table.kinds.push(kind);
        index
    }
}

/// A cell made from what it needs.
#[must_use]
pub fn build_cell(inputs: CellInputs<'_>) -> Cell {
    let mut interner = Interner::default();
    inputs.scene.clone_into(&mut interner.table.scene);
    interner.table.coord = inputs.coord;
    let mut body = CellBody::default();
    let mut meshes = Vec::new();
    for (path, file) in inputs.members {
        let file = match file {
            Ok(file) => file,
            Err(why) => {
                body.problems.push(one_line(&format!("{path}: {why}")));
                continue;
            }
        };
        let Some(guid) = guid_of(&path) else {
            body.problems
                .push(format!("{path}: the file's name is no GUID"));
            continue;
        };
        if let Some(mesh) = file.mesh
            && !meshes.contains(&mesh)
        {
            meshes.push(mesh);
        }
        for (asset, kind) in [
            (file.scene, AssetKind::Prefab),
            (file.mesh, AssetKind::Mesh),
            (
                file.character.as_ref().map(|character| character.file),
                AssetKind::Character,
            ),
        ] {
            if let Some(asset) = asset {
                interner.intern(asset, kind);
            }
        }
        let file = file.map_refs(|asset| {
            interner
                .indices
                .get(&asset)
                .copied()
                .unwrap_or(AssetIndex::MAX)
        });
        body.entities.push(CellEntity { guid, file });
    }
    for mesh in meshes {
        match inputs.mesh_materials.get(&mesh) {
            Some(Ok(names)) => {
                for name in names {
                    let Some(material) = material_of(name) else {
                        body.problems.push(one_line(&format!(
                            "{mesh} names the material {name}, which is no GUID"
                        )));
                        continue;
                    };
                    intern_material(
                        &mut interner,
                        &mut body.problems,
                        mesh,
                        material,
                        inputs.material_textures,
                    );
                }
            }
            Some(Err(why)) => body
                .problems
                .push(one_line(&format!("{mesh}'s materials are unknown: {why}"))),
            None => body
                .problems
                .push(format!("{mesh}'s materials were not read")),
        }
    }
    Cell {
        table: interner.table,
        body,
    }
}

/// Interns a material a mesh names and its textures, or tells why it cannot.
fn intern_material(
    interner: &mut Interner,
    problems: &mut Vec<String>,
    mesh: AssetGuid,
    material: AssetGuid,
    material_textures: &BTreeMap<AssetGuid, Result<Vec<(AssetGuid, bool)>, String>>,
) {
    match material_textures.get(&material) {
        Some(Ok(textures)) => {
            interner.intern(material, AssetKind::Material);
            for (texture, colour) in textures {
                let kind = if *colour {
                    AssetKind::ColourTexture
                } else {
                    AssetKind::DataTexture
                };
                interner.intern(*texture, kind);
            }
        }
        Some(Err(why)) => problems.push(one_line(&format!(
            "{mesh} names the material {material}, which could not be read: {why}"
        ))),
        None => problems.push(format!(
            "{mesh} names the material {material}, which has no file"
        )),
    }
}

/// The GUID an entity file's name gives.
fn guid_of(path: &str) -> Option<Uuid> {
    let name = path.rsplit(['/', '\\']).next()?;
    Uuid::parse_str(name.strip_suffix(crate::ENTITY_SUFFIX)?).ok()
}

/// A scene's world index, from its settings, its partition and its cells' archives.
///
/// # Errors
///
/// A cell's archive cannot be read.
pub fn build_world(
    scene: &str,
    settings: SceneFile,
    partition: &Partition,
    cells: &[(CellCoord, Vec<u8>)],
) -> Result<WorldIndex, ReadArchiveError> {
    let mut world = WorldIndex {
        scene: scene.to_owned(),
        start: partition.start,
        problems: partition.problems.clone(),
        ..WorldIndex::default()
    };
    for (coord, bytes) in cells {
        let cell = read_cell(bytes)?;
        let mut bounds: Option<Aabb> = None;
        let linked = cell.scene_entities();
        for root in &linked.roots {
            let Some(top) = linked.entities.get(root) else {
                continue;
            };
            let point = top.file.translation;
            let grown = bounds.get_or_insert(Aabb {
                min: point,
                max: point,
            });
            for axis in 0..3 {
                if let (Some(min), Some(max), Some(value)) = (
                    grown.min.get_mut(axis),
                    grown.max.get_mut(axis),
                    point.get(axis),
                ) {
                    *min = min.min(*value);
                    *max = max.max(*value);
                }
            }
        }
        let mut bounds = bounds.unwrap_or_default();
        if let Some(metres) = settings.cell_metres.filter(|metres| *metres > 0.0) {
            #[expect(clippy::cast_precision_loss, reason = "cells far past 2^24 are not")]
            let edge = |index: i32| index as f32 * metres;
            let [x, z] = *coord;
            bounds.min[0] = edge(x);
            bounds.max[0] = edge(x + 1);
            bounds.min[2] = edge(z);
            bounds.max[2] = edge(z + 1);
        }
        world.cells.push(WorldCell {
            coord: *coord,
            bounds,
            hlod: None,
            archive: cell_path(scene, *coord),
            key: *blake3::hash(bytes).as_bytes(),
        });
    }
    world.settings = settings;
    Ok(world)
}

/// A scene's world index and cells, made from a checkout's files: what the converters make,
/// for a player beside the checkout.
pub struct CheckoutWorld {
    /// The world index's file.
    pub world: Vec<u8>,
    /// Each cell's file.
    pub cells: BTreeMap<CellCoord, Vec<u8>>,
}

/// Makes a scene's world index and cells from a project folder whose assets `assets` lists.
/// Meshes are read for their materials' names only, a GLB's JSON, not its buffers.
///
/// # Errors
///
/// A folder that exists could not be listed, or archiving failed.
pub fn world_from_folder(
    project: &Path,
    scene: &str,
    assets: &AssetPaths,
) -> io::Result<CheckoutWorld> {
    let settings_path = project.join("scenes").join(format!("{scene}.scene.json"));
    let mut problems = Vec::new();
    let settings = if settings_path.is_file() {
        match fs::read(&settings_path)
            .map_err(|error| error.to_string())
            .and_then(|json| serde_json::from_slice(&json).map_err(|error| error.to_string()))
        {
            Ok(settings) => settings,
            Err(why) => {
                problems.push(one_line(&format!("{}: {why}", settings_path.display())));
                SceneFile::default()
            }
        }
    } else {
        SceneFile::default()
    };
    let relative = |file: &Path| slashed(file.strip_prefix(project).unwrap_or(file));
    let files = entity_files(&project.join("scenes").join(scene))?
        .into_iter()
        .map(|file| {
            let read = fs::read(&file);
            (relative(&file), read)
        })
        .collect::<Vec<_>>();
    let entities = SceneEntities::from_json(files);
    let mut partition = Partition::new(&entities, &settings);
    partition.problems.extend(problems);
    let mut mesh_materials = BTreeMap::new();
    let mut textures = BTreeMap::new();
    let mut cells = BTreeMap::new();
    for (coord, members) in &partition.cells {
        let members: Vec<(String, Result<EntityFile, String>)> = members
            .iter()
            .filter_map(|path| {
                let guid = guid_of(path)?;
                let entity = entities.entities.get(&guid)?;
                Some((path.clone(), Ok(entity.file.clone())))
            })
            .collect();
        for mesh in meshes(members.iter().filter_map(|(_, file)| file.as_ref().ok())) {
            if mesh_materials.contains_key(&mesh) {
                continue;
            }
            let names = assets.get(mesh).map_or_else(
                || Err(format!("no file carries the mesh {mesh}")),
                |path| material_names_on_disk(&project.join(path)),
            );
            for material in names.iter().flatten().filter_map(|name| material_of(name)) {
                textures.entry(material).or_insert_with(|| {
                    assets.get(material).map_or_else(
                        || Err("no file".to_owned()),
                        |path| textures_on_disk(&project.join(path)),
                    )
                });
            }
            mesh_materials.insert(mesh, names);
        }
        let cell = build_cell(CellInputs {
            scene,
            coord: *coord,
            members,
            mesh_materials: &mesh_materials,
            material_textures: &textures,
        });
        cells.insert(*coord, write_cell(&cell).map_err(io::Error::other)?);
    }
    let made: Vec<(CellCoord, Vec<u8>)> = cells
        .iter()
        .map(|(coord, bytes)| (*coord, bytes.clone()))
        .collect();
    let world = build_world(scene, settings, &partition, &made).map_err(io::Error::other)?;
    Ok(CheckoutWorld {
        world: write_archive(&world).map_err(io::Error::other)?,
        cells,
    })
}

/// The textures of a material file on disk.
fn textures_on_disk(file: &Path) -> Result<Vec<(AssetGuid, bool)>, String> {
    if !file.is_file() {
        return Err("no file".to_owned());
    }
    let json = fs::read(file).map_err(|error| error.to_string())?;
    let material: MaterialFile =
        serde_json::from_slice(&json).map_err(|error| error.to_string())?;
    Ok(material_textures(&material))
}

/// Reads a world index.
///
/// # Errors
///
/// It is not a world index, of another schema version, or damaged.
pub fn read_world(bytes: &[u8]) -> Result<WorldIndex, ReadArchiveError> {
    read_archive(bytes)
}

/// A settings file's archive's contents, or the defaults when there is none.
///
/// # Errors
///
/// The archive is damaged or of another kind.
pub fn settings_of(archive: Option<&[u8]>) -> Result<SceneFile, ReadArchiveError> {
    archive.map_or_else(|| Ok(SceneFile::default()), read_archive)
}

/// The archive of a settings file's JSON, for tests and tools.
///
/// # Errors
///
/// It is not a scene's settings.
pub fn settings_archive(json: &[u8]) -> Result<Vec<u8>, WriteArchiveError> {
    archive_json::<SceneFile>(json)
}

#[cfg(test)]
mod tests {
    use alloc::collections::BTreeMap;

    use homebase_content::AssetGuid;
    use uuid::Uuid;

    use super::{
        AssetKind, CellInputs, Partition, build_cell, build_world, cell_of, read_cell,
        read_cell_table, read_world, write_cell,
    };
    use crate::archive::write_archive;
    use crate::files::{EntityFile, SceneFile};
    use crate::scene_entities::SceneEntities;

    fn path(number: u128) -> String {
        let guid = Uuid::from_u128(number).to_string();
        format!(
            "scenes/street/{}/{guid}.entity.json",
            guid.get(..2).unwrap()
        )
    }

    fn file(json: &str) -> EntityFile {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn trees_go_whole_to_the_cell_their_top_stands_in() {
        let settings = SceneFile {
            cell_metres: Some(10.0),
            camera: Some(Uuid::from_u128(2)),
            ..SceneFile::default()
        };
        let parent = Uuid::from_u128(1);
        let entities = SceneEntities::from_files([
            (
                path(1),
                Ok::<_, String>(file(r#"{"name": "table", "translation": [-5, 0, 15]}"#)),
            ),
            (
                path(2),
                Ok(file(&format!(
                    r#"{{"name": "camera", "parent": "{parent}", "translation": [100, 0, 0]}}"#
                ))),
            ),
            (
                path(3),
                Ok(file(r#"{"name": "lamp", "translation": [3, 9, 3]}"#)),
            ),
        ]);
        let partition = Partition::new(&entities, &settings);
        assert_eq!(partition.cells[&[-1, 1]], [path(1), path(2)]);
        assert_eq!(partition.cells[&[0, 0]], [path(3)]);
        assert_eq!(
            partition.start,
            [-5.0, 0.0, 15.0],
            "the camera's top entity"
        );
        assert_eq!(Partition::decode(&partition.encode()), partition);
        assert_eq!(cell_of([1.0, 2.0, 3.0], None), [0, 0], "one cell");
    }

    #[test]
    fn a_cell_interns_its_assets_once_and_reads_back() {
        let [cup, mesh, material, gone, colour, normals] =
            [11, 12, 13, 14, 15, 16].map(AssetGuid::from_u128);
        let mesh_materials = BTreeMap::from([(
            mesh,
            Ok(vec![
                material.to_string(),
                gone.to_string(),
                "not a guid".to_owned(),
            ]),
        )]);
        let material_textures =
            BTreeMap::from([(material, Ok(vec![(colour, true), (normals, false)]))]);
        let glass = format!(r#"{{"name": "glass", "mesh": "{mesh}", "scene": "{cup}"}}"#);
        let cell = build_cell(CellInputs {
            scene: "street",
            coord: [0, 0],
            members: vec![
                (path(1), Ok(file(&glass))),
                (path(2), Ok(file(&glass))),
                (path(3), Err("not JSON".to_owned())),
            ],
            mesh_materials: &mesh_materials,
            material_textures: &material_textures,
        });
        assert_eq!(cell.table.assets, [cup, mesh, material, colour, normals]);
        assert_eq!(
            cell.table.kinds,
            [
                AssetKind::Prefab,
                AssetKind::Mesh,
                AssetKind::Material,
                AssetKind::ColourTexture,
                AssetKind::DataTexture
            ]
        );
        assert_eq!(
            cell.body.entities[1].file.mesh,
            Some(1),
            "an index, not a path"
        );
        assert_eq!(
            cell.body.problems.len(),
            3,
            "the bad file, the missing material, the name that is no GUID"
        );
        let bytes = write_cell(&cell).unwrap();
        assert_eq!(read_cell_table(&bytes).unwrap(), cell.table);
        let read = read_cell(&bytes).unwrap();
        assert_eq!(read, cell);
        let linked = read.scene_entities();
        assert_eq!(linked.entities[&Uuid::from_u128(1)].file.mesh, Some(mesh));

        let settings = SceneFile::default();
        let partition = Partition::default();
        let world = build_world("street", settings, &partition, &[([0, 0], bytes)]).unwrap();
        let read = read_world(&write_archive(&world).unwrap()).unwrap();
        assert_eq!(read.cells[0].archive, "scenes/street.cells/0_0.cell.rkyv");
        assert_eq!(read, world);
    }
}
