use bevy_ecs::message::Messages;
use rustc_hash::FxHashMap;
use rve_actor::{Actor, Addr, Context};
use rve_protocol::{
    LogLevel,
    client::{ClientToSim, SimToClient},
    manifest::{Manifest, Permissions},
};
use rve_voxel::worldgen::Generator;
use serde::{Deserialize, Serialize};

use crate::{
    ModRuntime,
    app::App,
    base::{self, Blocks, ClientId, ClientLeft, Clock, FromClient, Outbox, Stats},
    bodies, devices, loose,
    machines::{self, Geology},
    mods::{self, grant_declared},
    players::{self, SpawnPoint},
    store::{self, AUTOSAVE_TICKS, Archive, Loaded, StoreMsg, StoreReply},
    terrain::{self, Terrain},
    workers::{Done, Job, LocalWorker},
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
    /// Write what has changed to the store with the next tick, rather than
    /// when the next save is due. For embedders that know the session is
    /// about to end.
    Save,
    /// A [`Job`] is finished.
    Done(Done),
    /// Something the store said.
    Store(StoreReply),
}

#[derive(Clone, Copy)]
pub struct SimConfig {
    /// Shapes the terrain of a new world. A world read from a store keeps
    /// the seed it was made with.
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

/// The record `world`: what is true of the world as a whole.
#[derive(Serialize, Deserialize)]
struct WorldRecord {
    seed: u32,
    tick: u64,
}

const WORLD_KEY: &str = "world";
const WORLD_VERSION: u8 = 1;

/// How far the simulation has got with reading its world from the store.
enum Boot {
    /// Waiting for the list of records.
    Listing,
    /// Waiting for this many records.
    Reading(usize),
    Running,
}

/// The simulation actor. See the [crate documentation](crate).
pub struct Sim {
    app: App,
    seed: u32,
    clients: FxHashMap<ClientId, Addr<SimToClient>>,
    /// Where terrain is generated and meshed. `None` until the simulation
    /// starts, when it spawns a [`LocalWorker`] for itself.
    jobs: Option<Addr<Job>>,
    store: Option<Addr<StoreMsg>>,
    boot: Boot,
    save_asked: bool,
    now_millis: Option<Box<dyn Fn() -> f64>>,
}

impl Sim {
    pub fn new(config: SimConfig, runtime: Box<dyn ModRuntime>) -> Self {
        let generator = Generator::new(config.seed);
        let mut app = App::new();
        // The order matters where two subsystems add systems to the same
        // step: see `App::add_systems`.
        base::install(&mut app);
        store::install(&mut app);
        terrain::install(&mut app);
        players::install(&mut app, generator.spawn_point());
        bodies::install(&mut app);
        loose::install(&mut app);
        devices::install(&mut app);
        machines::install(&mut app, generator);
        mods::install(&mut app, runtime, config.mod_policy);
        Self {
            app,
            seed: config.seed,
            clients: FxHashMap::default(),
            jobs: None,
            store: None,
            boot: Boot::Running,
            save_asked: false,
            now_millis: None,
        }
    }

    /// Supplies a monotonic clock, in milliseconds, used only to report how
    /// long ticks take. (`std::time` is not available in the browser.)
    pub fn with_clock(mut self, now_millis: impl Fn() -> f64 + 'static) -> Self {
        self.now_millis = Some(Box::new(now_millis));
        self
    }

    /// Has terrain generated and meshed by whatever is behind `jobs`,
    /// which sends its results to this actor as [`SimMsg::Done`], instead
    /// of in the simulation's own isolate. `workers` is how many jobs can
    /// run at once there; the simulation keeps that many busy without
    /// queueing work that may be stale by the time it is done.
    pub fn with_jobs(mut self, jobs: Addr<Job>, workers: usize) -> Self {
        self.jobs = Some(jobs);
        self.app.world.resource_mut::<Terrain>().set_workers(workers);
        self
    }

    /// Keeps the world in `store`, which sends its answers to this actor as
    /// [`SimMsg::Store`]. The simulation reads the world from it before its
    /// first tick and saves to it every few seconds. See [`crate::store`].
    pub fn with_store(mut self, store: Addr<StoreMsg>) -> Self {
        self.store = Some(store);
        self.boot = Boot::Listing;
        self.app.world.resource_mut::<Archive>().enable();
        self
    }

    fn tick(&mut self) {
        let world = &mut self.app.world;
        let tick = {
            let mut clock = world.resource_mut::<Clock>();
            clock.tick += 1;
            clock.tick
        };
        let due = std::mem::take(&mut self.save_asked) || tick.is_multiple_of(AUTOSAVE_TICKS);
        let mut archive = world.resource_mut::<Archive>();
        archive.set_due(due);
        if archive.due() {
            archive.put(WORLD_KEY.into(), WORLD_VERSION, &WorldRecord { seed: self.seed, tick });
        }

        let step_micros = self.app.tick(self.now_millis.as_deref());
        self.flush();
        let mut stats = self.app.world.resource_mut::<Stats>();
        stats.tick_micros = step_micros.iter().sum();
        stats.step_micros = step_micros;
    }

    /// Delivers what the ECS queued for the outside world.
    fn flush(&mut self) {
        let world = &mut self.app.world;
        let outbox = std::mem::take(&mut *world.resource_mut::<Outbox>());
        if let Some(jobs) = &self.jobs {
            for job in outbox.jobs {
                jobs.send(job);
            }
        }
        if let Some(store) = &self.store {
            let (records, requests) = world.resource_mut::<Archive>().drain();
            // Writes go first: a record written and asked for again in the
            // same tick must be read as written.
            if !records.is_empty() {
                store.send(StoreMsg::Write { records });
            }
            for key in requests {
                store.send(StoreMsg::Load { key });
            }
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

    fn on_store(&mut self, reply: StoreReply) {
        let world = &mut self.app.world;
        match (reply, &mut self.boot) {
            (StoreReply::Keys(keys), Boot::Listing) => {
                let wanted = world.resource_mut::<Archive>().sort_keys(keys);
                self.boot = Boot::Reading(wanted.len());
                if let Some(store) = &self.store {
                    for key in wanted {
                        store.send(StoreMsg::Load { key });
                    }
                }
                self.maybe_start();
            }
            (StoreReply::Loaded { key, value }, Boot::Reading(waiting)) => {
                *waiting -= 1;
                if let Some(value) = value {
                    world.resource_mut::<Archive>().restore(key, value);
                }
                self.maybe_start();
            }
            (StoreReply::Loaded { key, value }, Boot::Running) => {
                world.resource_mut::<Messages<Loaded>>().write(Loaded { key, value });
            }
            (StoreReply::Failed { reason }, _) => {
                self.broadcast(SimToClient::Log {
                    source: "store".into(),
                    level: LogLevel::Error,
                    text: format!("the world could not be saved or read: {reason}"),
                });
                // A world that cannot be read starts afresh rather than not
                // at all.
                if !matches!(self.boot, Boot::Running) {
                    self.boot = Boot::Reading(0);
                    self.maybe_start();
                }
            }
            _ => {}
        }
    }

    /// Starts ticking once everything read at start has arrived.
    fn maybe_start(&mut self) {
        if !matches!(self.boot, Boot::Reading(0)) {
            return;
        }
        self.boot = Boot::Running;
        let world = &mut self.app.world;
        let saved: Option<WorldRecord> = world.resource_mut::<Archive>().take(WORLD_KEY, WORLD_VERSION);
        if let Some(saved) = saved {
            world.resource_mut::<Clock>().tick = saved.tick;
            if saved.seed != self.seed {
                // The saved world is the world: it keeps its own terrain.
                self.seed = saved.seed;
                let generator = Generator::new(saved.seed);
                world.insert_resource(Geology(generator));
                world.insert_resource(SpawnPoint(generator.spawn_point()));
            }
        }
        self.brief_workers();
    }

    /// Tells the workers which world this is.
    fn brief_workers(&self) {
        if let Some(jobs) = &self.jobs {
            jobs.send(Job::World { seed: self.seed });
            jobs.send(Job::Blocks(self.app.world.resource::<Blocks>().registry.defs().to_vec()));
        }
    }
}

impl Actor for Sim {
    type Msg = SimMsg;

    fn started(&mut self, cx: &mut Context<'_, SimMsg>) {
        if self.jobs.is_none() {
            self.jobs = Some(cx.spawn(LocalWorker::new(cx.me().contramap(SimMsg::Done))));
        }
        match &self.store {
            // The world is read first; see `maybe_start`.
            Some(store) => store.send(StoreMsg::List),
            None => self.brief_workers(),
        }
    }

    fn handle(&mut self, msg: SimMsg, _cx: &mut Context<'_, SimMsg>) {
        let world = &mut self.app.world;
        match msg {
            // Until the world has been read there is nothing to advance.
            // What clients send in the meantime waits for the first tick.
            SimMsg::Tick => {
                if matches!(self.boot, Boot::Running) {
                    self.tick();
                }
            }
            SimMsg::Save => self.save_asked = true,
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
            SimMsg::Done(Done::Generated { pos, chunk }) => world.resource_mut::<Terrain>().generated(pos, chunk),
            // Geometry is forwarded as soon as it is ready rather than on
            // the next tick: it is presentation, not game state.
            SimMsg::Done(Done::Meshed { pos, revision, vertices }) => {
                if let Some(msg) = world.resource_mut::<Terrain>().meshed(pos, revision, vertices) {
                    self.broadcast(msg);
                }
            }
            SimMsg::Store(reply) => self.on_store(reply),
        }
    }
}
