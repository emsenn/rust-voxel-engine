//! Procedural terrain.
//!
//! Generation is a pure function of the seed and the chunk position, built
//! only from integer hashing and basic float arithmetic, so every isolate
//! and every machine produces the same world.
//!
//! The world is meant to read as a place with a history, in the manner of
//! TerraFirmaCraft, rather than as noise with a texture:
//!
//! - **Climate.** Every column has a mean temperature and a rainfall. They
//!   decide what grows: forest, dry grassland, desert, snow. Height makes
//!   it colder.
//! - **Strata.** Under the soil lie three layers of rock: sedimentary over
//!   metamorphic over igneous, each of one of two kinds depending on the
//!   region. Mountains lift the older layers up, so their flanks expose
//!   rock that elsewhere lies deep.
//! - **Ore.** Ore comes in veins, and which ore a vein holds depends on the
//!   rock it sits in. Knowing the rock tells a prospector what to expect.

use rustc_hash::FxHashMap;
use rve_protocol::{BlockId, Vec3};

use crate::{CHUNK_SIZE, CHUNK_VOLUME, Chunk, ChunkPos, core, local_index};

/// Water fills every empty block at or below this height.
pub const SEA_LEVEL: i32 = 8;

/// Tallest tree, trunk plus crown, above the ground.
const TREE_REACH: i32 = 9;
/// How far a tree's crown extends sideways from its trunk.
const CROWN_RADIUS: i32 = 2;
/// Blocks of soil over the rock.
const SOIL_DEPTH: i32 = 3;
/// Above this the ground is bare rock, give or take a few blocks.
const TREE_LINE: i32 = 60;
/// Degrees Celsius lost per block of height above the sea.
const LAPSE_RATE: f32 = 0.2;

/// Veins are placed one per cell of this size, in some of the cells.
const VEIN_CELL: i32 = 24;
const VEIN_MAX_RADIUS: i32 = 6;

/// The long-term weather of a place.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Climate {
    /// Mean temperature over the year, in degrees Celsius.
    pub temperature: f32,
    /// From 0, desert, to 1, rain forest.
    pub rainfall: f32,
}

/// Everything about a column of the world that does not depend on height.
#[derive(Clone, Copy, Debug)]
struct Column {
    height: i32,
    surface: BlockId,
    soil: BlockId,
    /// The sedimentary layer lies at and above this height.
    sedimentary_floor: i32,
    /// The metamorphic layer lies at and above this height.
    metamorphic_floor: i32,
    /// The kind of rock in each layer here, youngest first.
    rocks: [BlockId; 3],
    /// How likely a tree is, from 0 to 1.
    woodland: f32,
}

impl Column {
    /// Which layer a height falls in: 0 sedimentary, 1 metamorphic, 2 igneous.
    fn layer(&self, y: i32) -> usize {
        if y >= self.sedimentary_floor {
            0
        } else if y >= self.metamorphic_floor {
            1
        } else {
            2
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Generator {
    seed: u32,
}

/// Columns already worked out, for generating more chunks of the same
/// stacks.
///
/// Nearly all of generation is evaluating noise, and nearly all of that
/// noise depends only on a block's column, not its height. Every chunk of
/// a vertical stack shares its 1024 columns, so a generator that keeps
/// them does that work once per stack instead of once per chunk. What is
/// generated is the same either way.
///
/// A cache holds at most [`ColumnCache::CAPACITY`] stacks, about 32 KiB
/// each, and forgets the least recently used.
#[derive(Default)]
pub struct ColumnCache {
    stacks: FxHashMap<(i32, i32), (u64, Stack)>,
    clock: u64,
}

/// What every chunk of one vertical stack needs to know of its columns.
struct Stack {
    heights: Box<[i32]>,
    lowest: i32,
    highest: i32,
    /// Worked out only once a chunk of the stack reaches the ground.
    columns: Option<Box<[Column]>>,
}

impl ColumnCache {
    /// Enough for the stacks around a player with the largest view
    /// distance to be generated without recomputing any.
    pub const CAPACITY: usize = 192;

    pub fn new() -> Self {
        Self::default()
    }

    /// How many stacks it holds.
    pub fn len(&self) -> usize {
        self.stacks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.stacks.is_empty()
    }

    fn stack(&mut self, generator: &Generator, x: i32, z: i32) -> &mut Stack {
        self.clock += 1;
        let clock = self.clock;
        if !self.stacks.contains_key(&(x, z)) && self.stacks.len() >= Self::CAPACITY {
            let oldest = self.stacks.iter().min_by_key(|(_, (used, _))| *used).map(|(key, _)| *key);
            if let Some(oldest) = oldest {
                self.stacks.remove(&oldest);
            }
        }
        let (used, stack) = self.stacks.entry((x, z)).or_insert_with(|| (clock, generator.stack(x, z)));
        *used = clock;
        stack
    }
}

impl Generator {
    pub fn new(seed: u32) -> Self {
        Self { seed }
    }

    /// Height of the topmost ground block in a column.
    pub fn height(&self, x: i32, z: i32) -> i32 {
        let (fx, fz) = (x as f32, z as f32);
        let rolling = fbm(self.seed, fx / 220.0, fz / 220.0, 5);
        let detail = fbm(self.seed ^ 0x51ed, fx / 40.0, fz / 40.0, 3);
        let range = smoothstep(0.05, 0.45, fbm(self.seed ^ 0xa11c, fx / 420.0, fz / 420.0, 3));
        let peaks = fbm(self.seed ^ 0x9e37, fx / 110.0, fz / 110.0, 4).abs();
        (14.0 + rolling * 30.0 + detail * 4.0 + range * (25.0 + peaks * 90.0)).round() as i32
    }

    /// A point above dry land near the origin, to start a player at.
    pub fn spawn_point(&self) -> Vec3 {
        let x = (0..512).step_by(4).find(|x| self.height(*x, 0) > SEA_LEVEL + 2).unwrap_or(0);
        [x as f32 + 0.5, self.height(x, 0) as f32 + 12.0, 0.5]
    }

    /// The climate at a point. Only height changes it within a column.
    pub fn climate(&self, x: i32, y: i32, z: i32) -> Climate {
        let (fx, fz) = (x as f32, z as f32);
        let warmth = fbm(self.seed ^ 0xc11a, fx / 700.0, fz / 700.0, 3);
        let wetness = fbm(self.seed ^ 0x3a17, fx / 500.0, fz / 500.0, 3);
        Climate {
            temperature: 13.0 + warmth * 28.0 - (y - SEA_LEVEL).max(0) as f32 * LAPSE_RATE,
            rainfall: (0.5 + wetness * 0.9).clamp(0.0, 1.0),
        }
    }

    fn column(&self, x: i32, z: i32) -> Column {
        self.column_of_height(x, z, self.height(x, z))
    }

    /// The column at `x, z`, whose height is known to be `height`.
    fn column_of_height(&self, x: i32, z: i32, height: i32) -> Column {
        let (fx, fz) = (x as f32, z as f32);
        let climate = self.climate(x, height, z);
        let jitter = (hash(self.seed ^ 0x50f7, x, z) % 5) as i32;
        let wobble = |salt: u32| (fbm(self.seed ^ salt, fx / 90.0, fz / 90.0, 2) * 7.0) as i32;
        let either = |salt: u32, a: BlockId, b: BlockId| {
            if fbm(self.seed ^ salt, fx / 320.0, fz / 320.0, 2) > 0.0 { a } else { b }
        };
        // Mountains lift the deeper layers towards the surface.
        let uplift = (height - 40).max(0) as f32;
        let sedimentary_floor = -6 + (uplift * 1.3) as i32 + wobble(0x5ed1);
        let metamorphic_floor = (-40 + (uplift * 0.9) as i32 + wobble(0x3e7a)).min(sedimentary_floor - 4);
        let rocks = [
            either(0x11e5, core::LIMESTONE, core::SHALE),
            either(0x51a7, core::SLATE, core::MARBLE),
            either(0x9a41, core::GRANITE, core::BASALT),
        ];
        let layer = if height >= sedimentary_floor {
            0
        } else if height >= metamorphic_floor {
            1
        } else {
            2
        };

        let frozen = climate.temperature < -3.0 + jitter as f32 * 0.5;
        let (surface, soil, woodland) = if height < SEA_LEVEL - 3 {
            (core::GRAVEL, core::GRAVEL, 0.0)
        } else if height <= SEA_LEVEL + 1 {
            // The shore: clay where the water is still, sand elsewhere.
            let still = fbm(self.seed ^ 0xc1a7, fx / 60.0, fz / 60.0, 2) > 0.35;
            let shore = if still { core::CLAY } else { core::SAND };
            (shore, shore, 0.0)
        } else if height > TREE_LINE + jitter {
            let cap = if frozen { core::SNOW } else { rocks[layer] };
            (cap, rocks[layer], 0.0)
        } else if frozen {
            (core::SNOW, core::DIRT, 0.1)
        } else if climate.rainfall < 0.22 && climate.temperature > 16.0 {
            (core::SAND, core::SAND, 0.0)
        } else if climate.rainfall < 0.4 {
            (core::DRY_GRASS, core::DIRT, 0.08)
        } else {
            (core::GRASS, core::DIRT, climate.rainfall)
        };
        Column { height, surface, soil, sedimentary_floor, metamorphic_floor, rocks, woodland }
    }

    /// The heights of the stack of chunks whose corner is at `x, z`.
    fn stack(&self, x: i32, z: i32) -> Stack {
        const N: i32 = CHUNK_SIZE;
        let heights: Box<[i32]> = (0..N * N).map(|i| self.height(x + i % N, z + i / N)).collect();
        let lowest = heights.iter().copied().min().unwrap_or(0);
        let highest = heights.iter().copied().max().unwrap_or(0);
        Stack { heights, lowest, highest, columns: None }
    }

    /// Generates a chunk. To generate many, [`generate_with`] a cache is
    /// several times faster.
    ///
    /// [`generate_with`]: Self::generate_with
    pub fn generate(&self, pos: ChunkPos) -> Chunk {
        self.generate_with(pos, &mut ColumnCache::new())
    }

    /// Generates a chunk, reusing and adding to what `cache` knows of its
    /// columns.
    pub fn generate_with(&self, pos: ChunkPos, cache: &mut ColumnCache) -> Chunk {
        const N: usize = CHUNK_SIZE as usize;
        let origin = pos.origin();
        let stack = cache.stack(self, origin.x, origin.z);
        let (lowest, highest) = (stack.lowest, stack.highest);
        // Many chunks are entirely above the terrain.
        if origin.y > highest.max(SEA_LEVEL) + TREE_REACH {
            return Chunk::filled(core::AIR);
        }
        let heights = &stack.heights;
        let columns: &[Column] = stack.columns.get_or_insert_with(|| {
            (0..N * N)
                .map(|i| {
                    let (x, z) = (origin.x + (i % N) as i32, origin.z + (i / N) as i32);
                    self.column_of_height(x, z, heights[i])
                })
                .collect()
        });

        // Layer by layer, so that blocks are written in the order they lie
        // in memory.
        let mut blocks = vec![core::AIR; CHUNK_VOLUME].into_boxed_slice();
        for y in 0..N {
            let wy = origin.y + y as i32;
            for z in 0..N {
                for x in 0..N {
                    let column = &columns[x + z * N];
                    let h = column.height;
                    blocks[local_index(x, y, z)] = if wy > h {
                        if wy <= SEA_LEVEL { core::WATER } else { core::AIR }
                    } else if wy == h {
                        column.surface
                    } else if wy >= h - SOIL_DEPTH {
                        column.soil
                    } else {
                        column.rocks[column.layer(wy)]
                    };
                }
            }
        }
        if origin.y <= highest {
            self.veins(origin, &mut blocks);
        }
        if origin.y + CHUNK_SIZE > lowest {
            self.trees(origin, &mut blocks);
        }

        Chunk::from_blocks(&blocks)
    }

    /// Replaces rock by ore inside the veins that reach into the chunk.
    fn veins(&self, origin: rve_protocol::BlockPos, blocks: &mut [BlockId]) {
        let cells = |from: i32| {
            (from - VEIN_MAX_RADIUS).div_euclid(VEIN_CELL)..=(from + CHUNK_SIZE + VEIN_MAX_RADIUS).div_euclid(VEIN_CELL)
        };
        for cz in cells(origin.z) {
            for cy in cells(origin.y) {
                for cx in cells(origin.x) {
                    let roll = hash3(self.seed ^ 0x0e5e, cx, cy, cz);
                    if roll % 100 >= 20 {
                        continue;
                    }
                    let within = |bits: u32| (bits % VEIN_CELL as u32) as i32;
                    let centre = (
                        cx * VEIN_CELL + within(roll >> 8),
                        cy * VEIN_CELL + within(roll >> 13),
                        cz * VEIN_CELL + within(roll >> 18),
                    );
                    let column = self.column(centre.0, centre.2);
                    if centre.1 > column.height - SOIL_DEPTH {
                        continue;
                    }
                    // What a vein holds depends on the rock around it.
                    let rock = column.rocks[column.layer(centre.1)];
                    let second = (roll >> 23) % 5 < 2;
                    let ore = match rock {
                        core::LIMESTONE | core::SHALE if second => core::COPPER_ORE,
                        core::LIMESTONE | core::SHALE => core::COAL_ORE,
                        core::SLATE | core::MARBLE if second => core::COPPER_ORE,
                        core::SLATE | core::MARBLE => core::IRON_ORE,
                        core::GRANITE => core::TIN_ORE,
                        _ if second => core::TIN_ORE,
                        _ => core::IRON_ORE,
                    };
                    let radius = (3 + (roll >> 26) as i32 % 4, 2 + (roll >> 29) as i32 % 2, 3 + (roll >> 4) as i32 % 4);
                    let span = |centre: i32, radius: i32, origin: i32| {
                        (centre - radius).max(origin)..=(centre + radius).min(origin + CHUNK_SIZE - 1)
                    };
                    for z in span(centre.2, radius.2, origin.z) {
                        for y in span(centre.1, radius.1, origin.y) {
                            for x in span(centre.0, radius.0, origin.x) {
                                let d = |v: i32, c: i32, r: i32| ((v - c) as f32 / (r as f32 + 0.5)).powi(2);
                                if d(x, centre.0, radius.0) + d(y, centre.1, radius.1) + d(z, centre.2, radius.2) > 1.0
                                {
                                    continue;
                                }
                                // Ore is speckled through the rock, not solid.
                                if hash3(self.seed ^ 0x5bec, x, y, z) % 100 >= 65 {
                                    continue;
                                }
                                let index = local_index(
                                    (x - origin.x) as usize,
                                    (y - origin.y) as usize,
                                    (z - origin.z) as usize,
                                );
                                if core::ROCKS.contains(&blocks[index]) {
                                    blocks[index] = ore;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Trees are placed per column, so a tree rooted in a neighbouring
    /// chunk still contributes the part of its crown that reaches in.
    fn trees(&self, origin: rve_protocol::BlockPos, blocks: &mut [BlockId]) {
        for tz in origin.z - CROWN_RADIUS..origin.z + CHUNK_SIZE + CROWN_RADIUS {
            for tx in origin.x - CROWN_RADIUS..origin.x + CHUNK_SIZE + CROWN_RADIUS {
                let roll = hash(self.seed ^ 0x7ee5, tx, tz);
                // At most one column in 60 can hold a tree; how many of
                // those do depends on the climate.
                if !roll.is_multiple_of(60) {
                    continue;
                }
                let column = self.column(tx, tz);
                if ((roll >> 12) % 1000) as f32 >= column.woodland * 1000.0 {
                    continue;
                }
                let h = column.height;
                let trunk = 4 + (roll >> 8) as i32 % 3;
                let mut put = |x: i32, y: i32, z: i32, block: BlockId| {
                    let (lx, ly, lz) = (x - origin.x, y - origin.y, z - origin.z);
                    let inside = |v: i32| (0..CHUNK_SIZE).contains(&v);
                    if inside(lx) && inside(ly) && inside(lz) {
                        let cell = &mut blocks[local_index(lx as usize, ly as usize, lz as usize)];
                        if cell.is_air() || block == core::LOG {
                            *cell = block;
                        }
                    }
                };
                let top = h + trunk;
                for dy in -2..=2 {
                    let radius = if dy >= 1 { 1 } else { CROWN_RADIUS };
                    for dz in -radius..=radius {
                        for dx in -radius..=radius {
                            // Clip the corners for a rounder crown.
                            if dx.abs() + dz.abs() < 2 * radius || dy == -1 {
                                put(tx + dx, top + dy, tz + dz, core::LEAVES);
                            }
                        }
                    }
                }
                for y in h + 1..=top {
                    put(tx, y, tz, core::LOG);
                }
            }
        }
    }
}

fn hash3(seed: u32, x: i32, y: i32, z: i32) -> u32 {
    hash(hash(seed, x, y), z, 0x6b43)
}

fn hash(seed: u32, x: i32, y: i32) -> u32 {
    let mut h = seed ^ (x as u32).wrapping_mul(0x9e37_79b1) ^ (y as u32).wrapping_mul(0x85eb_ca77);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297a_2d39);
    h ^ (h >> 15)
}

/// Gradient noise, roughly in `-1..1`.
fn noise(seed: u32, x: f32, y: f32) -> f32 {
    let (x0, y0) = (x.floor(), y.floor());
    let (xi, yi) = (x0 as i32, y0 as i32);
    let (fx, fy) = (x - x0, y - y0);
    let gradient = |ix: i32, iy: i32, dx: f32, dy: f32| {
        const D: f32 = std::f32::consts::FRAC_1_SQRT_2;
        match hash(seed, ix, iy) & 7 {
            0 => dx,
            1 => -dx,
            2 => dy,
            3 => -dy,
            4 => (dx + dy) * D,
            5 => (dx - dy) * D,
            6 => (dy - dx) * D,
            _ => -(dx + dy) * D,
        }
    };
    let fade = |t: f32| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    let lerp = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let (u, v) = (fade(fx), fade(fy));
    let bottom = lerp(gradient(xi, yi, fx, fy), gradient(xi + 1, yi, fx - 1.0, fy), u);
    let top = lerp(gradient(xi, yi + 1, fx, fy - 1.0), gradient(xi + 1, yi + 1, fx - 1.0, fy - 1.0), u);
    lerp(bottom, top, v) * std::f32::consts::SQRT_2
}

/// Several octaves of [`noise`], roughly in `-1..1`.
fn fbm(seed: u32, x: f32, y: f32, octaves: u32) -> f32 {
    let (mut sum, mut amplitude, mut frequency, mut total) = (0.0, 1.0, 1.0, 0.0);
    for octave in 0..octaves {
        sum += noise(seed.wrapping_add(octave), x * frequency, y * frequency) * amplitude;
        total += amplitude;
        amplitude *= 0.5;
        frequency *= 2.0;
    }
    sum / total
}

fn smoothstep(lo: f32, hi: f32, v: f32) -> f32 {
    let t = ((v - lo) / (hi - lo)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rve_protocol::BlockPos;

    fn is_rock_or_ore(block: BlockId) -> bool {
        core::ROCKS.contains(&block) || core::ORES.contains(&block)
    }

    fn block_at(generator: &Generator, x: i32, y: i32, z: i32) -> BlockId {
        let (chunk, index) = crate::split(BlockPos::new(x, y, z));
        generator.generate(chunk).get(index)
    }

    #[test]
    fn generation_is_deterministic_and_seeded() {
        let pos = ChunkPos::new(0, 0, 0);
        assert_eq!(Generator::new(1).generate(pos), Generator::new(1).generate(pos));
        assert_ne!(Generator::new(1).generate(pos), Generator::new(2).generate(pos));
    }

    #[test]
    fn sky_is_air_and_depths_are_rock() {
        let generator = Generator::new(7);
        assert_eq!(generator.generate(ChunkPos::new(0, 40, 0)), Chunk::filled(core::AIR));
        let deep = generator.generate(ChunkPos::new(0, -40, 0));
        assert!((0..CHUNK_VOLUME).all(|i| is_rock_or_ore(deep.get(i))));
    }

    #[test]
    fn columns_match_the_height_function() {
        let generator = Generator::new(7);
        for (x, z) in [(0, 0), (17, 5), (-40, 90), (300, -77)] {
            let h = generator.height(x, z);
            let block = |y: i32| block_at(&generator, x, y, z);
            assert_ne!(block(h), core::AIR, "ground at its height");
            assert_ne!(block(h), core::WATER);
            assert!(is_rock_or_ore(block(h - 10)), "{:?}", block(h - 10));
            let above = block(h + 1);
            if h < SEA_LEVEL {
                assert_eq!(above, core::WATER);
            } else {
                assert!([core::AIR, core::LOG, core::LEAVES].contains(&above), "{above:?}");
            }
        }
    }

    #[test]
    fn terrain_varies_but_stays_in_range() {
        let generator = Generator::new(7);
        let heights: Vec<i32> =
            (-50..50).flat_map(|i| [generator.height(i * 37, i * 11), generator.height(i * 5, -i * 53)]).collect();
        let (lo, hi) = (heights.iter().min().unwrap(), heights.iter().max().unwrap());
        assert!(hi - lo > 20, "flat world: {lo}..{hi}");
        assert!(*lo > -64 && *hi < 192, "out of range: {lo}..{hi}");
        let spawn = generator.spawn_point();
        assert!(spawn[1] > SEA_LEVEL as f32);
    }

    #[test]
    fn rock_lies_in_three_layers_oldest_at_the_bottom() {
        let generator = Generator::new(7);
        for (x, z) in [(0, 0), (500, 120), (-300, -900)] {
            let column = generator.column(x, z);
            assert!(column.metamorphic_floor < column.sedimentary_floor);
            let mut layers = Vec::new();
            for y in (-90..column.height - SOIL_DEPTH).rev() {
                let block = block_at(&generator, x, y, z);
                if let Some(layer) = (0..3).find(|layer| column.rocks[*layer] == block)
                    && layers.last() != Some(&layer)
                {
                    layers.push(layer);
                }
            }
            // Going down, the layers appear in order and never repeat.
            assert!(layers.is_sorted(), "{layers:?}");
            assert_eq!(layers.last(), Some(&2), "igneous rock at the bottom");
        }
    }

    #[test]
    fn ore_comes_in_veins_that_match_their_rock() {
        let generator = Generator::new(7);
        let mut found = [0usize; 4];
        let mut total = 0;
        for cx in -3..3 {
            for cz in -3..3 {
                for cy in -3..0 {
                    let chunk = generator.generate(ChunkPos::new(cx, cy, cz));
                    for i in 0..CHUNK_VOLUME {
                        total += 1;
                        if let Some(ore) = core::ORES.iter().position(|ore| *ore == chunk.get(i)) {
                            found[ore] += 1;
                        }
                    }
                }
            }
        }
        let share = found.iter().sum::<usize>() as f32 / total as f32;
        assert!((0.002..0.03).contains(&share), "ore is {:.2}% of the rock", share * 100.0);
        assert!(found.iter().all(|count| *count > 0), "every ore occurs somewhere: {found:?}");

        // Coal only forms in sedimentary rock, tin only in igneous.
        for cy in -3..0 {
            let pos = ChunkPos::new(1, cy, -2);
            let (chunk, origin) = (generator.generate(pos), pos.origin());
            for z in 0..CHUNK_SIZE {
                for y in 0..CHUNK_SIZE {
                    for x in 0..CHUNK_SIZE {
                        let block = chunk.get(local_index(x as usize, y as usize, z as usize));
                        // Veins are small, so the rock at a vein block is
                        // nearly always the rock at its centre; allow the
                        // neighbouring layer.
                        let column = generator.column(origin.x + x, origin.z + z);
                        let layer = column.layer(origin.y + y);
                        match block {
                            core::COAL_ORE => assert!(layer <= 1, "coal in layer {layer}"),
                            core::TIN_ORE => assert!(layer >= 1, "tin in layer {layer}"),
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn climate_shapes_the_surface() {
        let generator = Generator::new(7);
        let mut surfaces = std::collections::BTreeMap::new();
        for i in -60..60 {
            for (x, z) in [(i * 53, i * 17), (i * 29, -i * 61), (-i * 71, i * 43)] {
                let column = generator.column(x, z);
                let climate = generator.climate(x, column.height, z);
                *surfaces.entry(column.surface).or_insert(0) += 1;
                assert!((0.0..=1.0).contains(&climate.rainfall));
                assert!((-40.0..50.0).contains(&climate.temperature));
                if column.surface == core::GRASS {
                    assert!(climate.rainfall >= 0.4 && column.height > SEA_LEVEL + 1);
                }
                if column.surface == core::SNOW {
                    assert!(climate.temperature < 0.0);
                }
            }
        }
        // Higher is colder.
        assert!(generator.climate(0, 100, 0).temperature < generator.climate(0, 10, 0).temperature - 10.0);
        // One seed, several kinds of country.
        assert!(surfaces.len() >= 4, "{surfaces:?}");
        assert!(surfaces.contains_key(&core::GRASS));
    }
}
