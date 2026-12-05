//! Wire types shared by every part of the engine.
//!
//! Nothing in the engine shares memory across an isolate boundary (main
//! thread ↔ simulation worker ↔ mod sandbox). Everything that crosses one is
//! a value from this crate, encoded with [`encode`] and decoded with
//! [`decode`]. Keeping the vocabulary in one dependency-light `no_std` crate
//! means a mod links exactly the same definitions as the engine does.

#![no_std]

extern crate alloc;

pub mod calendar;
pub mod client;
pub mod manifest;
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
    /// Whether a player who "places" against the block uses it instead.
    /// Using a block changes nothing by itself; it is reported to the mods
    /// watching the block.
    pub interactive: bool,
    /// Whether the block drops when nothing solid is beneath it, like sand.
    pub falls: bool,
    /// How long the block takes to dig, in ticks, for whatever digs at a
    /// finite speed (an in-game machine, say).
    pub hardness: u8,
}

impl BlockDef {
    /// A solid, non-glowing block of a single colour.
    pub fn new(name: impl Into<String>, color: [u8; 3]) -> Self {
        Self {
            name: name.into(),
            color,
            top_color: None,
            solid: true,
            glow: false,
            interactive: false,
            falls: false,
            hardness: BlockDef::DEFAULT_HARDNESS,
        }
    }

    pub const DEFAULT_HARDNESS: u8 = 10;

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

    pub fn interactive(mut self) -> Self {
        self.interactive = true;
        self
    }

    pub fn falls(mut self) -> Self {
        self.falls = true;
        self
    }

    pub fn hardness(mut self, ticks: u8) -> Self {
        self.hardness = ticks;
        self
    }

    /// The part of the name before the colon: the mod that owns the block.
    pub fn namespace(&self) -> &str {
        self.name.split_once(':').map_or("", |(namespace, _)| namespace)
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

/// A value in the vocabulary the engine shares with things that are not
/// written against its Rust types: the arguments and results of device
/// calls, and anything else that crosses into an in-game computer.
///
/// It is deliberately small. A [`Key`](Datum::Key) is a symbolic constant
/// (`:ok`, `:north`), distinct from the text of a [`Str`](Datum::Str). A
/// [`Map`](Datum::Map) keeps its entries in the order they were given.
#[derive(Clone, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum Datum {
    #[default]
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Key(String),
    List(Vec<Datum>),
    Map(Vec<(Datum, Datum)>),
}

impl Datum {
    /// A [`Datum::Key`].
    pub fn key(name: impl Into<String>) -> Self {
        Datum::Key(name.into())
    }

    pub fn is_nil(&self) -> bool {
        matches!(self, Datum::Nil)
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Datum::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Datum::Int(value) => Some(*value),
            _ => None,
        }
    }

    /// The value as a float; integers convert.
    pub fn as_float(&self) -> Option<f64> {
        match self {
            Datum::Float(value) => Some(*value),
            Datum::Int(value) => Some(*value as f64),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Datum::Str(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_key(&self) -> Option<&str> {
        match self {
            Datum::Key(value) => Some(value),
            _ => None,
        }
    }

    pub fn as_list(&self) -> Option<&[Datum]> {
        match self {
            Datum::List(items) => Some(items),
            _ => None,
        }
    }

    /// Looks up an entry of a [`Datum::Map`].
    pub fn get(&self, key: &Datum) -> Option<&Datum> {
        match self {
            Datum::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

impl From<bool> for Datum {
    fn from(value: bool) -> Self {
        Datum::Bool(value)
    }
}

impl From<i64> for Datum {
    fn from(value: i64) -> Self {
        Datum::Int(value)
    }
}

impl From<i32> for Datum {
    fn from(value: i32) -> Self {
        Datum::Int(value.into())
    }
}

impl From<f64> for Datum {
    fn from(value: f64) -> Self {
        Datum::Float(value)
    }
}

impl From<&str> for Datum {
    fn from(value: &str) -> Self {
        Datum::Str(value.into())
    }
}

impl From<String> for Datum {
    fn from(value: String) -> Self {
        Datum::Str(value)
    }
}

impl<T: Into<Datum>> From<Vec<T>> for Datum {
    fn from(items: Vec<T>) -> Self {
        Datum::List(items.into_iter().map(Into::into).collect())
    }
}

impl<T: Into<Datum>> From<Option<T>> for Datum {
    fn from(value: Option<T>) -> Self {
        value.map_or(Datum::Nil, Into::into)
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
