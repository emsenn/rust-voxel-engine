//! The contract between the engine and a mod.
//!
//! A mod is a WebAssembly module that the engine treats as an actor: it has
//! private state, receives [`ModEvent`]s one at a time and answers by sending
//! messages back. The binary interface is deliberately tiny so that a mod can
//! be written in any language that compiles to WebAssembly.
//!
//! # Binary interface, version 1
//!
//! The mod exports:
//!
//! | export | signature | purpose |
//! |---|---|---|
//! | `memory` | linear memory | the engine reads and writes messages here |
//! | `rve_alloc` | `(len: i32) -> i32` | returns a pointer to `len` writable bytes |
//! | `rve_receive` | `(ptr: i32, len: i32)` | handles one encoded [`ModEvent`]; takes ownership of the buffer |
//!
//! The mod imports, from module `rve`:
//!
//! | import | signature | purpose |
//! |---|---|---|
//! | `send` | `(ptr: i32, len: i32)` | queues one encoded [`ModCommand`] |
//! | `call` | `(ptr: i32, len: i32) -> i32` | answers one encoded [`ModCall`] now; returns the reply's length |
//! | `reply` | `(out: i32)` | copies the encoded [`ModReply`] of the last `call` to `out` |
//!
//! The engine copies what `send` and `call` point at before returning, so
//! the mod may free or reuse the buffers immediately.
//!
//! Commands are *deferred*: every mod handling events in a tick sees the same
//! world, and the queued commands are applied afterwards in a fixed order.
//! Calls are immediate, and are limited to reads and to registration.
//!
//! All messages use the encoding of [`crate::encode`].

use alloc::{string::String, vec::Vec};
use serde::{Deserialize, Serialize};

use crate::{BlockDef, BlockId, BlockPos, LogLevel, Vec3};

/// Version of the binary interface described in the module documentation.
pub const ABI_VERSION: u32 = 1;

/// Name of the wasm import module that provides `send`, `call` and `reply`.
pub const IMPORT_MODULE: &str = "rve";

/// Who changed something in the world.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Cause {
    /// The player with this id.
    Player(u32),
    /// A mod; `own` is true when it is the mod receiving the event.
    Mod { own: bool },
    /// The engine itself.
    Engine,
}

/// Engine → mod.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ModEvent {
    /// Always the first event. Sent again after a crash, to a fresh instance.
    Init { abi: u32, tick: u64 },
    /// One simulation step has begun. Requires [`Topics::TICK`].
    Tick { tick: u64 },
    /// A block was replaced. Requires [`Topics::BLOCKS`].
    BlockChanged { pos: BlockPos, old: BlockId, new: BlockId, cause: Cause },
    /// An entity this mod spawned reached the end of its lifetime.
    /// Requires [`Topics::ENTITIES`].
    EntityExpired { tag: u32, pos: Vec3, vel: Vec3 },
    /// Requires [`Topics::PLAYERS`].
    PlayerJoined { player: u32 },
    /// Requires [`Topics::PLAYERS`].
    PlayerLeft { player: u32 },
}

/// The kinds of event a mod can ask to receive.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Topics(pub u32);

impl Topics {
    pub const NONE: Topics = Topics(0);
    pub const TICK: Topics = Topics(1);
    pub const BLOCKS: Topics = Topics(1 << 1);
    pub const ENTITIES: Topics = Topics(1 << 2);
    pub const PLAYERS: Topics = Topics(1 << 3);

    pub fn contains(self, other: Topics) -> bool {
        self.0 & other.0 == other.0
    }
}

impl core::ops::BitOr for Topics {
    type Output = Topics;
    fn bitor(self, rhs: Topics) -> Topics {
        Topics(self.0 | rhs.0)
    }
}

impl ModEvent {
    /// The subscription an event needs; `None` for events every mod gets.
    pub fn topic(&self) -> Option<Topics> {
        match self {
            ModEvent::Init { .. } => None,
            ModEvent::Tick { .. } => Some(Topics::TICK),
            ModEvent::BlockChanged { .. } => Some(Topics::BLOCKS),
            ModEvent::EntityExpired { .. } => Some(Topics::ENTITIES),
            ModEvent::PlayerJoined { .. } | ModEvent::PlayerLeft { .. } => Some(Topics::PLAYERS),
        }
    }
}

/// A simple physical entity drawn as a cube of a block's colour.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct SpawnEntity {
    pub pos: Vec3,
    /// Blocks per second.
    pub vel: Vec3,
    /// Block whose colour (and glow) the cube takes.
    pub block: BlockId,
    /// Edge length in blocks.
    pub scale: f32,
    /// Downward acceleration in blocks per second squared.
    pub gravity: f32,
    /// Ticks until the entity is removed.
    pub lifetime: u32,
    /// Echoed in [`ModEvent::EntityExpired`]; meaning is up to the mod.
    pub tag: u32,
}

/// Mod → engine, applied after every mod has handled the tick's events.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ModCommand {
    Log {
        level: LogLevel,
        text: String,
    },
    /// Replaces the set of topics the mod receives.
    Subscribe(Topics),
    SetBlock {
        pos: BlockPos,
        block: BlockId,
    },
    Spawn(SpawnEntity),
    /// Shows a line of text to every player.
    Announce {
        text: String,
    },
}

/// Mod → engine, answered before `call` returns.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ModCall {
    /// Registers a block type, or updates it if the name is taken.
    RegisterBlock(BlockDef),
    BlockByName(String),
    /// Air if the position is not loaded.
    GetBlock(BlockPos),
    /// Height of the highest solid block in a column, if it is loaded.
    SurfaceHeight {
        x: i32,
        z: i32,
    },
    Players,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct PlayerInfo {
    pub id: u32,
    pub pos: Vec3,
    pub dir: Vec3,
}

/// Engine → mod, the result of a [`ModCall`].
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ModReply {
    Block(BlockId),
    MaybeBlock(Option<BlockId>),
    Height(Option<i32>),
    Players(Vec<PlayerInfo>),
    /// The call was malformed or not permitted.
    Error(String),
}
