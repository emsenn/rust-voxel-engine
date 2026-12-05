//! Voxel data structures and algorithms.
//!
//! Everything here is plain data and pure functions with no knowledge of the
//! ECS, actors, the browser or rendering APIs, so it can be used from any
//! isolate and tested natively.

mod chunk;
pub mod jobs;
pub mod mesh;
mod raycast;
mod registry;
mod world;
pub mod worldgen;

pub use chunk::{CHUNK_BITS, CHUNK_SIZE, CHUNK_VOLUME, Chunk, ChunkPos, local_index, split};
pub use raycast::{RayHit, raycast};
pub use registry::{BlockRegistry, core};
pub use rve_protocol::{BlockDef, BlockId, BlockPos};
pub use world::{PADDED_SIZE, PADDED_VOLUME, PaddedChunk, VoxelWorld};
