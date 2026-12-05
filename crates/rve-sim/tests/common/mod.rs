//! Shared by the black-box tests: a client's view of a simulation, and mods
//! written directly in Rust against the host traits.

#![allow(dead_code)]

use std::{cell::RefCell, rc::Rc};

use rve_actor::{Addr, Spawner, System};
use rve_protocol::{
    BlockId, BlockPos, Bytes, LogLevel,
    calendar::START_TICK,
    client::{Action, ClientToSim, MachineInput, ModStatus, PROTOCOL_VERSION, Screen, SimToClient, Snapshot, Target},
    decode, encode,
    modabi::{ModCall, ModCommand, ModEvent, ModReply},
};
use rve_sim::{
    ModError, ModHostApi, ModInstance, ModRuntime, Sim, SimConfig, SimMsg, manifest,
    store::{MemoryStore, Shelf, StoreMsg, StoreReply},
};

type StoreFactory = Box<dyn FnOnce(&Spawner, Addr<StoreReply>) -> Addr<StoreMsg>>;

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
        Self::build(config, runtime, None)
    }

    /// A simulation whose world is kept on `shelf`: it starts as whoever
    /// used the shelf before left it.
    pub fn on(shelf: &Shelf, runtime: impl ModRuntime + 'static) -> Self {
        let shelf = shelf.clone();
        let store: StoreFactory = Box::new(move |spawner, reply| spawner.spawn(MemoryStore { shelf, reply }));
        Self::build(SimConfig::default(), runtime, Some(store))
    }

    /// A simulation whose store fails every write.
    pub fn on_broken_store(runtime: impl ModRuntime + 'static) -> Self {
        let store: StoreFactory = Box::new(|spawner, reply| spawner.spawn(BrokenStore { reply }));
        Self::build(SimConfig::default(), runtime, Some(store))
    }

    fn build(config: SimConfig, runtime: impl ModRuntime + 'static, store: Option<StoreFactory>) -> Self {
        let system = System::new();
        let spawner = system.spawner();
        let sim = system.spawn_with(|me: Addr<SimMsg>| {
            let sim = Sim::new(config, Box::new(runtime));
            match store {
                Some(store) => sim.with_store(store(&spawner, me.contramap(SimMsg::Store))),
                None => sim,
            }
        });
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        sim.send(SimMsg::Connect { client: 1, addr: Addr::from_fn(move |msg| sink.borrow_mut().push(msg)) });
        let harness = Self { system, sim, seen };
        harness.send(ClientToSim::Hello { protocol: PROTOCOL_VERSION, view_radius: 2 });
        harness
    }

    pub fn send(&self, msg: ClientToSim) {
        self.send_as(1, msg);
    }

    pub fn send_as(&self, client: u32, msg: ClientToSim) {
        self.sim.send(SimMsg::FromClient { client, msg });
    }

    /// Connects another client, which has yet to say hello. Returns what
    /// it is sent.
    pub fn connect(&self, client: u32) -> Rc<RefCell<Vec<SimToClient>>> {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        self.sim.send(SimMsg::Connect { client, addr: Addr::from_fn(move |msg| sink.borrow_mut().push(msg)) });
        seen
    }

    /// Loads a native mod: a module that is nothing but this manifest.
    pub fn load(&self, id: &str, permissions: &str) {
        self.send(ClientToSim::LoadMod { wasm: module(id, permissions) });
    }

    /// Has the world saved, as it is every few seconds anyway.
    pub fn save(&mut self) -> Vec<SimToClient> {
        self.sim.send(SimMsg::Save);
        self.ticks(1)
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

/// A store that can list nothing and write nothing.
pub struct BrokenStore {
    reply: Addr<StoreReply>,
}

impl rve_actor::Actor for BrokenStore {
    type Msg = StoreMsg;

    fn handle(&mut self, msg: StoreMsg, _cx: &mut rve_actor::Context<'_, StoreMsg>) {
        match msg {
            StoreMsg::List => self.reply.send(StoreReply::Keys(Vec::new())),
            StoreMsg::Load { key } => self.reply.send(StoreReply::Loaded { key, value: None }),
            StoreMsg::Write { .. } => self.reply.send(StoreReply::Failed { reason: "the disk is full".into() }),
        }
    }
}

/// A player standing over a spot of ground.
pub struct Player {
    pub harness: Harness,
    pub eye: [f32; 3],
    /// The top of the ground below the player.
    pub ground: BlockPos,
}

impl Player {
    pub fn new(runtime: impl ModRuntime + 'static) -> Player {
        Player::of(Harness::new(runtime))
    }

    /// The player of a harness that has just started.
    pub fn of(mut harness: Harness) -> Player {
        let msgs = harness.settle();
        let (mut eye, target) = harness.look_down(spawn_point(&msgs));
        // Close enough to reach a few blocks into the ground.
        eye[1] = target.pos.y as f32 + 6.5;
        Player { harness, eye, ground: target.pos }
    }

    /// Clicks straight down from `dx` blocks east of where the player
    /// stands.
    pub fn click(&mut self, dx: f32, action: Action, sneak: bool) -> Vec<SimToClient> {
        let origin = [self.eye[0] + dx, self.eye[1], self.eye[2]];
        self.harness.send(ClientToSim::Interact { origin, dir: DOWN, action, sneak });
        self.harness.ticks(2)
    }

    pub fn place(&mut self, block: BlockId) {
        self.click(0.0, Action::Place(block), true);
    }

    /// What the player sees looking straight down.
    pub fn below(&mut self) -> (BlockPos, BlockId) {
        self.harness.send(ClientToSim::Pose { pos: self.eye, dir: DOWN });
        let target = last_snapshot(&self.harness.ticks(1)).target.expect("something below");
        (target.pos, target.block)
    }

    /// Uses whatever is below the player, `dx` blocks east, and returns the
    /// terminal that opens once the machine shows a prompt.
    pub fn open(&mut self, dx: f32) -> Terminal {
        let msgs = self.click(dx, Action::Place(rve_voxel::core::DIRT), false);
        let machine = terminals(&msgs).last().expect("using a machine opens its terminal").0;
        let mut terminal = Terminal { machine, screen: terminals(&msgs).last().unwrap().1.clone() };
        terminal.wait(self, |screen| last_row(screen) == PROMPT);
        terminal
    }
}

/// What the shell shows when it is ready, in the root directory.
pub const PROMPT: &str = "/>";

pub struct Terminal {
    pub machine: u64,
    pub screen: Screen,
}

impl Terminal {
    pub fn send(&self, player: &Player, input: MachineInput) {
        player.harness.send(ClientToSim::Machine { machine: self.machine, input });
    }

    /// Ticks until the screen satisfies `done`.
    pub fn wait(&mut self, player: &mut Player, done: impl Fn(&Screen) -> bool) {
        for _ in 0..400 {
            if done(&self.screen) {
                return;
            }
            let msgs = player.harness.ticks(1);
            if let Some((_, screen)) = terminals(&msgs).last() {
                self.screen = (*screen).clone();
            }
        }
        panic!("the screen never got there:\n{}", rows(&self.screen).join("\n"));
    }

    /// Types a line at the prompt of a cleared screen and returns what it
    /// printed: the rows between the line and the next prompt.
    pub fn enter(&mut self, player: &mut Player, line: &str) -> String {
        self.type_line(player, "clear");
        self.wait(player, |screen| rows(screen) == [PROMPT]);
        self.type_line(player, line);
        self.wait(player, |screen| rows(screen).len() > 1 && last_row(screen) == PROMPT);
        let rows = rows(&self.screen);
        let echoed = (PROMPT.len() + 1 + line.len()).div_ceil(usize::from(self.screen.width));
        rows[echoed..rows.len() - 1].join("\n")
    }

    pub fn type_line(&self, player: &Player, line: &str) {
        self.send(player, MachineInput::Text(line.into()));
        self.send(player, MachineInput::Key("enter".into()));
    }
}

pub fn terminals(msgs: &[SimToClient]) -> Vec<(u64, &Screen)> {
    msgs.iter()
        .filter_map(|m| match m {
            SimToClient::Terminal { machine, screen } => Some((*machine, screen)),
            _ => None,
        })
        .collect()
}

pub fn closed(msgs: &[SimToClient]) -> Vec<u64> {
    msgs.iter()
        .filter_map(|m| match m {
            SimToClient::TerminalClosed { machine } => Some(*machine),
            _ => None,
        })
        .collect()
}

/// The rows of a screen down to the last one with anything on it.
pub fn rows(screen: &Screen) -> Vec<String> {
    let chars: Vec<char> = screen.text.chars().collect();
    assert_eq!(chars.len(), usize::from(screen.width) * usize::from(screen.height));
    assert_eq!(screen.colors.0.len(), chars.len());
    let mut rows: Vec<String> = chars
        .chunks(usize::from(screen.width))
        .map(|row| row.iter().collect::<String>().trim_end().to_string())
        .collect();
    while rows.last().is_some_and(|row| row.is_empty()) {
        rows.pop();
    }
    rows
}

pub fn last_row(screen: &Screen) -> String {
    rows(screen).last().cloned().unwrap_or_default()
}
