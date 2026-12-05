//! The contract between the engine and a mod.
//!
//! A mod is a WebAssembly module that the engine treats as an actor: it has
//! private state, receives [`ModEvent`]s one at a time and answers by sending
//! messages back. The binary interface is deliberately tiny so that a mod can
//! be written in any language that compiles to WebAssembly.
//!
//! # Binary interface, version 2
//!
//! The module carries a manifest in a custom section; see
//! [`crate::manifest`].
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
//! # Commands and calls
//!
//! **Every handler is a transaction.** Commands are only queued while the
//! handler runs. If it returns normally they take effect; if it traps, runs
//! out of fuel or sends something malformed, everything it queued is
//! discarded (except [`ModCommand::Log`] lines, which are how an error
//! message gets out) and the mod is restarted.
//!
//! Commands that concern only the mod itself (subscriptions, timers,
//! storage, …) take effect as soon as the handler returns. Commands that
//! change the world are applied after *every* mod has handled the tick's
//! events, so all mods see the same world within a tick.
//!
//! Calls are answered immediately, and are limited to reads and to
//! registration.
//!
//! All messages use the encoding of [`crate::encode`].

use alloc::{string::String, vec::Vec};
use serde::{Deserialize, Serialize};

use crate::{BlockDef, BlockId, BlockPos, Bytes, Datum, LogLevel, Vec3};

/// Version of the binary interface described in the module documentation.
pub const ABI_VERSION: u32 = 2;

/// Name of the wasm import module that provides `send`, `call` and `reply`.
pub const IMPORT_MODULE: &str = "rve";

/// Who changed something in the world.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Cause {
    /// The player with this id.
    Player(u32),
    /// A mod; `own` is true when it is the mod receiving the event.
    Mod { own: bool },
    /// The world's own rules: a loose block that fell, say.
    Engine,
    /// The in-game machine with this id, e.g. a turtle that dug.
    Machine(u64),
}

/// Why a mod is being started.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum StartReason {
    /// Loaded for the first time this session, or after being unloaded.
    Loaded,
    /// Replaced a running mod with the same id.
    Reloaded,
    /// Restarted by the supervisor after a crash.
    Restarted,
}

/// Engine → mod.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ModEvent {
    /// Always the first event a fresh instance receives. Subscriptions,
    /// watches, timers and listens of an earlier instance are gone; storage
    /// is not.
    Start { abi: u32, tick: u64, reason: StartReason },
    /// One simulation step has begun. Requires [`Topics::TICK`].
    Tick { tick: u64 },
    /// A timer set with [`ModCommand::SetTimer`] is due.
    Timer { token: u64 },
    /// A block was replaced. Requires [`Topics::BLOCKS`], or a
    /// [`ModCommand::Watch`] on `old` or `new`.
    BlockChanged { pos: BlockPos, old: BlockId, new: BlockId, cause: Cause },
    /// A player used an [interactive](BlockDef::interactive) block. Requires
    /// [`Topics::BLOCKS`], or a [`ModCommand::Watch`] on `block`.
    BlockUsed { player: u32, pos: BlockPos, block: BlockId },
    /// An entity this mod spawned reached the end of its lifetime.
    /// Requires [`Topics::ENTITIES`].
    EntityExpired { tag: u32, pos: Vec3, vel: Vec3 },
    /// Requires [`Topics::PLAYERS`].
    PlayerJoined { player: u32 },
    /// Requires [`Topics::PLAYERS`].
    PlayerLeft { player: u32 },
    /// Another mod (or this one) published on a topic this mod
    /// [listens](ModCommand::Listen) to. `from` is the publisher's id and
    /// `topic` the full name, `"<from>:<topic>"`.
    Message { from: String, topic: String, payload: Bytes },
    /// Something invoked a method of a device this mod registered with
    /// [`ModCall::RegisterDevice`]. Answer with [`ModCommand::DeviceReply`],
    /// in this handler or a later one.
    DeviceCall { call: u64, pos: BlockPos, method: String, args: Vec<Datum> },
}

/// The kinds of broadcast event a mod can ask to receive.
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

    pub fn without(self, other: Topics) -> Topics {
        Topics(self.0 & !other.0)
    }
}

impl core::ops::BitOr for Topics {
    type Output = Topics;
    fn bitor(self, rhs: Topics) -> Topics {
        Topics(self.0 | rhs.0)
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

/// Mod → engine, queued until the handler returns. See the
/// [module documentation](self) for when each kind takes effect. The
/// permission a command needs is named in its description.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ModCommand {
    Log {
        level: LogLevel,
        text: String,
    },
    /// Replaces the set of topics the mod receives.
    Subscribe(Topics),
    /// Also deliver [`ModEvent::BlockChanged`] and [`ModEvent::BlockUsed`]
    /// events that involve this block type, whether or not the mod is
    /// subscribed to [`Topics::BLOCKS`].
    Watch {
        block: BlockId,
    },
    /// Replaces a block. Permission: `world`.
    SetBlock {
        pos: BlockPos,
        block: BlockId,
    },
    /// Permission: `entities`.
    Spawn(SpawnEntity),
    /// Shows a line of text to every player. Permission: `chat`.
    Announce {
        text: String,
    },
    /// Delivers [`ModEvent::Timer`] with this token `delay` ticks from now
    /// (at least one).
    SetTimer {
        delay: u32,
        token: u64,
    },
    /// Stores a value under a key, or deletes the key. Permission: `storage`.
    StorageSet {
        key: String,
        value: Option<Bytes>,
    },
    /// Publishes a message on the topic `"<this mod's id>:<topic>"`. It is
    /// delivered in the next tick to every mod listening to that name.
    /// Permission: `messages`.
    Publish {
        topic: String,
        payload: Bytes,
    },
    /// Receive what is published under this full topic name,
    /// `"<publisher's id>:<topic>"`.
    Listen {
        topic: String,
    },
    /// Completes a [`ModEvent::DeviceCall`]. Permission: `devices`.
    DeviceReply {
        call: u64,
        result: Result<Datum, String>,
    },
}

/// One method of a device, for the benefit of whoever programs against it.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct MethodDoc {
    pub name: String,
    pub doc: String,
}

/// Mod → engine, answered before `call` returns.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ModCall {
    /// Registers a block type, or updates it if the name is taken. The name
    /// must be in the mod's namespace, `"<id>:<block>"`. Permission:
    /// `blocks`.
    RegisterBlock(BlockDef),
    BlockByName(String),
    /// The definition of a block type.
    BlockInfo(BlockId),
    /// Air if the position is not loaded.
    GetBlock(BlockPos),
    /// Height of the highest solid block in a column, if it is loaded.
    SurfaceHeight {
        x: i32,
        z: i32,
    },
    /// Permission: `players`.
    Players,
    /// Reads a value written with [`ModCommand::StorageSet`] by an earlier
    /// handler. Permission: `storage`.
    StorageGet {
        key: String,
    },
    /// Makes every block of a type the mod registered a device that in-game
    /// computers can call. `kind` names the sort of device (`"detonator"`);
    /// `doc` and `methods` are shown to players. Registering again replaces
    /// the description. Permission: `devices`.
    RegisterDevice {
        block: BlockId,
        kind: String,
        doc: String,
        methods: Vec<MethodDoc>,
    },
    /// The climate at a position, at the current time of day and year. See
    /// [`crate::calendar`] for what a tick count means as a date.
    Climate(BlockPos),
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct PlayerInfo {
    pub id: u32,
    pub pos: Vec3,
    pub dir: Vec3,
}

/// What the weather is like somewhere.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct Climate {
    /// Degrees Celsius, now.
    pub temperature: f32,
    /// Degrees Celsius, averaged over the year.
    pub mean_temperature: f32,
    /// Millimetres of rain a year.
    pub rainfall: f32,
}

/// Engine → mod, the result of a [`ModCall`].
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ModReply {
    Ok,
    Block(BlockId),
    MaybeBlock(Option<BlockId>),
    Def(Option<BlockDef>),
    Height(Option<i32>),
    Players(Vec<PlayerInfo>),
    Bytes(Option<Bytes>),
    /// The call was malformed or not permitted.
    Error(String),
    Climate(Climate),
}
