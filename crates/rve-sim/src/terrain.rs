//! The loaded part of the world: which chunks are in memory, and what
//! clients have been shown of them.

use bevy_ecs::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use rve_protocol::{BlockId, BlockPos, Bytes, client::SimToClient};
use rve_voxel::{BlockRegistry, Chunk, ChunkPos, VoxelWorld};

use crate::{
    app::{App, Step},
    base::{Blocks, Clock, Outbox},
};

/// Chunk layers kept loaded above and below an anchor.
const VERTICAL_RADIUS: i32 = 3;
/// Bounds on jobs handed to the worker actors at once. Low enough that a
/// player who moves is not stuck behind a queue of stale work.
const MAX_GENERATING: usize = 32;
const MAX_MESHING: usize = 12;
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
}

#[derive(Resource, Default)]
pub struct Terrain {
    pub voxels: VoxelWorld,
    pub meta: FxHashMap<ChunkPos, ChunkMeta>,
    pub generating: FxHashSet<ChunkPos>,
    pub meshing: usize,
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

    /// Has every visible chunk meshed again, for a client that has nothing.
    pub fn show_again(&mut self) {
        for meta in self.meta.values_mut() {
            meta.meshed = None;
        }
    }

    /// Takes in a chunk the generator produced.
    pub fn generated(&mut self, pos: ChunkPos, chunk: Chunk) {
        self.generating.remove(&pos);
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

/// Something chunks are kept loaded around: a player, usually.
#[derive(Clone, Copy)]
pub struct Anchor {
    pub chunk: ChunkPos,
    /// How far, in chunks, geometry is shown.
    pub view_radius: i32,
}

/// Who wants chunks this tick. Rebuilt every tick by the subsystems that
/// have a reason to keep part of the world loaded.
#[derive(Resource, Default)]
pub struct Anchors(pub Vec<Anchor>);

pub fn install(app: &mut App) {
    app.world.init_resource::<Terrain>();
    app.world.init_resource::<Anchors>();
    app.add_systems(Step::Terrain, stream);
    app.add_systems(Step::Publish, publish_blocks);
}

/// Decides which chunks to generate, mesh and forget, based on where the
/// anchors are.
fn stream(mut anchors: ResMut<Anchors>, clock: Res<Clock>, mut terrain: ResMut<Terrain>, mut outbox: ResMut<Outbox>) {
    let terrain = &mut *terrain;
    let anchors = std::mem::take(&mut anchors.0);

    let mut to_generate: Vec<(i32, ChunkPos)> = Vec::new();
    // Chunks already on screen come first, so edits show up at once.
    let mut to_mesh: Vec<(bool, i32, ChunkPos)> = Vec::new();
    for &Anchor { chunk: center, view_radius: radius } in &anchors {
        // Meshing a chunk needs its neighbours, so data extends one further.
        let reach = radius + 1;
        for dy in -VERTICAL_RADIUS - 1..=VERTICAL_RADIUS + 1 {
            for dz in -reach..=reach {
                for dx in -reach..=reach {
                    let flat = dx * dx + dz * dz;
                    if flat > reach * reach + reach {
                        continue;
                    }
                    let pos = center.offset(dx, dy, dz);
                    let distance = flat + 4 * dy * dy;
                    let Some(meta) = terrain.meta.get(&pos) else {
                        if !terrain.generating.contains(&pos) {
                            to_generate.push((distance, pos));
                        }
                        continue;
                    };
                    let visible = flat <= radius * radius + radius && dy.abs() <= VERTICAL_RADIUS;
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
        if terrain.generating.len() >= MAX_GENERATING {
            break;
        }
        if terrain.generating.insert(pos) {
            outbox.generate.push(pos);
        }
    }

    to_mesh.sort_unstable_by_key(|(fresh, distance, pos)| (*fresh, *distance, pos.to_array()));
    for (_, _, pos) in to_mesh {
        if terrain.meshing >= MAX_MESHING {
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
            outbox.mesh.push((pos, revision, chunk));
        }
    }

    if clock.tick.is_multiple_of(UNLOAD_INTERVAL) && !anchors.is_empty() {
        let wanted = |pos: ChunkPos| {
            anchors.iter().any(|&Anchor { chunk: center, view_radius: radius }| {
                let (dx, dy, dz) = (pos.x - center.x, pos.y - center.y, pos.z - center.z);
                let reach = radius + 3;
                dx * dx + dz * dz <= reach * reach && dy.abs() <= VERTICAL_RADIUS + 3
            })
        };
        let stale: Vec<ChunkPos> = terrain.meta.keys().copied().filter(|pos| !wanted(*pos)).collect();
        for pos in stale {
            let meta = terrain.meta.get_mut(&pos).expect("just listed");
            if std::mem::take(&mut meta.shown) {
                outbox.broadcast(SimToClient::ChunkUnload { pos: pos.to_array() });
            }
            meta.meshed = None;
            // Edited chunks stay in memory until there is a save file to
            // put them in; untouched ones can simply be generated again.
            if !meta.modified && !meta.meshing {
                terrain.meta.remove(&pos);
                terrain.voxels.remove(pos);
            }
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

/// Sends the block table to clients and the mesher when it has changed.
fn publish_blocks(mut blocks: ResMut<Blocks>, mut terrain: ResMut<Terrain>, mut outbox: ResMut<Outbox>) {
    if !std::mem::take(&mut blocks.dirty) {
        return;
    }
    let defs = blocks.registry.defs().to_vec();
    outbox.broadcast(SimToClient::Registry { blocks: defs.clone() });
    outbox.registry = Some(defs);
    if std::mem::take(&mut blocks.redefined) {
        for meta in terrain.meta.values_mut() {
            meta.revision += 1;
        }
    }
}
