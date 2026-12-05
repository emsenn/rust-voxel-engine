//! Shared by the black-box tests: a client's view of a simulation, and mods
//! written directly in Rust against the host traits.

#![allow(dead_code)]

use std::{cell::RefCell, rc::Rc};

use rve_actor::{Addr, System};
use rve_protocol::{
    BlockId, BlockPos, Bytes, LogLevel,
    calendar::START_TICK,
    client::{ClientToSim, ModStatus, PROTOCOL_VERSION, SimToClient, Snapshot, Target},
    decode, encode,
    modabi::{ModCall, ModCommand, ModEvent, ModReply},
};
use rve_sim::{ModError, ModHostApi, ModInstance, ModRuntime, Sim, SimConfig, SimMsg, manifest};

pub struct Harness {
    system: System,
    sim: Addr<SimMsg>,
    seen: Rc<RefCell<Vec<SimToClient>>>,
}

impl Harness {
    pub fn new(runtime: impl ModRuntime + 'static) -> Self {
        Self::with_config(SimConfig::default(), runtime)
    }

    pub fn with_config(config: SimConfig, runtime: impl ModRuntime + 'static) -> Self {
        let system = System::new();
        let sim = system.spawn(Sim::new(config, Box::new(runtime)));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        sim.send(SimMsg::Connect { client: 1, addr: Addr::from_fn(move |msg| sink.borrow_mut().push(msg)) });
        let harness = Self { system, sim, seen };
        harness.send(ClientToSim::Hello { protocol: PROTOCOL_VERSION, view_radius: 2 });
        harness
    }

    pub fn send(&self, msg: ClientToSim) {
        self.sim.send(SimMsg::FromClient { client: 1, msg });
    }

    /// Loads a native mod: a module that is nothing but this manifest.
    pub fn load(&self, id: &str, permissions: &str) {
        self.send(ClientToSim::LoadMod { wasm: module(id, permissions) });
    }

    /// Runs `n` ticks and returns everything the client received.
    pub fn ticks(&mut self, n: usize) -> Vec<SimToClient> {
        for _ in 0..n {
            self.sim.send(SimMsg::Tick);
            self.system.run_until_idle();
        }
        std::mem::take(&mut *self.seen.borrow_mut())
    }

    /// Ticks until terrain around the player has been generated and meshed.
    pub fn settle(&mut self) -> Vec<SimToClient> {
        let mut all = Vec::new();
        for _ in 0..200 {
            all.extend(self.ticks(1));
            if all
                .iter()
                .rev()
                .find_map(snapshot)
                .is_some_and(|s| s.stats.chunks_pending == 0 && s.tick > START_TICK + 2)
            {
                return all;
            }
        }
        panic!("terrain never settled");
    }

    /// Points the player straight down from the spawn point and lowers them
    /// until something is in reach. Returns the eye position and what they
    /// are looking at.
    pub fn look_down(&mut self, spawn: [f32; 3]) -> ([f32; 3], Target) {
        let mut eye = spawn;
        loop {
            self.send(ClientToSim::Pose { pos: eye, dir: DOWN });
            if let Some(target) = last_snapshot(&self.ticks(1)).target {
                return (eye, target);
            }
            eye[1] -= 4.0;
            assert!(eye[1] > -64.0, "no ground below the spawn point");
        }
    }
}

pub const DOWN: [f32; 3] = [0.0, -1.0, 0.0];

/// A module consisting of a manifest only, for native mods.
pub fn module(id: &str, permissions: &str) -> Bytes {
    let text = format!("id = {id}\nversion = 1.0\napi = 2\npermissions = {permissions}\n");
    Bytes(manifest::module_with_manifest(&text))
}

pub fn snapshot(msg: &SimToClient) -> Option<&Snapshot> {
    match msg {
        SimToClient::Snapshot(snapshot) => Some(snapshot),
        _ => None,
    }
}

pub fn last_snapshot(msgs: &[SimToClient]) -> &Snapshot {
    msgs.iter().rev().find_map(snapshot).expect("a snapshot every tick")
}

pub fn spawn_point(msgs: &[SimToClient]) -> [f32; 3] {
    msgs.iter()
        .find_map(|m| match m {
            SimToClient::Welcome { spawn, .. } => Some(*spawn),
            _ => None,
        })
        .expect("welcome")
}

pub fn statuses(msgs: &[SimToClient]) -> Vec<(&str, &ModStatus)> {
    msgs.iter()
        .filter_map(|m| match m {
            SimToClient::ModStatus { id, status } => Some((id.as_str(), status)),
            _ => None,
        })
        .collect()
}

pub fn announcements(msgs: &[SimToClient]) -> Vec<&str> {
    msgs.iter()
        .filter_map(|m| match m {
            SimToClient::Announce { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

/// Error lines logged on behalf of a mod.
pub fn errors<'a>(msgs: &'a [SimToClient], id: &str) -> Vec<&'a str> {
    msgs.iter()
        .filter_map(|m| match m {
            SimToClient::Log { source, level: LogLevel::Error, text } if source == id => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

pub fn block_named(msgs: &[SimToClient], name: &str) -> Option<BlockId> {
    msgs.iter().rev().find_map(|m| match m {
        SimToClient::Registry { blocks } => {
            blocks.iter().position(|b| b.name == name).map(|index| BlockId(index as u16))
        }
        _ => None,
    })
}

/// The host, with the encoding taken care of.
pub struct Api<'a>(pub &'a mut dyn ModHostApi);

impl Api<'_> {
    pub fn send(&mut self, command: ModCommand) {
        self.0.send(&encode(&command));
    }

    pub fn call(&mut self, call: ModCall) -> ModReply {
        decode(&self.0.call(&encode(&call))).unwrap()
    }

    /// The air block just above the ground in the first player's column,
    /// once the terrain there has loaded.
    pub fn spot_above_ground(&mut self) -> Option<BlockPos> {
        let ModReply::Players(players) = self.call(ModCall::Players) else { panic!("needs `players`") };
        let here = BlockPos::containing(players.first()?.pos);
        let ModReply::Height(ground) = self.call(ModCall::SurfaceHeight { x: here.x, z: here.z }) else { panic!() };
        Some(BlockPos::new(here.x, ground? + 1, here.z))
    }
}

/// A native mod is a closure over its state.
pub type Handler = Box<dyn FnMut(&ModEvent, &mut Api<'_>) -> Result<(), ModError>>;

struct Native(Handler);

impl ModInstance for Native {
    fn deliver(&mut self, event: &[u8], host: &mut dyn ModHostApi) -> Result<(), ModError> {
        (self.0)(&decode(event).unwrap(), &mut Api(host))
    }
}

/// Runs native mods. Each is made by a factory, chosen by the id in the
/// manifest of the "module" being loaded, and called again for every
/// restart.
#[derive(Default)]
pub struct Natives(Vec<(&'static str, Box<dyn FnMut() -> Handler>)>);

impl Natives {
    pub fn with(mut self, id: &'static str, factory: impl FnMut() -> Handler + 'static) -> Self {
        self.0.push((id, Box::new(factory)));
        self
    }
}

impl ModRuntime for Natives {
    fn instantiate(&mut self, wasm: &[u8]) -> Result<Box<dyn ModInstance>, ModError> {
        let id = manifest::read(wasm).map_err(ModError)?.id;
        let (_, factory) = self.0.iter_mut().find(|(known, _)| *known == id).expect("a factory for the mod");
        Ok(Box::new(Native(factory())))
    }
}
