//! Messages between a client (rendering and input) and the simulation.
//!
//! In the browser these travel over `postMessage` between the main thread and
//! the simulation worker. Nothing in them assumes that: the same messages are
//! meant to cross a WebSocket to a dedicated server.

use alloc::{string::String, vec::Vec};
use serde::{Deserialize, Serialize};

use crate::{BlockDef, BlockId, BlockPos, Bytes, LogLevel, Vec3};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Action {
    /// Remove the block the ray hits.
    Break,
    /// Put a block against the face the ray hits. If the block hit is
    /// [interactive](BlockDef::interactive), use it instead, unless the
    /// player is sneaking.
    Place(BlockId),
}

/// Version of the messages in this module. A client and a simulation only
/// talk if theirs are equal; it changes whenever a message does.
///
/// The check itself has to survive such changes, so three things are
/// frozen: [`ClientToSim::Hello`] is the first variant and begins with the
/// version, and [`SimToClient::Welcome`] and [`SimToClient::Refused`] are
/// the first two variants and begin with it too.
pub const PROTOCOL_VERSION: u32 = 2;

/// Names of the steps of a tick, in the order they run. The simulation
/// reports how long each took in [`SimStats::step_micros`].
pub const STEPS: [&str; 8] = ["input", "mods", "commands", "machines", "blocks", "bodies", "terrain", "publish"];

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ClientToSim {
    /// First message. `view_radius` is in chunks. Answered with
    /// [`SimToClient::Welcome`], or with [`SimToClient::Refused`] if
    /// `protocol` is not the simulation's [`PROTOCOL_VERSION`].
    Hello {
        protocol: u32,
        view_radius: u8,
    },
    /// Where the player is and where they look. Movement is client-driven.
    Pose {
        pos: Vec3,
        dir: Vec3,
    },
    Interact {
        origin: Vec3,
        dir: Vec3,
        action: Action,
        /// Place even when the block hit is interactive.
        sneak: bool,
    },
    /// Loads a mod. Its identity comes from the manifest inside the module;
    /// a running mod with the same id is replaced.
    LoadMod {
        wasm: Bytes,
    },
    UnloadMod {
        id: String,
    },
    /// Something done at the terminal of a machine the player has open. A
    /// terminal is opened by using the machine's block.
    Machine {
        machine: u64,
        input: MachineInput,
    },
}

/// What a player can do at a machine's terminal.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum MachineInput {
    /// A key that is not text: `"enter"`, `"backspace"`, `"left"`, `"f1"`,
    /// or a chord such as `"ctrl-s"`.
    Key(String),
    /// Typed text.
    Text(String),
    /// Pasted text, delivered to the machine in one piece.
    Paste(String),
    /// Switch the machine on, or restart it. Memory is cleared and the disk
    /// kept. In safe mode the machine ignores its owner's startup file.
    Boot {
        safe_mode: bool,
    },
    Shutdown,
    /// Stop watching the terminal.
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum MachinePower {
    Off,
    On,
    /// Stopped by a fault; only a restart helps.
    Halted,
}

/// What a machine's terminal shows.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Screen {
    pub width: u16,
    pub height: u16,
    /// `width * height` characters, row by row.
    pub text: String,
    /// One byte per character: foreground colour in the low four bits,
    /// background in the high four. Colours are the sixteen ANSI ones.
    pub colors: Bytes,
    /// Where the cursor is, if it is shown.
    pub cursor: Option<(u16, u16)>,
    pub power: MachinePower,
    /// The name its owner gave the machine; may be empty.
    pub label: String,
    /// What the machine is: `"computer"` or `"turtle"`.
    pub kind: String,
}

/// A mod's manifest, as shown to players.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct ModInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// Names of the permissions the mod was granted.
    pub permissions: Vec<String>,
}

/// Lifecycle of a mod, as reported to clients.
#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum ModStatus {
    /// Running, freshly loaded or reloaded.
    Loaded(ModInfo),
    Unloaded,
    /// The mod trapped and was restarted with fresh state.
    Restarted {
        reason: String,
    },
    /// The mod failed to load, or crashed too often to keep restarting.
    Failed {
        reason: String,
    },
}

/// One drawable entity. Clients interpolate between snapshots by `id`.
#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
pub struct EntityState {
    pub id: u64,
    pub pos: Vec3,
    pub scale: f32,
    pub block: BlockId,
}

/// The block a player is looking at.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Target {
    pub pos: BlockPos,
    pub block: BlockId,
}

#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub struct SimStats {
    pub chunks_loaded: u32,
    pub chunks_pending: u32,
    pub entities: u32,
    pub mods: u32,
    pub machines: u32,
    /// Wall-clock cost of the last tick, in microseconds (0 if unknown).
    pub tick_micros: u32,
    /// The same for each of the tick's [`STEPS`].
    pub step_micros: [u32; STEPS.len()],
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Snapshot {
    pub tick: u64,
    pub entities: Vec<EntityState>,
    pub target: Option<Target>,
    pub stats: SimStats,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub enum SimToClient {
    Welcome {
        protocol: u32,
        player: u32,
        /// Where the player stands and which way they face: the world's
        /// spawn point, or where they were when they left.
        spawn: Vec3,
        dir: Vec3,
        tick_millis: u32,
    },
    /// The client speaks another version of the protocol than this one, and
    /// will be told nothing else. In a browser this means the page and the
    /// simulation come from different builds: reloading fixes it.
    Refused {
        protocol: u32,
    },
    /// The complete block table, indexed by [`BlockId`]. Sent when it changes.
    Registry {
        blocks: Vec<BlockDef>,
    },
    /// Geometry of one chunk, replacing any earlier mesh for it. See
    /// `rve_voxel::mesh` for the vertex layout. An empty mesh removes it.
    ChunkMesh {
        pos: [i32; 3],
        vertices: Bytes,
    },
    ChunkUnload {
        pos: [i32; 3],
    },
    Snapshot(Snapshot),
    Log {
        source: String,
        level: LogLevel,
        text: String,
    },
    Announce {
        source: String,
        text: String,
    },
    /// `id` is `"?"` when a module could not be loaded far enough to learn
    /// who it is.
    ModStatus {
        id: String,
        status: ModStatus,
    },
    /// The screen of a machine whose terminal the player has open. Sent
    /// when the terminal is opened and whenever the screen changes.
    Terminal {
        machine: u64,
        screen: Screen,
    },
    /// The terminal was closed: the player asked, or the machine is gone.
    TerminalClosed {
        machine: u64,
    },
}
