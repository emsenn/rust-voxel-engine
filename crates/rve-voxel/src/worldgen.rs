//! Procedural terrain.
//!
//! Generation is a pure function of the seed and the chunk position, built
//! only from integer hashing and basic float arithmetic, so every isolate
//! and every machine produces the same world.

use rve_protocol::{BlockId, Vec3};

use crate::{CHUNK_SIZE, CHUNK_VOLUME, Chunk, ChunkPos, core, local_index};

/// Water fills every empty block at or below this height.
pub const SEA_LEVEL: i32 = 8;

/// Tallest tree, trunk plus crown, above the ground.
const TREE_REACH: i32 = 9;
/// How far a tree's crown extends sideways from its trunk.
const CROWN_RADIUS: i32 = 2;

#[derive(Clone, Copy, Debug)]
pub struct Generator {
    seed: u32,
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

    pub fn generate(&self, pos: ChunkPos) -> Chunk {
        const N: usize = CHUNK_SIZE as usize;
        let origin = pos.origin();
        let mut heights = [0i32; N * N];
        let (mut lowest, mut highest) = (i32::MAX, i32::MIN);
        for z in 0..N {
            for x in 0..N {
                let h = self.height(origin.x + x as i32, origin.z + z as i32);
                heights[x + z * N] = h;
                lowest = lowest.min(h);
                highest = highest.max(h);
            }
        }
        // Most chunks are entirely above or below the terrain.
        if origin.y > highest.max(SEA_LEVEL) + TREE_REACH {
            return Chunk::Uniform(core::AIR);
        }
        if origin.y + CHUNK_SIZE <= lowest - 3 {
            return Chunk::Uniform(core::STONE);
        }

        let mut blocks = vec![core::AIR; CHUNK_VOLUME].into_boxed_slice();
        for z in 0..N {
            for x in 0..N {
                let h = heights[x + z * N];
                let surface = self.surface(origin.x + x as i32, origin.z + z as i32, h);
                let soil = match surface {
                    core::GRASS => core::DIRT,
                    other => other,
                };
                for y in 0..N {
                    let wy = origin.y + y as i32;
                    blocks[local_index(x, y, z)] = if wy > h {
                        if wy <= SEA_LEVEL { core::WATER } else { core::AIR }
                    } else if wy == h {
                        surface
                    } else if wy >= h - 3 {
                        soil
                    } else {
                        core::STONE
                    };
                }
            }
        }

        // Trees are placed per column, so a tree rooted in a neighbouring
        // chunk still contributes the part of its crown that reaches in.
        for tz in origin.z - CROWN_RADIUS..origin.z + CHUNK_SIZE + CROWN_RADIUS {
            for tx in origin.x - CROWN_RADIUS..origin.x + CHUNK_SIZE + CROWN_RADIUS {
                let roll = hash(self.seed ^ 0x7ee5, tx, tz);
                if !roll.is_multiple_of(150) {
                    continue;
                }
                let h = self.height(tx, tz);
                if self.surface(tx, tz, h) != core::GRASS {
                    continue;
                }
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

        let mut chunk = Chunk::Dense(blocks);
        chunk.compact();
        chunk
    }

    /// The block type on top of a column of the given height.
    fn surface(&self, x: i32, z: i32, height: i32) -> BlockId {
        let jitter = (hash(self.seed ^ 0x50f7, x, z) % 5) as i32;
        if height <= SEA_LEVEL + 1 {
            core::SAND
        } else if height > 78 + jitter {
            core::SNOW
        } else if height > 60 + jitter {
            core::STONE
        } else {
            core::GRASS
        }
    }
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

    #[test]
    fn generation_is_deterministic_and_seeded() {
        let pos = ChunkPos::new(0, 0, 0);
        assert_eq!(Generator::new(1).generate(pos), Generator::new(1).generate(pos));
        assert_ne!(Generator::new(1).generate(pos), Generator::new(2).generate(pos));
    }

    #[test]
    fn sky_is_air_and_depths_are_stone() {
        let generator = Generator::new(7);
        assert_eq!(generator.generate(ChunkPos::new(0, 40, 0)), Chunk::Uniform(core::AIR));
        assert_eq!(generator.generate(ChunkPos::new(0, -40, 0)), Chunk::Uniform(core::STONE));
    }

    #[test]
    fn columns_match_the_height_function() {
        let generator = Generator::new(7);
        for (x, z) in [(0, 0), (17, 5), (-40, 90), (300, -77)] {
            let h = generator.height(x, z);
            let block = |y: i32| {
                let (chunk, index) = crate::split(BlockPos::new(x, y, z));
                generator.generate(chunk).get(index)
            };
            assert_ne!(block(h), core::AIR, "ground at its height");
            assert_ne!(block(h), core::WATER);
            assert_eq!(block(h - 10), core::STONE);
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
}
