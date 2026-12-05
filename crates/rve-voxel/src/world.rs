use rustc_hash::FxHashMap;
use rve_protocol::{BlockId, BlockPos};

use crate::{CHUNK_SIZE, Chunk, ChunkPos, local_index, split};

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

    pub fn chunk_mut(&mut self, pos: ChunkPos) -> Option<&mut Chunk> {
        self.chunks.get_mut(&pos)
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
        const N: usize = CHUNK_SIZE as usize;
        // Indexed by x + 3z + 9y, each from 0 (the side below) to 2.
        let mut near = [None; 27];
        for (i, slot) in near.iter_mut().enumerate() {
            let (dx, dy, dz) = (i as i32 % 3 - 1, i as i32 / 9 - 1, i as i32 / 3 % 3 - 1);
            *slot = Some(self.chunks.get(&pos.offset(dx, dy, dz))?);
        }
        let near: [&Chunk; 27] = near.map(|chunk: Option<&Chunk>| chunk.expect("checked above"));

        // Which neighbour, and which coordinate within it, a padded
        // coordinate in 0..PADDED_SIZE refers to.
        let locate = |v: usize| -> (usize, usize) {
            match v {
                0 => (0, N - 1),
                v if v > N => (2, 0),
                v => (1, v - 1),
            }
        };
        let mut blocks = vec![BlockId::AIR; PADDED_VOLUME];
        for (y, layer) in blocks.chunks_exact_mut(PADDED_SIZE * PADDED_SIZE).enumerate() {
            let (cy, ly) = locate(y);
            for (z, row) in layer.chunks_exact_mut(PADDED_SIZE).enumerate() {
                let (cz, lz) = locate(z);
                // A row along x: one block from the chunk on the left, a
                // whole row of the one in the middle, one from the right.
                let chunks = &near[cz * 3 + cy * 9..][..3];
                let start = local_index(0, ly, lz);
                row[0] = chunks[0].get(start + N - 1);
                chunks[1].read(start, &mut row[1..=N]);
                row[N + 1] = chunks[2].get(start);
            }
        }
        Some(PaddedChunk::from_blocks(&blocks))
    }
}

/// Edge length of a [`PaddedChunk`].
pub const PADDED_SIZE: usize = CHUNK_SIZE as usize + 2;
/// Blocks in a [`PaddedChunk`].
pub const PADDED_VOLUME: usize = PADDED_SIZE * PADDED_SIZE * PADDED_SIZE;

/// A self-contained copy of a chunk and the blocks that touch it.
///
/// Being a plain value, it can be sent to a meshing actor in another
/// isolate. It is kept as the bytes it travels as, two per block, so that
/// [`into_bytes`](Self::into_bytes) and [`from_bytes`](Self::from_bytes)
/// cost nothing.
#[derive(Clone, PartialEq, Eq)]
pub struct PaddedChunk {
    /// Block ids, little-endian, x fastest, then z, then y.
    bytes: Vec<u8>,
}

impl PaddedChunk {
    /// A padded chunk filled with one block type.
    pub fn filled(id: BlockId) -> Self {
        Self { bytes: id.0.to_le_bytes().repeat(PADDED_VOLUME) }
    }

    fn from_blocks(blocks: &[BlockId]) -> Self {
        debug_assert_eq!(blocks.len(), PADDED_VOLUME);
        Self { bytes: blocks.iter().flat_map(|block| block.0.to_le_bytes()).collect() }
    }

    /// Coordinates are chunk-local and may range over `-1..=CHUNK_SIZE`.
    #[inline]
    pub fn get(&self, x: i32, y: i32, z: i32) -> BlockId {
        self.at(Self::index(x, y, z))
    }

    pub fn set(&mut self, x: i32, y: i32, z: i32, id: BlockId) {
        let at = 2 * Self::index(x, y, z);
        self.bytes[at..at + 2].copy_from_slice(&id.0.to_le_bytes());
    }

    /// The bytes to send: [`PADDED_VOLUME`] block ids of two bytes each,
    /// little-endian, x varying fastest, then z, then y, each from one
    /// block before the chunk to one block after it.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// The same bytes, borrowed.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The reverse of [`into_bytes`](Self::into_bytes). `None` if there
    /// are not exactly as many bytes as a padded chunk has. Any block ids
    /// are accepted: the mesher draws those it does not know in a colour
    /// that is hard to miss.
    pub fn from_bytes(bytes: Vec<u8>) -> Option<Self> {
        (bytes.len() == 2 * PADDED_VOLUME).then_some(Self { bytes })
    }

    /// The block at an index: `x + 1`, plus `z + 1` and `y + 1` scaled by
    /// the edge length and its square.
    #[inline]
    pub(crate) fn at(&self, index: usize) -> BlockId {
        BlockId(u16::from_le_bytes([self.bytes[2 * index], self.bytes[2 * index + 1]]))
    }

    /// The rows along x, in index order, as bytes.
    pub(crate) fn rows(&self) -> impl Iterator<Item = &[u8]> {
        self.bytes.chunks_exact(2 * PADDED_SIZE)
    }

    #[inline]
    fn index(x: i32, y: i32, z: i32) -> usize {
        (x + 1) as usize + (z + 1) as usize * PADDED_SIZE + (y + 1) as usize * PADDED_SIZE * PADDED_SIZE
    }
}

impl std::fmt::Debug for PaddedChunk {
    /// A summary: the block in the middle and how many blocks are not air.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let filled = self.bytes.chunks_exact(2).filter(|id| id[0] | id[1] != 0).count();
        f.debug_struct("PaddedChunk")
            .field("centre", &self.get(CHUNK_SIZE / 2, CHUNK_SIZE / 2, CHUNK_SIZE / 2))
            .field("filled", &format_args!("{filled} of {PADDED_VOLUME}"))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn neighbourhood() -> impl Iterator<Item = ChunkPos> {
        (0..27).map(|i| ChunkPos::new(i % 3 - 1, i / 9 - 1, i / 3 % 3 - 1))
    }

    #[test]
    fn blocks_round_trip_across_chunk_borders() {
        let mut world = VoxelWorld::new();
        assert_eq!(world.set_block(BlockPos::new(0, 0, 0), BlockId(1)), None);
        world.insert(ChunkPos::new(0, 0, 0), Chunk::filled(BlockId::AIR));
        world.insert(ChunkPos::new(-1, 0, 0), Chunk::filled(BlockId::AIR));
        assert_eq!(world.set_block(BlockPos::new(-1, 5, 5), BlockId(2)), Some(BlockId::AIR));
        assert_eq!(world.block(BlockPos::new(-1, 5, 5)), Some(BlockId(2)));
        assert_eq!(world.block(BlockPos::new(0, 5, 5)), Some(BlockId::AIR));
        assert_eq!(world.block(BlockPos::new(0, 40, 0)), None);
    }

    #[test]
    fn padded_copy_includes_neighbours() {
        let mut world = VoxelWorld::new();
        for pos in neighbourhood() {
            world.insert(pos, Chunk::filled(BlockId::AIR));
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

    /// Every block of a padded chunk, against the slow and obvious way of
    /// finding it, over chunks stored in every representation.
    #[test]
    fn a_padded_copy_agrees_with_block_lookups() {
        let mut world = VoxelWorld::new();
        let mut state = 0x1234_5678u32;
        let mut random = move |n: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) % n
        };
        for (i, pos) in neighbourhood().enumerate() {
            // One block type, a few, or hundreds.
            let kinds = [1, 2, 3, 9, 40, 400][i % 6];
            let blocks: Vec<BlockId> = (0..crate::CHUNK_VOLUME).map(|_| BlockId(random(kinds) as u16 * 7)).collect();
            world.insert(pos, Chunk::from_blocks(&blocks));
        }
        let padded = world.padded(ChunkPos::new(0, 0, 0)).unwrap();
        for y in -1..=CHUNK_SIZE {
            for z in -1..=CHUNK_SIZE {
                for x in -1..=CHUNK_SIZE {
                    assert_eq!(Some(padded.get(x, y, z)), world.block(BlockPos::new(x, y, z)), "{x} {y} {z}");
                }
            }
        }

        let bytes = padded.clone().into_bytes();
        assert_eq!(bytes.len(), 2 * PADDED_VOLUME);
        assert_eq!(bytes[..2], padded.get(-1, -1, -1).0.to_le_bytes());
        assert_eq!(bytes[2..4], padded.get(0, -1, -1).0.to_le_bytes());
        assert_eq!(bytes[2 * PADDED_SIZE..][..2], padded.get(-1, -1, 0).0.to_le_bytes());
        assert_eq!(PaddedChunk::from_bytes(bytes.clone()), Some(padded));
        assert!(PaddedChunk::from_bytes(bytes[1..].to_vec()).is_none());
        assert!(PaddedChunk::from_bytes(bytes.iter().copied().chain([0, 0]).collect()).is_none());
        assert!(PaddedChunk::from_bytes(Vec::new()).is_none());
    }

    #[test]
    fn a_padded_copy_of_one_block_type_is_filled() {
        let mut world = VoxelWorld::new();
        for pos in neighbourhood() {
            world.insert(pos, Chunk::filled(BlockId(4)));
        }
        assert_eq!(world.padded(ChunkPos::new(0, 0, 0)), Some(PaddedChunk::filled(BlockId(4))));
    }
}
