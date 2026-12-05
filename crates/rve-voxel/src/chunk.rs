use rve_protocol::{BlockId, BlockPos};

pub const CHUNK_BITS: u32 = 5;
/// Edge length of a chunk, in blocks. Chunks are cubes and tile all three
/// axes, so the world has no built-in height limit.
pub const CHUNK_SIZE: i32 = 1 << CHUNK_BITS;
pub const CHUNK_VOLUME: usize = 1 << (3 * CHUNK_BITS);

const MASK: i32 = CHUNK_SIZE - 1;

/// Coordinates of a chunk, in units of chunks.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub struct ChunkPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl ChunkPos {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    pub const fn containing(block: BlockPos) -> Self {
        // An arithmetic shift rounds towards negative infinity, which is
        // what makes block -1 land in chunk -1.
        Self::new(block.x >> CHUNK_BITS, block.y >> CHUNK_BITS, block.z >> CHUNK_BITS)
    }

    /// The block with the lowest coordinates in the chunk.
    pub const fn origin(self) -> BlockPos {
        BlockPos::new(self.x << CHUNK_BITS, self.y << CHUNK_BITS, self.z << CHUNK_BITS)
    }

    pub const fn offset(self, dx: i32, dy: i32, dz: i32) -> Self {
        Self::new(self.x + dx, self.y + dy, self.z + dz)
    }

    pub const fn to_array(self) -> [i32; 3] {
        [self.x, self.y, self.z]
    }

    pub const fn from_array(a: [i32; 3]) -> Self {
        Self::new(a[0], a[1], a[2])
    }
}

/// Index of a block within its chunk, from chunk-local coordinates.
#[inline]
pub const fn local_index(x: usize, y: usize, z: usize) -> usize {
    x | (z << CHUNK_BITS) | (y << (2 * CHUNK_BITS))
}

/// Splits a block position into its chunk and the index within that chunk.
#[inline]
pub const fn split(block: BlockPos) -> (ChunkPos, usize) {
    let index = local_index((block.x & MASK) as usize, (block.y & MASK) as usize, (block.z & MASK) as usize);
    (ChunkPos::containing(block), index)
}

/// The blocks of one chunk.
///
/// Most chunks of a world are entirely air or entirely stone, so a chunk
/// holding a single block type stores just that type.
#[derive(Clone, Debug, PartialEq)]
pub enum Chunk {
    Uniform(BlockId),
    /// `CHUNK_VOLUME` blocks, indexed by [`local_index`].
    Dense(Box<[BlockId]>),
}

impl Chunk {
    #[inline]
    pub fn get(&self, index: usize) -> BlockId {
        match self {
            Chunk::Uniform(id) => *id,
            Chunk::Dense(blocks) => blocks[index],
        }
    }

    /// Replaces a block and returns the one that was there.
    pub fn set(&mut self, index: usize, id: BlockId) -> BlockId {
        match self {
            Chunk::Uniform(old) if *old == id => id,
            Chunk::Uniform(old) => {
                let old = *old;
                let mut blocks = vec![old; CHUNK_VOLUME].into_boxed_slice();
                blocks[index] = id;
                *self = Chunk::Dense(blocks);
                old
            }
            Chunk::Dense(blocks) => std::mem::replace(&mut blocks[index], id),
        }
    }

    /// The single block type filling the chunk, if there is only one.
    pub fn uniform(&self) -> Option<BlockId> {
        match self {
            Chunk::Uniform(id) => Some(*id),
            Chunk::Dense(_) => None,
        }
    }

    /// Bytes of heap the chunk occupies.
    pub fn heap_bytes(&self) -> usize {
        match self {
            Chunk::Uniform(_) => 0,
            Chunk::Dense(blocks) => std::mem::size_of_val(&**blocks),
        }
    }

    /// Switches to the compact representation if every block is the same.
    pub fn compact(&mut self) {
        if let Chunk::Dense(blocks) = self {
            let first = blocks[0];
            if blocks.iter().all(|b| *b == first) {
                *self = Chunk::Uniform(first);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negative_coordinates_round_down() {
        assert_eq!(ChunkPos::containing(BlockPos::new(-1, 0, 32)), ChunkPos::new(-1, 0, 1));
        assert_eq!(ChunkPos::containing(BlockPos::new(-33, 31, -32)), ChunkPos::new(-2, 0, -1));
        let (chunk, index) = split(BlockPos::new(-1, -1, -1));
        assert_eq!(chunk, ChunkPos::new(-1, -1, -1));
        assert_eq!(index, local_index(31, 31, 31));
        assert_eq!(ChunkPos::new(-1, 2, 0).origin(), BlockPos::new(-32, 64, 0));
    }

    #[test]
    fn set_get_and_compact() {
        let mut chunk = Chunk::Uniform(BlockId::AIR);
        let i = local_index(3, 4, 5);
        assert_eq!(chunk.set(i, BlockId::AIR), BlockId::AIR);
        assert!(chunk.uniform().is_some(), "writing the same block keeps it compact");
        assert_eq!(chunk.set(i, BlockId(7)), BlockId::AIR);
        assert_eq!(chunk.get(i), BlockId(7));
        assert_eq!(chunk.get(i + 1), BlockId::AIR);
        assert_eq!(chunk.set(i, BlockId::AIR), BlockId(7));
        chunk.compact();
        assert_eq!(chunk, Chunk::Uniform(BlockId::AIR));
    }
}
