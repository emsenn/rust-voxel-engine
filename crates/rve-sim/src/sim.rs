use rustc_hash::FxHashMap;
use rve_actor::{Actor, Addr, Context};
use rve_protocol::{
    client::{ClientToSim, SimToClient},
    manifest::{Manifest, Permissions},
};
use rve_voxel::{Chunk, ChunkPos, mesh::MeshPalette, worldgen::Generator};

use crate::{
    ModRuntime,
    app::App,
    base::{self, Blocks, ClientId, ClientLeft, FromClient, Outbox, Stats},
    bodies, devices, loose, machines,
    mods::{self, grant_declared},
    players,
    terrain::{self, Terrain},
    workers::{Mesher, MesherMsg, WorldGen, WorldGenMsg},
};

#[cfg(test)]
mod tests;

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
    app: App,
    generator: Generator,
    clients: FxHashMap<ClientId, Addr<SimToClient>>,
    worldgen: Addr<WorldGenMsg>,
    mesher: Addr<MesherMsg>,
    now_millis: Option<Box<dyn Fn() -> f64>>,
}

impl Sim {
    pub fn new(config: SimConfig, runtime: Box<dyn ModRuntime>) -> Self {
        let generator = Generator::new(config.seed);
        let mut app = App::new();
        // The order matters where two subsystems add systems to the same
        // step: see `App::add_systems`.
        base::install(&mut app);
        terrain::install(&mut app);
        players::install(&mut app, generator.spawn_point());
        bodies::install(&mut app);
        loose::install(&mut app);
        devices::install(&mut app);
        machines::install(&mut app, generator);
        mods::install(&mut app, runtime, config.mod_policy);
        Self {
            app,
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
        self.app.world.resource_mut::<base::Clock>().tick += 1;
        let step_micros = self.app.tick(self.now_millis.as_deref());
        self.flush();
        let mut stats = self.app.world.resource_mut::<Stats>();
        stats.tick_micros = step_micros.iter().sum();
        stats.step_micros = step_micros;
    }

    /// Delivers what the ECS queued for the outside world.
    fn flush(&mut self) {
        let outbox = std::mem::take(&mut *self.app.world.resource_mut::<Outbox>());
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
        let registry = &self.app.world.resource::<Blocks>().registry;
        self.mesher = cx.spawn(Mesher { palette: MeshPalette::new(registry.defs()), reply: cx.me() });
        self.worldgen = cx.spawn(WorldGen { generator: self.generator, reply: cx.me() });
    }

    fn handle(&mut self, msg: SimMsg, _cx: &mut Context<'_, SimMsg>) {
        let world = &mut self.app.world;
        match msg {
            SimMsg::Tick => self.tick(),
            SimMsg::Connect { client, addr } => {
                self.clients.insert(client, addr);
            }
            SimMsg::Disconnect { client } => {
                self.clients.remove(&client);
                world.write_message(ClientLeft(client));
            }
            // Client input waits for the next tick, so that everything a
            // tick sees happened "between ticks".
            SimMsg::FromClient { client, msg } => {
                world.write_message(FromClient { client, msg });
            }
            SimMsg::Generated { pos, chunk } => world.resource_mut::<Terrain>().generated(pos, chunk),
            // Geometry is forwarded as soon as it is ready rather than on
            // the next tick: it is presentation, not game state.
            SimMsg::Meshed { pos, revision, vertices } => {
                if let Some(msg) = world.resource_mut::<Terrain>().meshed(pos, revision, vertices) {
                    self.broadcast(msg);
                }
            }
        }
    }
}
