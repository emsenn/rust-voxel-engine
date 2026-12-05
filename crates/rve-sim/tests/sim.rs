//! Drives the simulation the way a client does: only through messages.

use std::{cell::RefCell, rc::Rc};

use rve_actor::{Addr, System};
use rve_protocol::{
    BlockDef, BlockId, BlockPos,
    client::{Action, ClientToSim, ModStatus, SimToClient, Snapshot},
    decode, encode,
    modabi::{Cause, ModCall, ModCommand, ModEvent, ModReply, SpawnEntity, Topics},
};
use rve_sim::{ModError, ModHostApi, ModInstance, ModRuntime, NoMods, Sim, SimConfig, SimMsg};
use rve_voxel::{ChunkPos, mesh::QUAD_SIZE};

struct Harness {
    system: System,
    sim: Addr<SimMsg>,
    seen: Rc<RefCell<Vec<SimToClient>>>,
}

impl Harness {
    fn new(runtime: impl ModRuntime + 'static) -> Self {
        let system = System::new();
        let sim = system.spawn(Sim::new(SimConfig::default(), Box::new(runtime)));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        sim.send(SimMsg::Connect { client: 1, addr: Addr::from_fn(move |msg| sink.borrow_mut().push(msg)) });
        let harness = Self { system, sim, seen };
        harness.send(ClientToSim::Hello { view_radius: 2 });
        harness
    }

    fn send(&self, msg: ClientToSim) {
        self.sim.send(SimMsg::FromClient { client: 1, msg });
    }

    /// Runs `n` ticks and returns everything the client received.
    fn ticks(&mut self, n: usize) -> Vec<SimToClient> {
        for _ in 0..n {
            self.sim.send(SimMsg::Tick);
            self.system.run_until_idle();
        }
        std::mem::take(&mut *self.seen.borrow_mut())
    }

    /// Ticks until terrain around the player has been generated and meshed.
    fn settle(&mut self) -> Vec<SimToClient> {
        let mut all = Vec::new();
        for _ in 0..200 {
            all.extend(self.ticks(1));
            if all.iter().rev().find_map(snapshot).is_some_and(|s| s.stats.chunks_pending == 0 && s.tick > 2) {
                return all;
            }
        }
        panic!("terrain never settled");
    }
}

fn snapshot(msg: &SimToClient) -> Option<&Snapshot> {
    match msg {
        SimToClient::Snapshot(snapshot) => Some(snapshot),
        _ => None,
    }
}

fn last_snapshot(msgs: &[SimToClient]) -> &Snapshot {
    msgs.iter().rev().find_map(snapshot).expect("a snapshot every tick")
}

fn spawn_point(msgs: &[SimToClient]) -> [f32; 3] {
    msgs.iter()
        .find_map(|m| match m {
            SimToClient::Welcome { spawn, .. } => Some(*spawn),
            _ => None,
        })
        .expect("welcome")
}

#[test]
fn terrain_streams_to_a_new_client() {
    let mut harness = Harness::new(NoMods);
    let msgs = harness.settle();

    assert!(matches!(msgs[0], SimToClient::Welcome { player: 1, .. }));
    assert!(matches!(&msgs[1], SimToClient::Registry { blocks } if blocks[1].name == "core:stone"));
    let meshes: Vec<_> = msgs
        .iter()
        .filter_map(|m| match m {
            SimToClient::ChunkMesh { pos, vertices } => Some((pos, &vertices.0)),
            _ => None,
        })
        .collect();
    assert!(meshes.len() > 4, "only {} meshes", meshes.len());
    assert!(meshes.iter().all(|(_, v)| !v.is_empty() && v.len() % QUAD_SIZE == 0));
    let mut positions: Vec<_> = meshes.iter().map(|(pos, _)| **pos).collect();
    positions.sort_unstable();
    positions.dedup();
    assert_eq!(positions.len(), meshes.len(), "a chunk was meshed twice without changing");
    assert!(last_snapshot(&msgs).stats.chunks_loaded > 100);

    // Nothing more to do: a settled world sends snapshots and nothing else.
    let idle = harness.ticks(10);
    assert_eq!(idle.len(), 10);
    assert!(idle.iter().all(|m| snapshot(m).is_some()));
}

#[test]
fn breaking_and_placing_blocks_updates_the_mesh() {
    let mut harness = Harness::new(NoMods);
    let msgs = harness.settle();
    let spawn = spawn_point(&msgs);
    let down = [0.0, -1.0, 0.0];
    harness.send(ClientToSim::Pose { pos: spawn, dir: down });
    // A long reach is not part of the game: walk the camera down to the ground.
    let mut eye = spawn;
    let target = loop {
        let msgs = harness.ticks(1);
        if let Some(target) = last_snapshot(&msgs).target {
            break target;
        }
        eye[1] -= 4.0;
        assert!(eye[1] > -64.0, "no ground below the spawn point");
        harness.send(ClientToSim::Pose { pos: eye, dir: down });
    };
    assert_ne!(target.block, BlockId::AIR);

    harness.send(ClientToSim::Interact { origin: eye, dir: down, action: Action::Break });
    let msgs = harness.ticks(3);
    let chunk = ChunkPos::containing(target.pos).to_array();
    assert!(
        msgs.iter().any(|m| matches!(m, SimToClient::ChunkMesh { pos, .. } if *pos == chunk)),
        "the edited chunk was not remeshed"
    );
    let below = last_snapshot(&msgs).target.expect("ground under the hole");
    assert_eq!(below.pos, target.pos.offset(0, -1, 0));

    harness.send(ClientToSim::Interact { origin: eye, dir: down, action: Action::Place(BlockId(4)) });
    let msgs = harness.ticks(3);
    let refilled = last_snapshot(&msgs).target.unwrap();
    assert_eq!((refilled.pos, refilled.block), (target.pos, BlockId(4)));
}

/// What a test mod saw, shared with the test body.
type Journal = Rc<RefCell<Vec<ModEvent>>>;

/// A mod written directly against the host traits, standing in for a
/// WebAssembly module.
struct Lamp {
    journal: Journal,
    lamp: BlockId,
    placed: bool,
}

fn call(host: &mut dyn ModHostApi, call: ModCall) -> ModReply {
    decode(&host.call(&encode(&call))).unwrap()
}

impl ModInstance for Lamp {
    fn deliver(&mut self, event: &[u8], host: &mut dyn ModHostApi) -> Result<(), ModError> {
        let event: ModEvent = decode(event).unwrap();
        self.journal.borrow_mut().push(event.clone());
        match event {
            ModEvent::Init { .. } => {
                let reserved = call(host, ModCall::RegisterBlock(BlockDef::new("core:lamp", [0; 3])));
                assert!(matches!(reserved, ModReply::Error(_)));
                let def = BlockDef::new("test:lamp", [250, 220, 90]).glow();
                let ModReply::Block(id) = call(host, ModCall::RegisterBlock(def)) else { panic!() };
                self.lamp = id;
                assert_eq!(call(host, ModCall::BlockByName("test:lamp".into())), ModReply::MaybeBlock(Some(id)));
                host.send(&encode(&ModCommand::Subscribe(Topics::TICK | Topics::BLOCKS | Topics::ENTITIES)));
            }
            ModEvent::Tick { .. } if !self.placed => {
                let ModReply::Players(players) = call(host, ModCall::Players) else { panic!() };
                let Some(player) = players.first() else { return Ok(()) };
                let here = BlockPos::containing(player.pos);
                let ModReply::Height(Some(ground)) = call(host, ModCall::SurfaceHeight { x: here.x, z: here.z }) else {
                    return Ok(()); // terrain still loading
                };
                let spot = BlockPos::new(here.x, ground + 1, here.z);
                if call(host, ModCall::GetBlock(spot)) == ModReply::Block(BlockId::AIR) {
                    self.placed = true;
                    host.send(&encode(&ModCommand::SetBlock { pos: spot, block: self.lamp }));
                    host.send(&encode(&ModCommand::Spawn(SpawnEntity {
                        pos: spot.offset(0, 2, 0).center(),
                        vel: [0.0, 5.0, 0.0],
                        block: self.lamp,
                        scale: 0.3,
                        gravity: 20.0,
                        lifetime: 5,
                        tag: 42,
                    })));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

struct LampRuntime(Journal);

impl ModRuntime for LampRuntime {
    fn instantiate(&mut self, _wasm: &[u8]) -> Result<Box<dyn ModInstance>, ModError> {
        Ok(Box::new(Lamp { journal: self.0.clone(), lamp: BlockId::AIR, placed: false }))
    }
}

#[test]
fn a_mod_registers_blocks_edits_the_world_and_spawns_entities() {
    let journal = Journal::default();
    let mut harness = Harness::new(LampRuntime(journal.clone()));
    harness.send(ClientToSim::LoadMod { name: "lamp".into(), wasm: Default::default() });
    let mut msgs = harness.settle();
    msgs.extend(harness.ticks(20));

    assert!(
        msgs.iter().any(|m| matches!(m, SimToClient::ModStatus { name, status: ModStatus::Loaded } if name == "lamp"))
    );
    let lamp = msgs
        .iter()
        .rev()
        .find_map(|m| match m {
            SimToClient::Registry { blocks } => blocks.iter().position(|b| b.name == "test:lamp"),
            _ => None,
        })
        .map(|index| BlockId(index as u16))
        .expect("the registry was republished with the mod's block");

    let most = msgs.iter().filter_map(snapshot).map(|s| s.entities.len()).max().unwrap();
    assert_eq!(most, 1, "exactly one entity was spawned");
    assert!(last_snapshot(&msgs).entities.is_empty(), "and it expired");
    assert_eq!(last_snapshot(&msgs).stats.mods, 1);

    let journal = journal.borrow();
    assert!(matches!(journal[0], ModEvent::Init { .. }));
    let placed: Vec<_> = journal
        .iter()
        .filter_map(|e| match e {
            ModEvent::BlockChanged { new, cause, .. } => Some((*new, *cause)),
            _ => None,
        })
        .collect();
    assert_eq!(placed, [(lamp, Cause::Mod { own: true })], "the mod heard about its own edit, once");
    assert!(journal.iter().any(|e| matches!(e, ModEvent::EntityExpired { tag: 42, .. })));
}

/// Announces, then fails, on every tick.
struct Crasher;

impl ModInstance for Crasher {
    fn deliver(&mut self, event: &[u8], host: &mut dyn ModHostApi) -> Result<(), ModError> {
        match decode(event).unwrap() {
            ModEvent::Init { .. } => host.send(&encode(&ModCommand::Subscribe(Topics::TICK))),
            _ => {
                host.send(&encode(&ModCommand::Announce { text: "should never be seen".into() }));
                return Err(ModError("boom".into()));
            }
        }
        Ok(())
    }
}

struct CrasherRuntime;

impl ModRuntime for CrasherRuntime {
    fn instantiate(&mut self, _wasm: &[u8]) -> Result<Box<dyn ModInstance>, ModError> {
        Ok(Box::new(Crasher))
    }
}

#[test]
fn a_crashing_mod_is_restarted_then_switched_off() {
    let mut harness = Harness::new(CrasherRuntime);
    harness.send(ClientToSim::LoadMod { name: "crasher".into(), wasm: Default::default() });
    let msgs = harness.ticks(30);

    let statuses: Vec<_> = msgs
        .iter()
        .filter_map(|m| match m {
            SimToClient::ModStatus { status, .. } => Some(status),
            _ => None,
        })
        .collect();
    assert_eq!(statuses.len(), 5, "{statuses:?}");
    assert_eq!(*statuses[0], ModStatus::Loaded);
    assert!(statuses[1..4].iter().all(|s| matches!(s, ModStatus::Restarted { reason } if reason == "boom")));
    assert!(matches!(statuses[4], ModStatus::Failed { .. }));
    assert!(!msgs.iter().any(|m| matches!(m, SimToClient::Announce { .. })), "a failed handler has no effect");

    // The simulation itself is unaffected.
    assert_eq!(last_snapshot(&msgs).tick, 30);
    assert_eq!(last_snapshot(&msgs).stats.mods, 0);
}

#[test]
fn loading_garbage_reports_failure() {
    let mut harness = Harness::new(NoMods);
    harness.send(ClientToSim::LoadMod { name: "nope".into(), wasm: rve_protocol::Bytes(vec![1, 2, 3]) });
    let msgs = harness.ticks(1);
    assert!(msgs.iter().any(|m| matches!(m, SimToClient::ModStatus { status: ModStatus::Failed { .. }, .. })));
}
