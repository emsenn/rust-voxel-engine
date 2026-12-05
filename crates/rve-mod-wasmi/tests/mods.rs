//! End to end: real mods, compiled to WebAssembly, driving a real simulation.

use std::{cell::RefCell, path::PathBuf, process::Command, rc::Rc, sync::OnceLock};

use rve_actor::{Addr, System};
use rve_mod_wasmi::{Limits, WasmiRuntime};
use rve_protocol::{
    BlockId, Bytes, LogLevel,
    client::{Action, ClientToSim, ModStatus, SimToClient, Snapshot},
};
use rve_sim::{Sim, SimConfig, SimMsg};

/// Builds a mod crate for wasm32 and returns the bytes of its module.
fn wasm(package: &str) -> Vec<u8> {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    let dir = BUILT.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let status = Command::new(env!("CARGO"))
            .current_dir(&root)
            .args(["build", "--release", "--target", "wasm32-unknown-unknown"])
            .args(["-p", "fireworks", "-p", "tnt", "-p", "faulty"])
            .status()
            .expect("run cargo");
        assert!(status.success(), "building the mods failed (is the wasm32-unknown-unknown target installed?)");
        root.join("target/wasm32-unknown-unknown/release")
    });
    std::fs::read(dir.join(format!("{package}.wasm"))).expect("read the built mod")
}

struct Harness {
    system: System,
    sim: Addr<SimMsg>,
    seen: Rc<RefCell<Vec<SimToClient>>>,
}

impl Harness {
    fn new(limits: Limits) -> Self {
        let system = System::new();
        let sim = system.spawn(Sim::new(SimConfig::default(), Box::new(WasmiRuntime::new(limits))));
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

    fn load(&self, name: &str, wasm: Vec<u8>) {
        self.send(ClientToSim::LoadMod { name: name.into(), wasm: Bytes(wasm) });
    }

    fn ticks(&mut self, n: usize) -> Vec<SimToClient> {
        for _ in 0..n {
            self.sim.send(SimMsg::Tick);
            self.system.run_until_idle();
        }
        std::mem::take(&mut *self.seen.borrow_mut())
    }
}

fn snapshots(msgs: &[SimToClient]) -> impl DoubleEndedIterator<Item = &Snapshot> {
    msgs.iter().filter_map(|m| match m {
        SimToClient::Snapshot(snapshot) => Some(snapshot),
        _ => None,
    })
}

fn statuses(msgs: &[SimToClient]) -> Vec<&ModStatus> {
    msgs.iter()
        .filter_map(|m| match m {
            SimToClient::ModStatus { status, .. } => Some(status),
            _ => None,
        })
        .collect()
}

fn block_named(msgs: &[SimToClient], name: &str) -> Option<BlockId> {
    msgs.iter().rev().find_map(|m| match m {
        SimToClient::Registry { blocks } => {
            blocks.iter().position(|b| b.name == name).map(|index| BlockId(index as u16))
        }
        _ => None,
    })
}

#[test]
fn fireworks_builds_pads_and_puts_on_a_show() {
    let mut harness = Harness::new(Limits::default());
    harness.load("fireworks", wasm("fireworks"));
    let msgs = harness.ticks(260);

    assert_eq!(statuses(&msgs), [&ModStatus::Loaded]);
    assert!(block_named(&msgs, "fireworks:launcher").is_some());
    assert!(
        msgs.iter().any(|m| matches!(m, SimToClient::Log { source, level: LogLevel::Info, text }
            if source == "fireworks" && text.starts_with("ready"))),
    );
    // Rockets are single entities; a burst is seventy at once.
    let most = snapshots(&msgs).map(|s| s.entities.len()).max().unwrap();
    assert!(most >= 70, "no rocket ever burst (peak of {most} entities)");
}

#[test]
fn tnt_placed_by_a_player_blows_a_crater() {
    let mut harness = Harness::new(Limits::default());
    harness.load("tnt", wasm("tnt"));
    let msgs = harness.ticks(120);
    let tnt = block_named(&msgs, "tnt:tnt").expect("tnt registered");
    let spawn = msgs
        .iter()
        .find_map(|m| match m {
            SimToClient::Welcome { spawn, .. } => Some(*spawn),
            _ => None,
        })
        .unwrap();

    // Look straight down from just above the ground.
    let down = [0.0, -1.0, 0.0];
    let eye = [spawn[0], spawn[1] - 6.0, spawn[2]];
    harness.send(ClientToSim::Pose { pos: eye, dir: down });
    let before = snapshots(&harness.ticks(1)).last().unwrap().target.expect("ground in reach");

    harness.send(ClientToSim::Interact { origin: eye, dir: down, action: Action::Place(tnt) });
    let placed = snapshots(&harness.ticks(2)).last().unwrap().target.unwrap();
    assert_eq!((placed.pos, placed.block), (before.pos.offset(0, 1, 0), tnt));

    let msgs = harness.ticks(45);
    let after = snapshots(&msgs).last().unwrap().target;
    assert!(
        after.is_none_or(|t| t.pos.y <= before.pos.y - 3 && t.block != tnt),
        "the ground under the charge is still there: {after:?}"
    );
    assert!(snapshots(&msgs).any(|s| !s.entities.is_empty()), "no rubble was thrown");
}

#[test]
fn a_panicking_mod_is_reported_and_restarted() {
    let mut harness = Harness::new(Limits::default());
    harness.load("faulty", wasm("faulty"));
    let msgs = harness.ticks(4);

    let status = statuses(&msgs);
    assert_eq!(status.len(), 2, "{status:?}");
    assert!(matches!(status[1], ModStatus::Restarted { .. }));
    // The panic message reaches players even though the handler's other
    // output was discarded.
    assert!(msgs.iter().any(|m| matches!(m, SimToClient::Log { level: LogLevel::Error, text, .. }
        if text.contains("third tick is unlucky"))));
    let announcements: Vec<_> = msgs
        .iter()
        .filter_map(|m| match m {
            SimToClient::Announce { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(announcements, ["faulty started", "faulty started"], "once per life, and nothing from the failed tick");

    // It keeps failing every third tick until the supervisor gives up.
    let msgs = harness.ticks(20);
    assert!(matches!(statuses(&msgs).last(), Some(ModStatus::Failed { .. })));
    assert_eq!(snapshots(&msgs).last().unwrap().stats.mods, 0);
}

/// A mod written by hand, to check that the binary interface is what the
/// documentation says and does not depend on the Rust SDK. On every event it
/// sends the five bytes of `ModCommand::Log { level: Info, text: "hi" }`.
const HANDWRITTEN: &str = r#"
    (module
      (import "rve" "send" (func $send (param i32 i32)))
      (memory (export "memory") 1)
      (data (i32.const 16) "\00\01\02hi")
      (func (export "rve_alloc") (param i32) (result i32) (i32.const 1024))
      (func (export "rve_receive") (param i32 i32)
        (call $send (i32.const 16) (i32.const 5))))
"#;

#[test]
fn a_handwritten_module_speaks_the_documented_interface() {
    let mut harness = Harness::new(Limits::default());
    harness.load("byhand", wat::parse_str(HANDWRITTEN).unwrap());
    let msgs = harness.ticks(2);
    let logs: Vec<_> = msgs
        .iter()
        .filter_map(|m| match m {
            SimToClient::Log { source, level, text } => Some((source.as_str(), *level, text.as_str())),
            _ => None,
        })
        .collect();
    // Only Init is delivered: the module never subscribed to ticks.
    assert_eq!(logs, [("byhand", LogLevel::Info, "hi")]);
}

const SPINNING: &str = r#"
    (module
      (memory (export "memory") 1)
      (func (export "rve_alloc") (param i32) (result i32) (i32.const 1024))
      (func (export "rve_receive") (param i32 i32) (loop $forever (br $forever))))
"#;

const GREEDY: &str = r#"
    (module
      (memory (export "memory") 1)
      (func (export "rve_alloc") (param i32) (result i32) (i32.const 1024))
      (func (export "rve_receive") (param i32 i32)
        (if (i32.eq (memory.grow (i32.const 64)) (i32.const -1)) (then unreachable))))
"#;

#[test]
fn runaway_mods_are_stopped() {
    let limits = Limits { fuel_per_event: 100_000, memory_bytes: 1 << 20 };
    for (name, source) in [("spinning", SPINNING), ("greedy", GREEDY)] {
        let mut harness = Harness::new(limits);
        harness.load(name, wat::parse_str(source).unwrap());
        let msgs = harness.ticks(3);
        assert!(matches!(statuses(&msgs).last(), Some(ModStatus::Failed { .. })), "{name}: {:?}", statuses(&msgs));
        assert_eq!(snapshots(&msgs).last().unwrap().tick, 3, "{name} stalled the simulation");
    }
}

#[test]
fn modules_without_the_interface_are_rejected() {
    let mut harness = Harness::new(Limits::default());
    harness.load("empty", wat::parse_str("(module)").unwrap());
    harness.load("garbage", vec![0, 1, 2, 3]);
    let msgs = harness.ticks(1);
    let status = statuses(&msgs);
    assert_eq!(status.len(), 2);
    assert!(status.iter().all(|s| matches!(s, ModStatus::Failed { .. })));
}
