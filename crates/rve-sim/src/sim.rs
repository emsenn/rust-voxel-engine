use bevy_ecs::prelude::*;
use rustc_hash::FxHashMap;
use rve_actor::{Actor, Addr, Context};
use rve_protocol::{
    calendar::START_TICK,
    client::{ClientToSim, SimToClient},
    manifest::{Manifest, Permissions},
};
use rve_voxel::{BlockRegistry, Chunk, ChunkPos, mesh::MeshPalette, worldgen::Generator};

use crate::{
    ModRuntime,
    devices::DeviceBus,
    ecs::{
        self, BlockChanged, BlockUsed, Blocks, ChunkMeta, Clock, EntityExpired, Inbox, Input, ModCommands, ModEvents,
        ModRequests, Outbox, SpawnPoint, Stats, Terrain, Unsettled,
    },
    machines::{Geology, Machines},
    mods::{ModHost, grant_declared},
    workers::{Mesher, MesherMsg, WorldGen, WorldGenMsg},
};

#[cfg(test)]
mod tests;

/// Identifies a connected client, and the player it controls.
pub type ClientId = u32;

pub enum SimMsg {
    /// A client is reachable at `addr`. It should introduce itself with
    /// [`ClientToSim::Hello`].
    Connect {
        client: ClientId,
        addr: Addr<SimToClient>,
    },
    Disconnect {
        client: ClientId,
    },
    FromClient {
        client: ClientId,
        msg: ClientToSim,
    },
    /// Advance the world by one step. The embedder sends this on a timer.
    Tick,
    /// Result of a [`WorldGenMsg::Generate`] job.
    Generated {
        pos: ChunkPos,
        chunk: Chunk,
    },
    /// Result of a [`MesherMsg::Mesh`] job.
    Meshed {
        pos: ChunkPos,
        revision: u32,
        vertices: Vec<u8>,
    },
}

#[derive(Clone, Copy)]
pub struct SimConfig {
    pub seed: u32,
    /// Decides which of the permissions a mod asks for it gets. The default
    /// grants what the manifest declares.
    pub mod_policy: fn(&Manifest) -> Permissions,
}

impl Default for SimConfig {
    fn default() -> Self {
        Self { seed: 0x5eed, mod_policy: grant_declared }
    }
}

/// The simulation actor. See the [crate documentation](crate).
pub struct Sim {
    world: World,
    input: Schedule,
    simulate: Schedule,
    mods: ModHost,
    generator: Generator,
    clients: FxHashMap<ClientId, Addr<SimToClient>>,
    worldgen: Addr<WorldGenMsg>,
    mesher: Addr<MesherMsg>,
    now_millis: Option<Box<dyn Fn() -> f64>>,
}

impl Sim {
    pub fn new(config: SimConfig, runtime: Box<dyn ModRuntime>) -> Self {
        let generator = Generator::new(config.seed);
        let mut world = World::new();
        world.insert_resource(Blocks { registry: BlockRegistry::new(), dirty: false, redefined: false });
        world.insert_resource(SpawnPoint(generator.spawn_point()));
        world.init_resource::<Clock>();
        world.init_resource::<Terrain>();
        world.init_resource::<Inbox>();
        world.init_resource::<Outbox>();
        world.init_resource::<ModRequests>();
        world.init_resource::<ModCommands>();
        world.init_resource::<ModEvents>();
        world.init_resource::<Stats>();
        world.init_resource::<DeviceBus>();
        world.init_resource::<Unsettled>();
        world.init_resource::<Machines>();
        world.insert_resource(Geology(generator));
        world.resource_mut::<Clock>().tick = START_TICK;
        world.init_resource::<Messages<BlockUsed>>();
        world.init_resource::<Messages<BlockChanged>>();
        world.init_resource::<Messages<EntityExpired>>();
        Self {
            world,
            input: ecs::input_schedule(),
            simulate: ecs::simulate_schedule(),
            mods: ModHost::new(runtime, config.mod_policy),
            generator,
            clients: FxHashMap::default(),
            worldgen: Addr::null(),
            mesher: Addr::null(),
            now_millis: None,
        }
    }

    /// Supplies a monotonic clock, in milliseconds, used only to report how
    /// long ticks take. (`std::time` is not available in the browser.)
    pub fn with_clock(mut self, now_millis: impl Fn() -> f64 + 'static) -> Self {
        self.now_millis = Some(Box::new(now_millis));
        self
    }

    fn tick(&mut self) {
        let started = self.now_millis.as_ref().map(|now| now());
        self.world.resource_mut::<Clock>().tick += 1;
        // Messages written during a tick stay readable until the end of the
        // next one, which is as long as any reader waits.
        self.world.resource_mut::<Messages<BlockChanged>>().update();
        self.world.resource_mut::<Messages<BlockUsed>>().update();
        self.world.resource_mut::<Messages<EntityExpired>>().update();

        self.input.run(&mut self.world);
        self.mods.run(&mut self.world);
        self.simulate.run(&mut self.world);
        self.flush();

        if let (Some(started), Some(now)) = (started, self.now_millis.as_ref()) {
            self.world.resource_mut::<Stats>().tick_micros = ((now() - started) * 1000.0) as u32;
        }
    }

    /// Delivers what the ECS queued for the outside world.
    fn flush(&mut self) {
        let outbox = std::mem::take(&mut *self.world.resource_mut::<Outbox>());
        if let Some(defs) = outbox.registry {
            self.mesher.send(MesherMsg::Registry(defs));
        }
        for pos in outbox.generate {
            self.worldgen.send(WorldGenMsg::Generate { pos });
        }
        for (pos, revision, chunk) in outbox.mesh {
            self.mesher.send(MesherMsg::Mesh { pos, revision, chunk });
        }
        for (client, msg) in outbox.clients {
            match client {
                Some(client) => {
                    if let Some(addr) = self.clients.get(&client) {
                        addr.send(msg);
                    }
                }
                None => self.broadcast(msg),
            }
        }
    }

    fn broadcast(&self, msg: SimToClient) {
        let mut clients = self.clients.values();
        // Meshes are large: avoid the copy for one (usually the only) client.
        let Some(first) = clients.next() else { return };
        for addr in clients {
            addr.send(msg.clone());
        }
        first.send(msg);
    }
}

impl Actor for Sim {
    type Msg = SimMsg;

    fn started(&mut self, cx: &mut Context<'_, SimMsg>) {
        let registry = &self.world.resource::<Blocks>().registry;
        self.mesher = cx.spawn(Mesher { palette: MeshPalette::new(registry.defs()), reply: cx.me() });
        self.worldgen = cx.spawn(WorldGen { generator: self.generator, reply: cx.me() });
    }

    fn handle(&mut self, msg: SimMsg, _cx: &mut Context<'_, SimMsg>) {
        match msg {
            SimMsg::Tick => self.tick(),
            SimMsg::Connect { client, addr } => {
                self.clients.insert(client, addr);
            }
            SimMsg::Disconnect { client } => {
                self.clients.remove(&client);
                self.world.resource_mut::<Inbox>().0.push(Input::Left(client));
            }
            // Client input waits for the next tick, so that everything a
            // tick sees happened "between ticks".
            SimMsg::FromClient { client, msg } => {
                self.world.resource_mut::<Inbox>().0.push(Input::Message(client, msg));
            }
            SimMsg::Generated { pos, chunk } => {
                let mut terrain = self.world.resource_mut::<Terrain>();
                terrain.generating.remove(&pos);
                // A chunk kept because it was edited wins over a fresh copy.
                if !terrain.voxels.contains(pos) {
                    terrain.voxels.insert(pos, chunk);
                    terrain.meta.insert(pos, ChunkMeta::default());
                }
            }
            // Geometry is forwarded as soon as it is ready rather than on
            // the next tick: it is presentation, not game state.
            SimMsg::Meshed { pos, revision, vertices } => {
                let mut terrain = self.world.resource_mut::<Terrain>();
                terrain.meshing = terrain.meshing.saturating_sub(1);
                let Some(meta) = terrain.meta.get_mut(&pos) else { return };
                meta.meshing = false;
                // Dropped from view while the job ran, or already outdated
                // by a newer job: not worth sending.
                if meta.meshed != Some(revision) {
                    return;
                }
                let show = !vertices.is_empty();
                if show || meta.shown {
                    meta.shown = show;
                    self.broadcast(SimToClient::ChunkMesh {
                        pos: pos.to_array(),
                        vertices: rve_protocol::Bytes(vertices),
                    });
                }
            }
        }
    }
}
