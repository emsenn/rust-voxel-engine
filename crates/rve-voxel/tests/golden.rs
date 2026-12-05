//! Pins the generated world and its meshes, bit for bit.
//!
//! Worlds are not stored whole: a saved world keeps the seed and the blocks
//! that were changed, and every isolate generates the rest. A change to the
//! generator's output would silently corrupt every saved world, and a change
//! to the mesher's would be a visible regression, so both are compared here
//! against hashes taken from a known-good revision.
//!
//! If a change is *meant* to alter the terrain or the meshes, run
//!
//! ```bash
//! GOLDEN_PRINT=1 cargo test --release -p rve-voxel --test golden -- --nocapture --include-ignored
//! ```
//!
//! and replace the constants, knowing what that does to existing worlds.

use rve_voxel::{
    BlockRegistry, CHUNK_VOLUME, ChunkPos, VoxelWorld,
    mesh::{MeshPalette, mesh},
    worldgen::Generator,
};

const SEED: u32 = 1337;

/// FNV-1a, 64 bits.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
}

/// A box of chunks: the columns within `reach` of `(x, z)`, from `y.0` to
/// `y.1`.
struct Region {
    name: &'static str,
    x: i32,
    z: i32,
    y: (i32, i32),
    reach: i32,
}

/// Chosen to cover every kind of country the generator makes; the comments
/// say what stands there for [`SEED`].
const REGIONS: [Region; 9] = [
    // Rolling grassland with trees and a shore, the sky above, rock below.
    Region { name: "spawn", x: 0, z: 0, y: (-2, 3), reach: 2 },
    // Nothing but rock and ore veins, down through all three strata.
    Region { name: "deep", x: 3, z: -2, y: (-6, -2), reach: 1 },
    // A mountain above the tree line, 91 blocks high, with uplifted strata.
    Region { name: "mountain", x: -6, z: 33, y: (-1, 5), reach: 1 },
    // Sea bed under open water.
    Region { name: "ocean", x: -45, z: -30, y: (-2, 1), reach: 1 },
    // Negative coordinates on every axis.
    Region { name: "negative", x: -9, z: -7, y: (-3, 2), reach: 1 },
    // Snow.
    Region { name: "cold", x: -32, z: -117, y: (-1, 2), reach: 1 },
    // Sand.
    Region { name: "desert", x: 103, z: -106, y: (-1, 2), reach: 1 },
    // Far from the origin, where a float has fewer bits left for detail.
    Region { name: "far", x: 3100, z: -2900, y: (-1, 2), reach: 1 },
    Region { name: "far negative", x: -1500, z: 2100, y: (-2, 2), reach: 1 },
];

const WORLD: [u64; 9] = [
    0x87455f30936ea0ee,
    0x9dff6ca259be31c8,
    0xa3f51b2ac926e4db,
    0x1cc904f844119b96,
    0x10424bde6c50ccd7,
    0x43eb68f4d6a0518e,
    0xfe714fb1aef8949c,
    0xffd3d8abcfbc0981,
    0x436220ed2fc010ad,
];
const MESHES: [u64; 9] = [
    0x7740bde302cd609d,
    0x5467b0da1d106495,
    0x66c3a624c01d4f18,
    0xffa6095e523683c5,
    0x1c143427685f059f,
    0x942df2484bfefedc,
    0x6a7786d0b1a2b508,
    0x83c348655ff6e306,
    0xbdbbfc45afef0cdf,
];
const WIDE: u64 = 0x5d5db1e81471fdcc;

fn hash_chunk(generator: &Generator, pos: ChunkPos, hash: &mut Fnv) {
    let chunk = generator.generate(pos);
    for i in 0..CHUNK_VOLUME {
        hash.write(&chunk.get(i).0.to_le_bytes());
    }
}

fn positions(region: &Region) -> impl Iterator<Item = ChunkPos> + '_ {
    let side = move || -region.reach..=region.reach;
    (region.y.0..=region.y.1).flat_map(move |y| {
        side().flat_map(move |dz| side().map(move |dx| ChunkPos::new(region.x + dx, y, region.z + dz)))
    })
}

fn printing() -> bool {
    std::env::var_os("GOLDEN_PRINT").is_some()
}

#[test]
fn generated_terrain_is_unchanged() {
    let generator = Generator::new(SEED);
    let mut found = Vec::new();
    for region in &REGIONS {
        let mut hash = Fnv::new();
        for pos in positions(region) {
            hash_chunk(&generator, pos, &mut hash);
        }
        found.push(hash.0);
    }
    if printing() {
        println!("const WORLD: [u64; {}] = {found:#018x?};", found.len());
        return;
    }
    for (region, (found, expected)) in REGIONS.iter().zip(found.iter().zip(WORLD)) {
        assert_eq!(*found, expected, "the terrain of region {:?} changed", region.name);
    }
}

#[test]
fn meshes_are_unchanged() {
    let generator = Generator::new(SEED);
    let palette = MeshPalette::new(BlockRegistry::new().defs());
    let mut found = Vec::new();
    for region in &REGIONS {
        let mut world = VoxelWorld::new();
        for pos in positions(region) {
            world.insert(pos, generator.generate(pos));
        }
        // Only chunks with all their neighbours can be meshed: everything
        // but the outer shell of the region.
        let mut hash = Fnv::new();
        let mut meshed = 0;
        let mut quads = 0;
        for pos in positions(region) {
            if let Some(padded) = world.padded(pos) {
                let bytes = mesh(&padded, &palette);
                hash.write(&(bytes.len() as u32).to_le_bytes());
                hash.write(&bytes);
                meshed += 1;
                quads += bytes.len() / rve_voxel::mesh::QUAD_SIZE;
            }
        }
        let inner = (region.y.1 - region.y.0 - 1) * (2 * region.reach - 1).pow(2);
        assert_eq!(meshed, inner, "region {:?}", region.name);
        // Solid rock has no faces; everywhere else there is a surface.
        assert_eq!(quads > 0, region.name != "deep", "region {:?} drew {quads} quads", region.name);
        found.push(hash.0);
    }
    if printing() {
        println!("const MESHES: [u64; {}] = {found:#018x?};", found.len());
        return;
    }
    for (region, (found, expected)) in REGIONS.iter().zip(found.iter().zip(MESHES)) {
        assert_eq!(*found, expected, "the meshes of region {:?} changed", region.name);
    }
}

/// Several thousand chunks in one sweep. Slow without optimisation, so it
/// is left out of the default run:
///
/// ```bash
/// cargo test --release -p rve-voxel --test golden -- --include-ignored
/// ```
#[test]
#[ignore = "slow in debug builds"]
fn a_wide_sweep_of_terrain_is_unchanged() {
    let mut hash = Fnv::new();
    for seed in [SEED, 7] {
        let generator = Generator::new(seed);
        for y in -5..=6 {
            for z in -12..=12 {
                for x in -12..=12 {
                    // Spread out, to cross many kinds of country.
                    hash_chunk(&generator, ChunkPos::new(x * 3 + 1, y, z * 5 - 2), &mut hash);
                }
            }
        }
    }
    if printing() {
        println!("const WIDE: u64 = {:#018x};", hash.0);
        return;
    }
    assert_eq!(hash.0, WIDE, "the terrain changed");
}
