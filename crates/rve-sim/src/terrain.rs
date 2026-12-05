//! The loaded part of the world: which chunks are in memory, and what
//! clients have been shown of them.

use bevy_ecs::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use rve_protocol::{BlockId, BlockPos, Bytes, LogLevel, client::SimToClient};
use rve_voxel::{BlockRegistry, Chunk, ChunkPos, VoxelWorld, jobs::Job};
use serde::{Deserialize, Serialize};

use crate::{
    app::{App, Step},
    base::{Blocks, Clock, Outbox},
    store::{self, Archive, Loaded},
};

/// Chunk layers shown above and below a player.
const VERTICAL_RADIUS: i32 = 3;
/// Bounds on the jobs under way at once, for each worker that does them.
/// Low enough that a player who moves is not stuck behind a queue of stale
/// work; high enough that no worker waits a tick for the next job.
const FETCHING_PER_WORKER: usize = 24;
const MESHING_PER_WORKER: usize = 10;
/// Ticks between sweeps for chunks nobody is near.
const UNLOAD_INTERVAL: u64 = 20;

#[derive(Default)]
pub struct ChunkMeta {
    /// Bumped whenever the chunk's mesh may have changed.
    pub revision: u32,
    /// Revision of the newest mesh built or being built.
    pub meshed: Option<u32>,
    pub meshing: bool,
    /// Whether clients currently hold geometry for the chunk.
    pub shown: bool,
    /// Whether the chunk differs from what the generator produces.
    pub modified: bool,
    /// Whether it differs from what the world's store holds of it.
    pub unsaved: bool,
}

#[derive(Resource, Default)]
pub struct Terrain {
    pub voxels: VoxelWorld,
    pub meta: FxHashMap<ChunkPos, ChunkMeta>,
    /// Chunks asked for and not yet here, from the generator or the store.
    pub pending: FxHashSet<ChunkPos>,
    pub meshing: usize,
    /// Chunks the world's store holds: those somebody changed. They are
    /// read from there rather than generated.
    stored: FxHashSet<ChunkPos>,
    /// How many jobs can run at once. Zero counts as one.
    workers: usize,
}

/// A chunk somebody changed came back from the world's store.
#[derive(Message, Clone, Copy)]
pub struct ChunkRestored(pub ChunkPos);

/// A changed chunk as the world's store keeps it, in the record
/// `chunk/<x>/<y>/<z>`.
#[derive(Serialize, Deserialize)]
struct ChunkRecord {
    /// The name of each block type in the chunk, by the id it has in
    /// `blocks`. Ids are handed out as mods register blocks, so they can
    /// differ from one session to the next; names do not.
    names: Vec<(BlockId, String)>,
    /// [`Chunk::encode`].
    blocks: Bytes,
}

const RECORDS: &str = "chunk/";
const RECORD_VERSION: u8 = 1;

fn record_key(pos: ChunkPos) -> String {
    format!("{RECORDS}{}/{}/{}", pos.x, pos.y, pos.z)
}

fn parse_key(rest: &str) -> Option<ChunkPos> {
    let mut parts = rest.split('/').map(|part| part.parse::<i32>().ok());
    let pos = ChunkPos::new(parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(pos)
}

impl Terrain {
    /// Replaces a block and schedules the affected chunks for remeshing.
    /// Returns the previous block, or `None` if the position is not loaded.
    pub fn set_block(&mut self, pos: BlockPos, block: BlockId) -> Option<BlockId> {
        let old = self.voxels.set_block(pos, block)?;
        if old == block {
            return Some(old);
        }
        let home = ChunkPos::containing(pos);
        if let Some(meta) = self.meta.get_mut(&home) {
            meta.modified = true;
            meta.unsaved = true;
        }
        // A block on a chunk's border also shapes the faces and shading of
        // the chunks it touches.
        let mut touched = [home; 27];
        let mut count = 0;
        for i in 0..27 {
            let chunk = ChunkPos::containing(pos.offset(i % 3 - 1, i / 3 % 3 - 1, i / 9 - 1));
            if !touched[..count].contains(&chunk) {
                touched[count] = chunk;
                count += 1;
            }
        }
        for chunk in &touched[..count] {
            if let Some(meta) = self.meta.get_mut(chunk) {
                meta.revision += 1;
            }
        }
        Some(old)
    }

    /// Height of the highest solid block in a loaded column.
    pub fn surface_height(&self, registry: &BlockRegistry, x: i32, z: i32) -> Option<i32> {
        let mut loaded = false;
        for y in (-128..256).rev() {
            match self.voxels.block(BlockPos::new(x, y, z)) {
                Some(block) if registry.is_solid(block) => return Some(y),
                Some(_) => loaded = true,
                // Below the loaded part of the column there is nothing to find.
                None if loaded => return None,
                None => {}
            }
        }
        None
    }

    /// Says how many jobs the workers can do at once.
    pub fn set_workers(&mut self, workers: usize) {
        self.workers = workers;
    }

    /// Has every visible chunk meshed again, for a client that has nothing.
    pub fn show_again(&mut self) {
        for meta in self.meta.values_mut() {
            meta.meshed = None;
        }
    }

    /// Takes in a chunk the generator produced.
    pub fn generated(&mut self, pos: ChunkPos, chunk: Chunk) {
        self.pending.remove(&pos);
        // A chunk kept because it was edited wins over a fresh copy.
        if !self.voxels.contains(pos) {
            self.voxels.insert(pos, chunk);
            self.meta.insert(pos, ChunkMeta::default());
        }
    }

    /// Takes in a finished mesh. Returns what to tell clients, if anything.
    pub fn meshed(&mut self, pos: ChunkPos, revision: u32, vertices: Vec<u8>) -> Option<SimToClient> {
        self.meshing = self.meshing.saturating_sub(1);
        let meta = self.meta.get_mut(&pos)?;
        meta.meshing = false;
        // Dropped from view while the job ran, or already outdated by a
        // newer job: not worth sending.
        if meta.meshed != Some(revision) {
            return None;
        }
        let show = !vertices.is_empty();
        if !show && !meta.shown {
            return None;
        }
        meta.shown = show;
        Some(SimToClient::ChunkMesh { pos: pos.to_array(), vertices: Bytes(vertices) })
    }
}

/// Something chunks are kept loaded around: a player, or a machine.
#[derive(Clone, Copy)]
pub struct Anchor {
    pub chunk: ChunkPos,
    /// How far the world is wanted, in chunks: horizontally, and in layers
    /// above and below. Terrain is loaded one chunk further, because a
    /// chunk's mesh depends on its neighbours.
    pub radius: i32,
    pub layers: i32,
    /// Whether the terrain is shown to clients, or only kept in memory.
    pub seen: bool,
}

impl Anchor {
    /// What a player sees.
    pub fn view(chunk: ChunkPos, view_radius: i32) -> Anchor {
        Anchor { chunk, radius: view_radius, layers: VERTICAL_RADIUS, seen: true }
    }

    /// Keeps a chunk and its neighbours in memory without showing them.
    pub fn unseen(chunk: ChunkPos) -> Anchor {
        Anchor { chunk, radius: 0, layers: 0, seen: false }
    }
}

/// Who wants chunks this tick. Rebuilt every tick by the subsystems that
/// have a reason to keep part of the world loaded.
#[derive(Resource, Default)]
pub struct Anchors(pub Vec<Anchor>);

pub fn install(app: &mut App) {
    app.world.init_resource::<Terrain>();
    app.world.init_resource::<Anchors>();
    app.world.resource_mut::<Archive>().lazy(RECORDS);
    app.add_message::<ChunkRestored>();
    app.add_systems(Step::Terrain, (restore, stream, save));
    app.add_systems(Step::Publish, publish_blocks);
}

/// Takes in the chunks the world's store sent.
fn restore(
    mut loaded: MessageReader<Loaded>,
    mut restored: MessageWriter<ChunkRestored>,
    mut archive: ResMut<Archive>,
    mut terrain: ResMut<Terrain>,
    mut blocks: ResMut<Blocks>,
    mut outbox: ResMut<Outbox>,
) {
    // On the first tick: learn which chunks the store holds.
    terrain.stored.extend(archive.take_listed(RECORDS).iter().filter_map(|key| parse_key(key)));
    for Loaded { key, value } in loaded.read() {
        let Some(pos) = key.strip_prefix(RECORDS).and_then(parse_key) else { continue };
        terrain.pending.remove(&pos);
        if terrain.voxels.contains(pos) {
            continue;
        }
        match value.as_deref().and_then(|bytes| read_record(bytes, &mut blocks)) {
            Some(chunk) => {
                terrain.voxels.insert(pos, chunk);
                terrain.meta.insert(pos, ChunkMeta { modified: true, ..ChunkMeta::default() });
                restored.write(ChunkRestored(pos));
            }
            // Lost or unreadable: the chunk is generated afresh instead.
            None => {
                terrain.stored.remove(&pos);
                outbox.broadcast(SimToClient::Log {
                    source: "store".into(),
                    level: LogLevel::Warn,
                    text: format!("the saved chunk at {:?} could not be read and was made anew", pos.to_array()),
                });
            }
        }
    }
}

fn read_record(bytes: &[u8], blocks: &mut Blocks) -> Option<Chunk> {
    let record: ChunkRecord = store::decode(bytes, RECORD_VERSION)?;
    let chunk = Chunk::decode(&record.blocks.0)?;
    // Find today's id for each block by its name.
    let mut renamed = Vec::new();
    for (saved, name) in record.names {
        let now = blocks.named(&name)?;
        if now != saved {
            renamed.push((saved, now));
        }
    }
    if renamed.is_empty() {
        return Some(chunk);
    }
    Some(chunk.map(|block| renamed.iter().find(|(saved, _)| *saved == block).map_or(block, |(_, now)| *now)))
}

fn write_record(chunk: &Chunk, registry: &BlockRegistry) -> ChunkRecord {
    let names = chunk.kinds().filter_map(|block| Some((block, registry.get(block)?.name.clone()))).collect();
    ChunkRecord { names, blocks: Bytes(chunk.encode()) }
}

/// Writes the chunks that changed to the world's store.
fn save(mut archive: ResMut<Archive>, mut terrain: ResMut<Terrain>, blocks: Res<Blocks>) {
    if !archive.due() {
        return;
    }
    let Terrain { voxels, meta, stored, .. } = &mut *terrain;
    for (pos, meta) in meta.iter_mut().filter(|(_, meta)| meta.unsaved) {
        let Some(chunk) = voxels.chunk(*pos) else { continue };
        archive.put(record_key(*pos), RECORD_VERSION, &write_record(chunk, &blocks.registry));
        stored.insert(*pos);
        meta.unsaved = false;
    }
}

/// Decides which chunks to fetch, mesh and forget, based on where the
/// anchors are.
fn stream(
    mut anchors: ResMut<Anchors>,
    clock: Res<Clock>,
    blocks: Res<Blocks>,
    mut terrain: ResMut<Terrain>,
    mut archive: ResMut<Archive>,
    mut outbox: ResMut<Outbox>,
) {
    let terrain = &mut *terrain;
    let anchors = std::mem::take(&mut anchors.0);
    let max_fetching = FETCHING_PER_WORKER * terrain.workers.clamp(1, 4);
    let max_meshing = MESHING_PER_WORKER * terrain.workers.clamp(1, 4);

    let mut to_generate: Vec<(i32, ChunkPos)> = Vec::new();
    // Chunks already on screen come first, so edits show up at once.
    let mut to_mesh: Vec<(bool, i32, ChunkPos)> = Vec::new();
    for &Anchor { chunk: center, radius, layers, seen } in &anchors {
        // Meshing a chunk needs its neighbours, so data extends one further.
        let reach = radius + 1;
        for dy in -layers - 1..=layers + 1 {
            for dz in -reach..=reach {
                for dx in -reach..=reach {
                    let flat = dx * dx + dz * dz;
                    if flat > reach * reach + reach {
                        continue;
                    }
                    let pos = center.offset(dx, dy, dz);
                    let distance = flat + 4 * dy * dy;
                    let Some(meta) = terrain.meta.get(&pos) else {
                        if !terrain.pending.contains(&pos) {
                            to_generate.push((distance, pos));
                        }
                        continue;
                    };
                    let visible = seen && flat <= radius * radius + radius && dy.abs() <= layers;
                    if visible && !meta.meshing && meta.meshed != Some(meta.revision) {
                        to_mesh.push((!meta.shown, distance, pos));
                    }
                }
            }
        }
    }

    to_generate.sort_unstable_by_key(|(distance, pos)| (*distance, pos.to_array()));
    to_generate.dedup_by_key(|(_, pos)| *pos);
    for (_, pos) in to_generate {
        if terrain.pending.len() >= max_fetching {
            break;
        }
        if !terrain.pending.insert(pos) {
            continue;
        }
        if terrain.stored.contains(&pos) {
            archive.request(record_key(pos));
        } else {
            outbox.jobs.push(Job::Generate { pos });
        }
    }

    to_mesh.sort_unstable_by_key(|(fresh, distance, pos)| (*fresh, *distance, pos.to_array()));
    for (_, _, pos) in to_mesh {
        if terrain.meshing >= max_meshing {
            break;
        }
        let revision = terrain.meta[&pos].revision;
        if terrain.meta[&pos].meshed == Some(revision) {
            continue; // listed twice, by two anchors
        }
        if mesh_is_empty(&terrain.voxels, pos) {
            let meta = terrain.meta.get_mut(&pos).expect("listed above");
            meta.meshed = Some(revision);
            if std::mem::take(&mut meta.shown) {
                outbox.broadcast(SimToClient::ChunkMesh { pos: pos.to_array(), vertices: Default::default() });
            }
        } else if let Some(chunk) = terrain.voxels.padded(pos) {
            let meta = terrain.meta.get_mut(&pos).expect("listed above");
            meta.meshed = Some(revision);
            meta.meshing = true;
            terrain.meshing += 1;
            outbox.jobs.push(Job::Mesh { pos, revision, chunk });
        }
    }

    if clock.tick.is_multiple_of(UNLOAD_INTERVAL) && !anchors.is_empty() {
        let wanted = |pos: ChunkPos| {
            anchors.iter().any(|&Anchor { chunk: center, radius, layers, .. }| {
                let (dx, dy, dz) = (pos.x - center.x, pos.y - center.y, pos.z - center.z);
                let reach = radius + 3;
                dx * dx + dz * dz <= reach * reach && dy.abs() <= layers + 3
            })
        };
        let stale: Vec<ChunkPos> = terrain.meta.keys().copied().filter(|pos| !wanted(*pos)).collect();
        for pos in stale {
            let meta = terrain.meta.get_mut(&pos).expect("just listed");
            if std::mem::take(&mut meta.shown) {
                outbox.broadcast(SimToClient::ChunkUnload { pos: pos.to_array() });
            }
            meta.meshed = None;
            if meta.meshing {
                continue;
            }
            // An untouched chunk can simply be generated again. An edited
            // one is forgotten only if the store has it; without a store
            // it stays in memory.
            if meta.modified {
                if !archive.enabled() {
                    continue;
                }
                if meta.unsaved
                    && let Some(chunk) = terrain.voxels.chunk(pos)
                {
                    archive.put(record_key(pos), RECORD_VERSION, &write_record(chunk, &blocks.registry));
                    terrain.stored.insert(pos);
                }
            }
            terrain.meta.remove(&pos);
            terrain.voxels.remove(pos);
        }
    }
}

/// Cheap test for chunks whose mesh is certainly empty, to avoid copying
/// them for the mesher: all air, or solid and surrounded by solid.
fn mesh_is_empty(voxels: &VoxelWorld, pos: ChunkPos) -> bool {
    let uniform = |p: ChunkPos| voxels.chunk(p).and_then(|c| c.uniform());
    match uniform(pos) {
        Some(block) if block.is_air() => true,
        Some(_) => [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)]
            .into_iter()
            .all(|(dx, dy, dz)| uniform(pos.offset(dx, dy, dz)).is_some_and(|b| !b.is_air())),
        None => false,
    }
}

/// Sends the block table to clients and the workers when it has changed.
fn publish_blocks(mut blocks: ResMut<Blocks>, mut terrain: ResMut<Terrain>, mut outbox: ResMut<Outbox>) {
    if !std::mem::take(&mut blocks.dirty) {
        return;
    }
    let defs = blocks.registry.defs().to_vec();
    outbox.broadcast(SimToClient::Registry { blocks: defs.clone() });
    outbox.jobs.push(Job::Blocks(defs));
    if std::mem::take(&mut blocks.redefined) {
        for meta in terrain.meta.values_mut() {
            meta.revision += 1;
        }
    }
}
