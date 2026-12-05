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
///
/// `x` varies fastest, so the blocks of a row along x are neighbours in
/// index order; [`Chunk::read`] relies on that to copy rows.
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
/// A chunk rarely holds more than a handful of block types, so it stores a
/// *palette* of the types it holds and, for each block, a small index into
/// that palette. The index takes as few bits as the palette allows:
///
/// | block types | bits per block | heap |
/// |---|---|---|
/// | 1 | 0 | none |
/// | 2 | 1 | 4 KiB |
/// | up to 4 | 2 | 8 KiB |
/// | up to 16 | 4 | 16 KiB |
/// | up to 256 | 8 | 32 KiB |
/// | more | 16, no palette | 64 KiB |
///
/// A chunk grows to the next width when a block type is written that its
/// palette has no room for. It never shrinks on its own, because finding
/// out that a type is no longer used means looking at every block;
/// [`compact`](Self::compact) does that.
///
/// Two chunks are equal when they hold the same blocks, whatever their
/// palettes and widths.
#[derive(Clone)]
pub struct Chunk {
    repr: Repr,
}

#[derive(Clone)]
enum Repr {
    Uniform(BlockId),
    Packed(Packed),
    /// `CHUNK_VOLUME` blocks, indexed by [`local_index`].
    Direct(Box<[BlockId]>),
}

/// Palette indices of 1, 2, 4 or 8 bits, packed into 64-bit words from the
/// lowest bit up. All four widths divide 64, so an index never straddles
/// two words and finding one takes shifts only.
#[derive(Clone)]
struct Packed {
    palette: Vec<BlockId>,
    /// Base-two logarithm of the bits per block: 0 to 3.
    log: u8,
    words: Box<[u64]>,
}

/// The widest palette index.
const MAX_LOG: u8 = 3;
/// The most block types a palette holds.
const MAX_PALETTE: usize = 1 << (1 << MAX_LOG);

impl Packed {
    fn new(palette: Vec<BlockId>, log: u8) -> Self {
        Self { palette, log, words: vec![0; (CHUNK_VOLUME << log) / 64].into_boxed_slice() }
    }

    /// The narrowest width with room for `kinds` block types.
    fn log_for(kinds: usize) -> u8 {
        match kinds {
            0..=2 => 0,
            3..=4 => 1,
            5..=16 => 2,
            _ => 3,
        }
    }

    #[inline]
    fn bits(&self) -> u32 {
        1 << self.log
    }

    /// How many block types fit at the current width.
    fn capacity(&self) -> usize {
        1 << self.bits()
    }

    /// Where a block's index lives: the word, and the shift within it.
    #[inline]
    fn locate(&self, index: usize) -> (usize, u32) {
        let bit = index << self.log;
        (bit >> 6, (bit & 63) as u32)
    }

    #[inline]
    fn slot(&self, index: usize) -> usize {
        let (word, shift) = self.locate(index);
        ((self.words[word] >> shift) & ((1 << self.bits()) - 1)) as usize
    }

    #[inline]
    fn set_slot(&mut self, index: usize, slot: usize) {
        let (word, shift) = self.locate(index);
        let mask = ((1u64 << self.bits()) - 1) << shift;
        self.words[word] = self.words[word] & !mask | (slot as u64) << shift;
    }

    /// Copies out the blocks from `start` on.
    fn read(&self, start: usize, out: &mut [BlockId]) {
        // One copy of the loop per width, so that each has constant shifts
        // and, for whole words, a constant length.
        match self.log {
            0 => self.read_as::<1>(start, out),
            1 => self.read_as::<2>(start, out),
            2 => self.read_as::<4>(start, out),
            _ => self.read_as::<8>(start, out),
        }
    }

    fn read_as<const BITS: usize>(&self, start: usize, out: &mut [BlockId]) {
        let per_word = 64 / BITS;
        let mask = (1usize << BITS) - 1;
        // A table of exactly as many entries as an index can name needs no
        // bounds checks. Past sixteen entries it costs more to fill than
        // it saves on short reads.
        let mut table = [BlockId::AIR; 16];
        let small = BITS <= 4;
        if small {
            table[..self.palette.len()].copy_from_slice(&self.palette);
        }
        let palette = &*self.palette;
        let lookup = |slot: usize| if small { table[slot & 15] } else { palette[slot] };

        let mut index = start;
        let mut rest = out;
        while !rest.is_empty() {
            let (word, shift) = self.locate(index);
            let indices = (self.words[word] >> shift) as usize;
            if shift == 0 && rest.len() >= per_word {
                let (now, later) = rest.split_at_mut(per_word);
                for (place, block) in now.iter_mut().enumerate() {
                    *block = lookup(indices >> (place * BITS) & mask);
                }
                index += per_word;
                rest = later;
            } else {
                let take = (per_word - index % per_word).min(rest.len());
                let (now, later) = rest.split_at_mut(take);
                for (place, block) in now.iter_mut().enumerate() {
                    *block = lookup(indices >> (place * BITS) & mask);
                }
                index += take;
                rest = later;
            }
        }
    }

    /// The palette index of every block.
    fn slots(&self) -> Vec<u8> {
        let bits = self.bits();
        let mask = (1u64 << bits) - 1;
        let mut slots = Vec::with_capacity(CHUNK_VOLUME);
        for word in &self.words {
            let mut indices = *word;
            for _ in 0..64 / bits {
                slots.push((indices & mask) as u8);
                indices >>= bits;
            }
        }
        slots
    }

    /// The same blocks with wider indices.
    fn widened(&self) -> Self {
        let mut wider = Packed::new(self.palette.clone(), self.log + 1);
        pack(&self.slots(), &mut wider);
        wider
    }
}

/// Packs one palette index per block into the words of `packed`.
fn pack(slots: &[u8], packed: &mut Packed) {
    match packed.log {
        0 => pack_as::<1>(slots, &mut packed.words),
        1 => pack_as::<2>(slots, &mut packed.words),
        2 => pack_as::<4>(slots, &mut packed.words),
        _ => pack_as::<8>(slots, &mut packed.words),
    }
}

fn pack_as<const BITS: u32>(slots: &[u8], words: &mut [u64]) {
    // Eight indices at a time: taken as one number, they are eight bytes
    // of which only the low `BITS` bits are used. Three shifts close the
    // gaps, joining first neighbouring bytes, then pairs, then fours.
    const fn lanes(lane: u32, used: u32) -> u64 {
        let mut mask = 0;
        let mut at = 0;
        while at < 64 {
            mask |= (((1u128 << used) - 1) as u64) << at;
            at += lane;
        }
        mask
    }
    let squeeze = |bytes: &[u8]| {
        let mut x = u64::from_le_bytes(bytes.try_into().expect("eight indices"));
        x = (x | x >> (8 - BITS)) & const { lanes(16, 2 * BITS) };
        x = (x | x >> (16 - 2 * BITS)) & const { lanes(32, 4 * BITS) };
        (x | x >> (32 - 4 * BITS)) & const { lanes(64, 8 * BITS) }
    };
    let per_word = 64 / BITS as usize;
    for (word, group) in words.iter_mut().zip(slots.chunks_exact(per_word)) {
        *word = group.chunks_exact(8).rev().fold(0, |word, eight| word << (8 * BITS % 64) | squeeze(eight));
    }
}

impl Chunk {
    /// A chunk of one block type throughout.
    pub const fn filled(id: BlockId) -> Self {
        Self { repr: Repr::Uniform(id) }
    }

    /// Builds a chunk from all its blocks, in [`local_index`] order, in the
    /// narrowest representation that holds them. This is the way to make a
    /// chunk that is not uniform: one pass, instead of a [`set`](Self::set)
    /// per block.
    ///
    /// The result depends on the blocks alone: the same blocks always give
    /// the same representation and the same [encoding](Self::encode).
    ///
    /// # Panics
    ///
    /// If there are not exactly [`CHUNK_VOLUME`] blocks.
    pub fn from_blocks(blocks: &[BlockId]) -> Self {
        assert_eq!(blocks.len(), CHUNK_VOLUME, "a chunk has {CHUNK_VOLUME} blocks");
        // Number the block types in the order they turn up. Terrain comes
        // in runs: most rows are one block type from end to end, which is
        // quick to see, and within the others most blocks repeat the one
        // before.
        const ROW: usize = CHUNK_SIZE as usize;
        let mut palette: Vec<BlockId> = vec![blocks[0]];
        let mut slots = vec![0u8; CHUNK_VOLUME];
        let (mut last, mut last_slot) = (blocks[0], 0u8);
        for (slots, row) in slots.chunks_exact_mut(ROW).zip(blocks.chunks_exact(ROW)) {
            if row.iter().fold(true, |same, block| same & (*block == last)) {
                slots.fill(last_slot);
                continue;
            }
            for (slot, block) in slots.iter_mut().zip(row) {
                if *block != last {
                    let position = match palette.iter().position(|known| known == block) {
                        Some(position) => position,
                        None if palette.len() == MAX_PALETTE => return Self { repr: Repr::Direct(blocks.into()) },
                        None => {
                            palette.push(*block);
                            palette.len() - 1
                        }
                    };
                    (last, last_slot) = (*block, position as u8);
                }
                *slot = last_slot;
            }
        }
        if palette.len() == 1 {
            return Self::filled(palette[0]);
        }
        palette.shrink_to_fit();
        let log = Packed::log_for(palette.len());
        let mut packed = Packed::new(palette, log);
        pack(&slots, &mut packed);
        Self { repr: Repr::Packed(packed) }
    }

    #[inline]
    pub fn get(&self, index: usize) -> BlockId {
        match &self.repr {
            Repr::Uniform(id) => *id,
            Repr::Packed(packed) => packed.palette[packed.slot(index)],
            Repr::Direct(blocks) => blocks[index],
        }
    }

    /// Replaces a block and returns the one that was there.
    pub fn set(&mut self, index: usize, id: BlockId) -> BlockId {
        let packed = match &mut self.repr {
            Repr::Uniform(old) if *old == id => return id,
            Repr::Uniform(old) => {
                let old = *old;
                let mut packed = Packed::new(vec![old, id], 0);
                packed.set_slot(index, 1);
                self.repr = Repr::Packed(packed);
                return old;
            }
            Repr::Direct(blocks) => return std::mem::replace(&mut blocks[index], id),
            Repr::Packed(packed) => packed,
        };
        let old = packed.palette[packed.slot(index)];
        if old == id {
            return old;
        }
        let slot = match packed.palette.iter().position(|known| *known == id) {
            Some(slot) => slot,
            None => {
                if packed.palette.len() == packed.capacity() {
                    if packed.log == MAX_LOG {
                        // More types than a palette is worth: store ids.
                        let mut blocks = vec![BlockId::AIR; CHUNK_VOLUME].into_boxed_slice();
                        packed.read(0, &mut blocks);
                        blocks[index] = id;
                        self.repr = Repr::Direct(blocks);
                        return old;
                    }
                    *packed = packed.widened();
                }
                packed.palette.push(id);
                packed.palette.len() - 1
            }
        };
        packed.set_slot(index, slot);
        old
    }

    /// Copies `out.len()` blocks, starting with the one at index `start`
    /// and continuing in index order. Much faster than as many calls to
    /// [`get`](Self::get); a row of blocks along x is such a run.
    pub fn read(&self, start: usize, out: &mut [BlockId]) {
        match &self.repr {
            Repr::Uniform(id) => {
                assert!(start + out.len() <= CHUNK_VOLUME);
                out.fill(*id);
            }
            Repr::Packed(packed) => packed.read(start, out),
            Repr::Direct(blocks) => out.copy_from_slice(&blocks[start..start + out.len()]),
        }
    }

    /// All blocks, in [`local_index`] order.
    pub fn to_blocks(&self) -> Vec<BlockId> {
        let mut blocks = vec![BlockId::AIR; CHUNK_VOLUME];
        self.read(0, &mut blocks);
        blocks
    }

    /// The single block type filling the chunk, if it is stored as one.
    ///
    /// A chunk that was written to may hold one type throughout and still
    /// answer `None`, until it is [compacted](Self::compact).
    pub fn uniform(&self) -> Option<BlockId> {
        match &self.repr {
            Repr::Uniform(id) => Some(*id),
            _ => None,
        }
    }

    /// The block types in the chunk. Every type present is listed, once; a
    /// type that was overwritten everywhere may still be listed until the
    /// chunk is [compacted](Self::compact). Use it to rule chunks out
    /// cheaply: a chunk that does not list sand holds no sand.
    pub fn kinds(&self) -> impl Iterator<Item = BlockId> + '_ {
        match &self.repr {
            Repr::Uniform(id) => Kinds::Listed(std::slice::from_ref(id).iter()),
            Repr::Packed(packed) => Kinds::Listed(packed.palette.iter()),
            Repr::Direct(blocks) => {
                let mut kinds = blocks.to_vec();
                kinds.sort_unstable();
                kinds.dedup();
                Kinds::Found(kinds.into_iter())
            }
        }
    }

    /// A chunk in which every block is replaced by `f` of it: for moving a
    /// chunk between worlds that number their block types differently, or
    /// replacing a type that no longer exists.
    ///
    /// `f` is asked once per block type, not once per block, and may be
    /// asked about a type that is [listed](Self::kinds) but no longer
    /// present. The result is [compact](Self::compact).
    pub fn map(&self, f: impl Fn(BlockId) -> BlockId) -> Chunk {
        match &self.repr {
            Repr::Uniform(id) => Self::filled(f(*id)),
            Repr::Packed(packed) => {
                // Only the palette changes. Two types may have become one,
                // which compacting sorts out.
                let palette = packed.palette.iter().map(|id| f(*id)).collect();
                let mut mapped = Self { repr: Repr::Packed(Packed { palette, ..packed.clone() }) };
                mapped.compact();
                mapped
            }
            Repr::Direct(blocks) => {
                let mut table: Vec<(BlockId, BlockId)> = self.kinds().map(|id| (id, f(id))).collect();
                table.sort_unstable();
                let lookup = |id: &BlockId| table[table.binary_search_by_key(id, |entry| entry.0).expect("listed")].1;
                Self::from_blocks(&blocks.iter().map(lookup).collect::<Vec<_>>())
            }
        }
    }

    /// Bytes of heap the chunk occupies.
    pub fn heap_bytes(&self) -> usize {
        match &self.repr {
            Repr::Uniform(_) => 0,
            Repr::Packed(packed) => packed.palette.capacity() * size_of::<BlockId>() + size_of_val(&*packed.words),
            Repr::Direct(blocks) => size_of_val(&**blocks),
        }
    }

    /// Rebuilds the chunk in the narrowest representation that holds its
    /// blocks, forgetting block types that are no longer used. Worth doing
    /// before a chunk is stored, and now and then for chunks that are
    /// written to a lot. Afterwards, chunks with the same blocks have the
    /// same representation and the same [encoding](Self::encode).
    pub fn compact(&mut self) {
        if !matches!(self.repr, Repr::Uniform(_)) {
            *self = Self::from_blocks(&self.to_blocks());
        }
    }
}

/// The first byte of an encoded chunk. A different layout gets a different
/// number, and [`Chunk::decode`] keeps reading the old ones.
const FORMAT: u8 = 1;

impl Chunk {
    /// The chunk as bytes, for sending to another isolate or storing.
    ///
    /// The encoding is the representation in memory, so it costs a copy
    /// and is as small as the chunk is: 4 bytes for a uniform chunk, about
    /// 16 KiB for typical terrain.
    ///
    /// | bytes | content |
    /// |---|---|
    /// | 1 | format, 1 |
    /// | 1 | bits per block: 0, 1, 2, 4, 8 or 16 |
    /// | | **0 bits:** |
    /// | 2 | the block id |
    /// | | **1 to 8 bits:** |
    /// | 2 | number of palette entries, `n` |
    /// | 2 × `n` | the palette: block ids |
    /// | [`CHUNK_VOLUME`] × bits / 8 | palette indices in [`local_index`] order, packed from the lowest bit of each byte up |
    /// | | **16 bits:** |
    /// | 2 × [`CHUNK_VOLUME`] | block ids in [`local_index`] order |
    ///
    /// Numbers are little-endian.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![FORMAT];
        match &self.repr {
            Repr::Uniform(id) => {
                out.push(0);
                out.extend_from_slice(&id.0.to_le_bytes());
            }
            Repr::Packed(packed) => {
                out.reserve(3 + packed.palette.len() * 2 + packed.words.len() * 8);
                out.push(packed.bits() as u8);
                out.extend_from_slice(&(packed.palette.len() as u16).to_le_bytes());
                out.extend(packed.palette.iter().flat_map(|id| id.0.to_le_bytes()));
                out.extend(packed.words.iter().flat_map(|word| word.to_le_bytes()));
            }
            Repr::Direct(blocks) => {
                out.reserve(1 + blocks.len() * 2);
                out.push(16);
                out.extend(blocks.iter().flat_map(|id| id.0.to_le_bytes()));
            }
        }
        out
    }

    /// Reads a chunk written by [`encode`](Self::encode). Returns `None`
    /// for anything else: the bytes may come from a file or from another
    /// computer, and are checked in full. A chunk that decodes is safe to
    /// use, though not necessarily [compact](Self::compact).
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (&[format, bits], body) = bytes.split_first_chunk::<2>()?;
        if format != FORMAT {
            return None;
        }
        let id = |pair: &[u8]| BlockId(u16::from_le_bytes([pair[0], pair[1]]));
        let repr = match bits {
            0 => {
                let pair: [u8; 2] = body.try_into().ok()?;
                Repr::Uniform(id(&pair))
            }
            1 | 2 | 4 | 8 => {
                let (count, body) = body.split_first_chunk::<2>()?;
                let count = usize::from(u16::from_le_bytes(*count));
                if count == 0 || count > 1 << bits {
                    return None;
                }
                let (palette, indices) = body.split_at_checked(count * 2)?;
                if indices.len() != CHUNK_VOLUME * usize::from(bits) / 8 {
                    return None;
                }
                let palette: Vec<BlockId> = palette.chunks_exact(2).map(id).collect();
                // A palette that lists a block type twice would make
                // `set` and `kinds` lie.
                let mut sorted = palette.clone();
                sorted.sort_unstable();
                if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
                    return None;
                }
                let mut packed = Packed::new(palette, bits.trailing_zeros() as u8);
                for (word, bytes) in packed.words.iter_mut().zip(indices.chunks_exact(8)) {
                    *word = u64::from_le_bytes(bytes.try_into().expect("chunks of eight"));
                }
                // Every index must name a palette entry.
                if count < 1 << bits && packed.slots().iter().any(|slot| usize::from(*slot) >= count) {
                    return None;
                }
                Repr::Packed(packed)
            }
            16 => {
                if body.len() != CHUNK_VOLUME * 2 {
                    return None;
                }
                Repr::Direct(body.chunks_exact(2).map(id).collect())
            }
            _ => return None,
        };
        Some(Self { repr })
    }
}

/// What [`Chunk::kinds`] iterates over: a palette, or a list made for the
/// occasion.
enum Kinds<'a> {
    Listed(std::slice::Iter<'a, BlockId>),
    Found(std::vec::IntoIter<BlockId>),
}

impl Iterator for Kinds<'_> {
    type Item = BlockId;

    fn next(&mut self) -> Option<BlockId> {
        match self {
            Kinds::Listed(kinds) => kinds.next().copied(),
            Kinds::Found(kinds) => kinds.next(),
        }
    }
}

impl PartialEq for Chunk {
    fn eq(&self, other: &Self) -> bool {
        if let (Repr::Uniform(a), Repr::Uniform(b)) = (&self.repr, &other.repr) {
            return a == b;
        }
        // Compare by content, a layer at a time to stay on the stack.
        const LAYER: usize = CHUNK_VOLUME >> CHUNK_BITS;
        let (mut ours, mut theirs) = ([BlockId::AIR; LAYER], [BlockId::AIR; LAYER]);
        (0..CHUNK_VOLUME).step_by(LAYER).all(|start| {
            self.read(start, &mut ours);
            other.read(start, &mut theirs);
            ours == theirs
        })
    }
}

impl std::fmt::Debug for Chunk {
    /// A summary: 32 768 block ids help nobody.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let bits = match &self.repr {
            Repr::Uniform(_) => 0,
            Repr::Packed(packed) => packed.bits(),
            Repr::Direct(_) => 16,
        };
        let blocks = self.to_blocks();
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for block in &blocks {
            hash = (hash ^ u64::from(block.0)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        f.debug_struct("Chunk")
            .field("bits", &bits)
            .field("kinds", &self.kinds().collect::<Vec<_>>())
            .field("content", &format_args!("{hash:016x}"))
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator: tests must not depend on luck.
    struct Random(u64);

    impl Random {
        fn next(&mut self) -> u64 {
            // xorshift64*
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() >> 33) as usize % n
        }
    }

    /// Blocks drawn from `kinds` block types, in runs like real terrain.
    fn random_blocks(random: &mut Random, kinds: usize) -> Vec<BlockId> {
        let mut blocks = Vec::with_capacity(CHUNK_VOLUME);
        while blocks.len() < CHUNK_VOLUME {
            // Spread the ids out so that they do not equal their indices.
            let id = BlockId((random.below(kinds) * 37 + 5) as u16);
            let run = (1 + random.below(40)).min(CHUNK_VOLUME - blocks.len());
            blocks.extend(std::iter::repeat_n(id, run));
        }
        blocks
    }

    /// Palette sizes on both sides of every change of width.
    const KINDS: [usize; 12] = [1, 2, 3, 4, 5, 16, 17, 100, 256, 257, 300, 1000];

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
        let mut chunk = Chunk::filled(BlockId::AIR);
        let i = local_index(3, 4, 5);
        assert_eq!(chunk.set(i, BlockId::AIR), BlockId::AIR);
        assert!(chunk.uniform().is_some(), "writing the same block keeps it compact");
        assert_eq!(chunk.heap_bytes(), 0);
        assert_eq!(chunk.set(i, BlockId(7)), BlockId::AIR);
        assert_eq!(chunk.get(i), BlockId(7));
        assert_eq!(chunk.get(i + 1), BlockId::AIR);
        assert_eq!(chunk.uniform(), None);
        assert_eq!(chunk.heap_bytes(), 4 + CHUNK_VOLUME / 8, "one bit per block");
        assert_eq!(chunk.set(i, BlockId::AIR), BlockId(7));
        assert_eq!(chunk, Chunk::filled(BlockId::AIR), "equal by content");
        assert_eq!(chunk.uniform(), None, "but still spread out");
        chunk.compact();
        assert_eq!(chunk.uniform(), Some(BlockId::AIR));
        assert_eq!(chunk.kinds().collect::<Vec<_>>(), [BlockId::AIR]);
    }

    #[test]
    fn a_chunk_matches_a_plain_array_through_any_writes() {
        let mut random = Random(0x5eed);
        for kinds in KINDS {
            // Start from terrain of a few types and write ever more.
            let mut model = random_blocks(&mut random, kinds.min(3));
            let mut chunk = Chunk::from_blocks(&model);
            for _ in 0..6000 {
                let index = random.below(CHUNK_VOLUME);
                let id = BlockId(random.below(kinds) as u16 * 3);
                assert_eq!(chunk.set(index, id), std::mem::replace(&mut model[index], id));
            }
            assert!((0..CHUNK_VOLUME).all(|i| chunk.get(i) == model[i]), "{kinds} kinds");
            assert_eq!(chunk.to_blocks(), model, "{kinds} kinds");
            assert_eq!(chunk, Chunk::from_blocks(&model), "{kinds} kinds");
            let listed: Vec<BlockId> = chunk.kinds().collect();
            assert!(model.iter().all(|block| listed.contains(block)));

            // Reads of any length from any place.
            for _ in 0..200 {
                let start = random.below(CHUNK_VOLUME);
                let mut out = vec![BlockId::AIR; random.below(200).min(CHUNK_VOLUME - start)];
                chunk.read(start, &mut out);
                assert_eq!(out, model[start..start + out.len()], "{kinds} kinds, from {start}");
            }
        }
    }

    #[test]
    fn storage_is_as_narrow_as_the_palette_allows() {
        let mut random = Random(7);
        for (kinds, bits) in [(2, 1), (3, 2), (4, 2), (5, 4), (16, 4), (17, 8), (256, 8), (257, 16)] {
            // Every type certainly occurs.
            let mut blocks = random_blocks(&mut random, kinds);
            for kind in 0..kinds {
                blocks[kind * 100] = BlockId((kind * 37 + 5) as u16);
            }
            let chunk = Chunk::from_blocks(&blocks);
            let palette = if bits == 16 { 0 } else { kinds * 2 };
            assert_eq!(chunk.heap_bytes(), palette + CHUNK_VOLUME * bits / 8, "{kinds} kinds");
            assert_eq!(chunk.kinds().count(), kinds);

            // Writing one type over everything leaves the storage wide
            // until the chunk is compacted.
            let mut chunk = chunk;
            for index in 0..CHUNK_VOLUME {
                chunk.set(index, BlockId(5));
            }
            assert_eq!(chunk.uniform(), None);
            chunk.compact();
            assert_eq!(chunk.uniform(), Some(BlockId(5)));
        }
        assert_eq!(Chunk::from_blocks(&vec![BlockId(9); CHUNK_VOLUME]).uniform(), Some(BlockId(9)));
    }

    #[test]
    fn compacting_gives_one_representation_per_content() {
        let mut random = Random(99);
        for kinds in KINDS {
            let blocks = random_blocks(&mut random, kinds);
            // Arrive at the same content by another road: fill backwards,
            // through types that do not survive.
            let mut chunk = Chunk::filled(BlockId(60_000));
            for index in (0..CHUNK_VOLUME).rev() {
                chunk.set(index, BlockId(50_000 + (index % 7) as u16));
                chunk.set(index, blocks[index]);
            }
            let direct = Chunk::from_blocks(&blocks);
            assert_eq!(chunk, direct);
            chunk.compact();
            assert_eq!(chunk.encode(), direct.encode(), "{kinds} kinds");
            assert_eq!(chunk.heap_bytes(), direct.heap_bytes());
        }
    }

    #[test]
    fn map_replaces_block_types() {
        let mut random = Random(0x3a9);
        assert_eq!(Chunk::filled(BlockId(3)).map(|id| BlockId(id.0 + 1)), Chunk::filled(BlockId(4)));
        for kinds in KINDS {
            let blocks = random_blocks(&mut random, kinds);
            let mut chunk = Chunk::from_blocks(&blocks);
            // A type that is listed but gone must not disturb anything.
            let index = random.below(CHUNK_VOLUME);
            chunk.set(index, BlockId(60_000));
            chunk.set(index, blocks[index]);

            // Renumber every type.
            let shift = |id: BlockId| BlockId(id.0.wrapping_mul(3).wrapping_add(11));
            let expected: Vec<BlockId> = blocks.iter().map(|id| shift(*id)).collect();
            let mapped = chunk.map(shift);
            assert_eq!(mapped.to_blocks(), expected, "{kinds} kinds");
            assert_eq!(mapped.encode(), Chunk::from_blocks(&expected).encode(), "the result is compact");

            // Fold the types into two, and into one.
            let fold = |id: BlockId| BlockId(id.0 % 2);
            let expected: Vec<BlockId> = blocks.iter().map(|id| fold(*id)).collect();
            let mapped = chunk.map(fold);
            assert_eq!(mapped.to_blocks(), expected, "{kinds} kinds");
            assert!(mapped.heap_bytes() <= 4 + CHUNK_VOLUME / 8);
            assert_eq!(chunk.map(|_| BlockId(9)).uniform(), Some(BlockId(9)));
        }
    }

    #[test]
    fn encoding_round_trips() {
        let mut random = Random(0xc0de);
        for kinds in KINDS {
            let blocks = random_blocks(&mut random, kinds);
            let mut chunk = Chunk::from_blocks(&blocks);
            let bytes = chunk.encode();
            let decoded = Chunk::decode(&bytes).expect("decodes");
            assert_eq!(decoded.to_blocks(), blocks, "{kinds} kinds");
            assert_eq!(decoded.encode(), bytes);
            assert_eq!(decoded.heap_bytes(), chunk.heap_bytes());

            // A chunk that is not compact survives as it is.
            chunk.set(random.below(CHUNK_VOLUME), BlockId(40_000));
            chunk.set(random.below(CHUNK_VOLUME), BlockId(40_001));
            let decoded = Chunk::decode(&chunk.encode()).expect("decodes");
            assert_eq!(decoded, chunk, "{kinds} kinds, written to");
            assert!(decoded.kinds().eq(chunk.kinds()));
        }
        assert_eq!(Chunk::filled(BlockId(513)).encode(), [1, 0, 1, 2]);
        assert_eq!(Chunk::decode(&[1, 0, 1, 2]), Some(Chunk::filled(BlockId(513))));
    }

    #[test]
    fn decoding_rejects_what_encode_did_not_write() {
        let mut random = Random(0xbad);
        assert_eq!(Chunk::decode(&[]), None);
        assert_eq!(Chunk::decode(&[1]), None);
        assert_eq!(Chunk::decode(&[1, 0]), None, "no block id");
        assert_eq!(Chunk::decode(&[1, 0, 1, 2, 3]), None, "trailing byte");
        assert_eq!(Chunk::decode(&[2, 0, 1, 2]), None, "unknown format");
        assert_eq!(Chunk::decode(&[1, 3, 1, 2]), None, "no such width");

        for kinds in [2, 3, 5, 17, 300] {
            let good = Chunk::from_blocks(&random_blocks(&mut random, kinds)).encode();
            assert!(Chunk::decode(&good).is_some());
            assert_eq!(Chunk::decode(&good[..good.len() - 1]), None, "{kinds} kinds, cut short");
            let mut long = good.clone();
            long.push(0);
            assert_eq!(Chunk::decode(&long), None, "{kinds} kinds, too long");
            for cut in [2, 3, 4, 7, good.len() / 2] {
                assert_eq!(Chunk::decode(&good[..cut]), None);
            }
        }

        // Three block types at two bits per block: index 3 names nothing.
        let mut blocks = vec![BlockId(1); CHUNK_VOLUME];
        (blocks[10], blocks[20]) = (BlockId(2), BlockId(3));
        let good = Chunk::from_blocks(&blocks).encode();
        let palette_end = 4 + 3 * 2;
        let mut bad = good.clone();
        bad[palette_end + 100] |= 0b1100_0000;
        assert_eq!(Chunk::decode(&bad), None, "index beyond the palette");
        // A palette that lists a type twice.
        let mut bad = good.clone();
        bad[4..6].copy_from_slice(&[2, 0]);
        assert_eq!(Chunk::decode(&bad), None, "repeated palette entry");
        // A palette longer than the width can index, or empty.
        for count in [0u8, 5] {
            let mut bad = good.clone();
            bad[2] = count;
            assert_eq!(Chunk::decode(&bad), None, "palette of {count}");
        }

        // Noise never panics, and whatever decodes can be used.
        for _ in 0..3000 {
            let mut bytes: Vec<u8> = (0..random.below(40)).map(|_| random.next() as u8).collect();
            if random.below(2) == 0 && bytes.len() >= 2 {
                (bytes[0], bytes[1]) = (1, [0, 1, 2, 4, 8, 16][random.below(6)]);
            }
            if let Some(chunk) = Chunk::decode(&bytes) {
                assert_eq!(chunk.to_blocks().len(), CHUNK_VOLUME);
            }
        }
        // The same with bytes of the right length for each width.
        for bits in [1usize, 2, 4, 8, 16] {
            for _ in 0..40 {
                let count = if bits == 16 { 0 } else { 1 + random.below(1 << bits) };
                let mut bytes = vec![1, bits as u8];
                if bits < 16 {
                    bytes.extend_from_slice(&(count as u16).to_le_bytes());
                }
                let body = count * 2 + CHUNK_VOLUME * bits / 8;
                bytes.extend((0..body).map(|_| random.next() as u8));
                if let Some(mut chunk) = Chunk::decode(&bytes) {
                    let blocks = chunk.to_blocks();
                    assert!((0..CHUNK_VOLUME).all(|i| chunk.get(i) == blocks[i]));
                    chunk.compact();
                    assert_eq!(chunk.to_blocks(), blocks);
                }
            }
        }
    }
}
