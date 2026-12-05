use rustc_hash::FxHashMap;
use rve_protocol::{BlockId, BlockPos};

use crate::{CHUNK_SIZE, Chunk, ChunkPos, split};

/// The loaded part of a world: a sparse map of chunks.
#[derive(Default)]
pub struct VoxelWorld {
    chunks: FxHashMap<ChunkPos, Chunk>,
}

impl VoxelWorld {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    pub fn contains(&self, pos: ChunkPos) -> bool {
        self.chunks.contains_key(&pos)
    }

    pub fn chunk(&self, pos: ChunkPos) -> Option<&Chunk> {
        self.chunks.get(&pos)
    }

    pub fn insert(&mut self, pos: ChunkPos, chunk: Chunk) -> Option<Chunk> {
        self.chunks.insert(pos, chunk)
    }

    pub fn remove(&mut self, pos: ChunkPos) -> Option<Chunk> {
        self.chunks.remove(&pos)
    }

    pub fn positions(&self) -> impl Iterator<Item = ChunkPos> + '_ {
        self.chunks.keys().copied()
    }

    /// The block at a position, or `None` if its chunk is not loaded.
    pub fn block(&self, pos: BlockPos) -> Option<BlockId> {
        let (chunk, index) = split(pos);
        self.chunks.get(&chunk).map(|c| c.get(index))
    }

    /// Replaces a block and returns the previous one, or `None` if the chunk
    /// is not loaded (in which case nothing changes).
    pub fn set_block(&mut self, pos: BlockPos, id: BlockId) -> Option<BlockId> {
        let (chunk, index) = split(pos);
        self.chunks.get_mut(&chunk).map(|c| c.set(index, id))
    }

    /// Copies a chunk together with a one-block border from its neighbours,
    /// which is everything meshing needs. Returns `None` unless the chunk
    /// and all 26 neighbours are loaded.
    pub fn padded(&self, pos: ChunkPos) -> Option<PaddedChunk> {
        let mut near: [Option<&Chunk>; 27] = [None; 27];
        for (i, slot) in near.iter_mut().enumerate() {
            let (dx, dy, dz) = (i as i32 % 3 - 1, i as i32 / 9 - 1, i as i32 / 3 % 3 - 1);
            *slot = Some(self.chunks.get(&pos.offset(dx, dy, dz))?);
        }
        // Which neighbour, and which coordinate within it, a padded
        // coordinate in -1..=CHUNK_SIZE refers to.
        let locate = |v: i32| -> (usize, usize) {
            if v < 0 {
                (0, (CHUNK_SIZE - 1) as usize)
            } else if v >= CHUNK_SIZE {
                (2, 0)
            } else {
                (1, v as usize)
            }
        };
        let mut blocks = Vec::with_capacity(PADDED_SIZE * PADDED_SIZE * PADDED_SIZE);
        for y in -1..=CHUNK_SIZE {
            let (cy, ly) = locate(y);
            for z in -1..=CHUNK_SIZE {
                let (cz, lz) = locate(z);
                for x in -1..=CHUNK_SIZE {
                    let (cx, lx) = locate(x);
                    let chunk = near[cx + cz * 3 + cy * 9].expect("checked above");
                    blocks.push(chunk.get(crate::local_index(lx, ly, lz)));
                }
            }
        }
        Some(PaddedChunk { blocks })
    }
}

/// Edge length of a [`PaddedChunk`].
pub const PADDED_SIZE: usize = CHUNK_SIZE as usize + 2;

/// A self-contained copy of a chunk and the blocks that touch it.
///
/// Being a plain value, it can be sent to a meshing actor in another isolate.
#[derive(Clone)]
pub struct PaddedChunk {
    blocks: Vec<BlockId>,
}

impl PaddedChunk {
    /// A padded chunk filled with one block type.
    pub fn filled(id: BlockId) -> Self {
        Self { blocks: vec![id; PADDED_SIZE * PADDED_SIZE * PADDED_SIZE] }
    }

    /// Coordinates are chunk-local and may range over `-1..=CHUNK_SIZE`.
    #[inline]
    pub fn get(&self, x: i32, y: i32, z: i32) -> BlockId {
        self.blocks[Self::index(x, y, z)]
    }

    pub fn set(&mut self, x: i32, y: i32, z: i32, id: BlockId) {
        self.blocks[Self::index(x, y, z)] = id;
    }

    #[inline]
    fn index(x: i32, y: i32, z: i32) -> usize {
        (x + 1) as usize + (z + 1) as usize * PADDED_SIZE + (y + 1) as usize * PADDED_SIZE * PADDED_SIZE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_round_trip_across_chunk_borders() {
        let mut world = VoxelWorld::new();
        assert_eq!(world.set_block(BlockPos::new(0, 0, 0), BlockId(1)), None);
        world.insert(ChunkPos::new(0, 0, 0), Chunk::Uniform(BlockId::AIR));
        world.insert(ChunkPos::new(-1, 0, 0), Chunk::Uniform(BlockId::AIR));
        assert_eq!(world.set_block(BlockPos::new(-1, 5, 5), BlockId(2)), Some(BlockId::AIR));
        assert_eq!(world.block(BlockPos::new(-1, 5, 5)), Some(BlockId(2)));
        assert_eq!(world.block(BlockPos::new(0, 5, 5)), Some(BlockId::AIR));
        assert_eq!(world.block(BlockPos::new(0, 40, 0)), None);
    }

    #[test]
    fn padded_copy_includes_neighbours() {
        let mut world = VoxelWorld::new();
        for i in 0..27 {
            world.insert(ChunkPos::new(i % 3 - 1, i / 9 - 1, i / 3 % 3 - 1), Chunk::Uniform(BlockId::AIR));
        }
        assert!(world.padded(ChunkPos::new(1, 0, 0)).is_none(), "missing neighbours");
        world.set_block(BlockPos::new(-1, 0, 0), BlockId(1));
        world.set_block(BlockPos::new(32, 32, 32), BlockId(2));
        world.set_block(BlockPos::new(7, 8, 9), BlockId(3));
        let padded = world.padded(ChunkPos::new(0, 0, 0)).unwrap();
        assert_eq!(padded.get(-1, 0, 0), BlockId(1));
        assert_eq!(padded.get(32, 32, 32), BlockId(2));
        assert_eq!(padded.get(7, 8, 9), BlockId(3));
        assert_eq!(padded.get(0, 0, 0), BlockId::AIR);
    }
}
