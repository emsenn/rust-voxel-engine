//! Wire types shared by every part of the engine.
//!
//! Nothing in the engine shares memory across an isolate boundary (main
//! thread ↔ simulation worker ↔ mod sandbox). Everything that crosses one is
//! a value from this crate, encoded with [`encode`] and decoded with
//! [`decode`]. Keeping the vocabulary in one dependency-light `no_std` crate
//! means a mod links exactly the same definitions as the engine does.

#![no_std]

extern crate alloc;

pub mod client;
pub mod modabi;

use alloc::{string::String, vec::Vec};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// A position or direction in world space, in blocks.
pub type Vec3 = [f32; 3];

/// Runtime id of a block type. Ids are assigned by the block registry in
/// registration order and are only stable within one running world; the
/// durable identity of a block is its [`BlockDef::name`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default, Serialize, Deserialize)]
pub struct BlockId(pub u16);

impl BlockId {
    pub const AIR: BlockId = BlockId(0);

    pub fn is_air(self) -> bool {
        self == Self::AIR
    }
}

/// Integer coordinates of one block.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, Serialize, Deserialize)]
pub struct BlockPos {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl BlockPos {
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    /// The block containing a world-space point.
    pub fn containing(p: Vec3) -> Self {
        Self::new(floor(p[0]), floor(p[1]), floor(p[2]))
    }

    pub const fn offset(self, dx: i32, dy: i32, dz: i32) -> Self {
        Self::new(self.x + dx, self.y + dy, self.z + dz)
    }

    /// World-space centre of the block.
    pub fn center(self) -> Vec3 {
        [self.x as f32 + 0.5, self.y as f32 + 0.5, self.z as f32 + 0.5]
    }
}

/// `f32::floor` is not available in `core`.
fn floor(v: f32) -> i32 {
    let t = v as i32;
    if (t as f32) > v { t - 1 } else { t }
}

/// Everything the engine knows about a block type.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct BlockDef {
    /// Namespaced name, `"<mod>:<block>"`, e.g. `"core:stone"`.
    pub name: String,
    /// Colour of the faces.
    pub color: [u8; 3],
    /// Colour of the upward face, when it differs from `color`.
    pub top_color: Option<[u8; 3]>,
    /// Whether entities and rays collide with the block.
    pub solid: bool,
    /// Whether the block is drawn at full brightness, ignoring shading.
    pub glow: bool,
}

impl BlockDef {
    /// A solid, non-glowing block of a single colour.
    pub fn new(name: impl Into<String>, color: [u8; 3]) -> Self {
        Self { name: name.into(), color, top_color: None, solid: true, glow: false }
    }

    pub fn top(mut self, color: [u8; 3]) -> Self {
        self.top_color = Some(color);
        self
    }

    pub fn glow(mut self) -> Self {
        self.glow = true;
        self
    }

    pub fn non_solid(mut self) -> Self {
        self.solid = false;
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// A byte buffer that is encoded as one length-prefixed blob instead of
/// element by element.
#[derive(Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Bytes(#[serde(with = "serde_bytes")] pub Vec<u8>);

impl core::fmt::Debug for Bytes {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "Bytes({} bytes)", self.0.len())
    }
}

/// Why a message could not be decoded.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct DecodeError;

impl core::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("malformed message")
    }
}

impl core::error::Error for DecodeError {}

/// Encodes a message for the wire ([postcard](https://postcard.jamesmunns.com/wire-format)).
pub fn encode<T: Serialize>(msg: &T) -> Vec<u8> {
    postcard::to_allocvec(msg).expect("protocol types always serialise")
}

/// Decodes a message produced by [`encode`].
pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, DecodeError> {
    postcard::from_bytes(bytes).map_err(|_| DecodeError)
}
