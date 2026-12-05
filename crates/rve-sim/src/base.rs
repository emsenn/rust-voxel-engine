//! What every subsystem shares: the clock, the block table, the messages
//! that come in from clients and go out to them, and the events systems
//! use to tell each other what happened.

use bevy_ecs::prelude::*;
use rve_protocol::{
    BlockDef, BlockId, BlockPos, Vec3,
    calendar::START_TICK,
    client::{ClientToSim, STEPS, SimToClient},
};
use rve_voxel::{BlockRegistry, ChunkPos, PaddedChunk};

use crate::app::App;

/// Identifies a connected client, and the player it controls.
pub type ClientId = u32;

/// Identifies one loaded instance of a mod.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ModId(pub u32);

/// Where an entity is. Players and physical bodies both have one.
#[derive(Component)]
pub struct Position(pub Vec3);

/// The only time the simulation knows.
#[derive(Resource)]
pub struct Clock {
    pub tick: u64,
}

#[derive(Resource)]
pub struct Blocks {
    pub registry: BlockRegistry,
    /// The table changed since it was last published.
    pub dirty: bool,
    /// An existing definition changed, so existing meshes are stale.
    pub redefined: bool,
}

/// Something a client sent. Each subsystem reads the kinds it handles.
#[derive(Message)]
pub struct FromClient {
    pub client: ClientId,
    pub msg: ClientToSim,
}

/// A client is gone.
#[derive(Message, Clone, Copy)]
pub struct ClientLeft(pub ClientId);

/// Everything the tick wants sent. The actor shell delivers it afterwards,
/// so no system ever performs I/O.
#[derive(Resource, Default)]
pub struct Outbox {
    /// `None` addresses every client.
    pub clients: Vec<(Option<ClientId>, SimToClient)>,
    pub generate: Vec<ChunkPos>,
    pub mesh: Vec<(ChunkPos, u32, PaddedChunk)>,
    pub registry: Option<Vec<BlockDef>>,
}

impl Outbox {
    pub fn broadcast(&mut self, msg: SimToClient) {
        self.clients.push((None, msg));
    }

    pub fn send(&mut self, client: ClientId, msg: SimToClient) {
        self.clients.push((Some(client), msg));
    }
}

/// Counters each subsystem keeps up to date, reported to clients.
#[derive(Resource, Default)]
pub struct Stats {
    pub entities: u32,
    pub mods: u32,
    pub machines: u32,
    /// Cost of the last tick and of each of its steps, in microseconds.
    pub tick_micros: u32,
    pub step_micros: [u32; STEPS.len()],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChangeCause {
    Player(u32),
    Mod(ModId),
    /// The machine with this id.
    Machine(u64),
    /// The world's own rules, such as gravity.
    Engine,
}

/// A block was replaced. Whoever changes the world says so with this, and
/// whoever cares listens: nobody needs to know who the other is.
#[derive(Message, Clone, Copy)]
pub struct BlockChanged {
    pub pos: BlockPos,
    pub old: BlockId,
    pub new: BlockId,
    pub cause: ChangeCause,
}

/// A player used an interactive block.
#[derive(Message, Clone, Copy)]
pub struct BlockUsed {
    pub player: u32,
    pub pos: BlockPos,
    pub block: BlockId,
}

#[derive(Message, Clone, Copy)]
pub struct PlayerJoined(pub ClientId);

#[derive(Message, Clone, Copy)]
pub struct PlayerLeft(pub ClientId);

pub fn install(app: &mut App) {
    app.world.insert_resource(Clock { tick: START_TICK });
    app.world.insert_resource(Blocks { registry: BlockRegistry::new(), dirty: false, redefined: false });
    app.world.init_resource::<Outbox>();
    app.world.init_resource::<Stats>();
    app.add_message::<FromClient>()
        .add_message::<ClientLeft>()
        .add_message::<BlockChanged>()
        .add_message::<BlockUsed>()
        .add_message::<PlayerJoined>()
        .add_message::<PlayerLeft>();
}
