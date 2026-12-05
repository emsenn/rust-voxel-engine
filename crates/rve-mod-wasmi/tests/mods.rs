//! End to end: real mods, compiled to WebAssembly, driving a real simulation.

use std::{cell::RefCell, path::PathBuf, process::Command, rc::Rc, sync::OnceLock};

use rve_actor::{Addr, System};
use rve_mod_wasmi::{Limits, WasmiRuntime};
use rve_protocol::{
    BlockId, BlockPos, Bytes, Datum, LogLevel,
    calendar::START_TICK,
    client::{Action, ClientToSim, MachineInput, ModStatus, PROTOCOL_VERSION, SimToClient, Snapshot},
    decode, encode,
    modabi::{ABI_VERSION, ModCall, ModCommand, ModEvent, ModReply, StartReason},
};
use rve_sim::{ModHostApi, ModRuntime, Sim, SimConfig, SimMsg, manifest};

/// Builds a mod crate for wasm32 and returns the bytes of its module.
fn wasm(package: &str) -> Vec<u8> {
    static BUILT: OnceLock<PathBuf> = OnceLock::new();
    let dir = BUILT.get_or_init(|| {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
        let status = Command::new(env!("CARGO"))
            .current_dir(&root)
            .args(["build", "--release", "--target", "wasm32-unknown-unknown"])
            .args(["-p", "fireworks", "-p", "tnt", "-p", "faulty", "-p", "probe"])
            .status()
            .expect("run cargo");
        assert!(status.success(), "building the mods failed (is the wasm32-unknown-unknown target installed?)");
        root.join("target/wasm32-unknown-unknown/release")
    });
    std::fs::read(dir.join(format!("{package}.wasm"))).expect("read the built mod")
}

/// Assembles a module written in the text format, giving it a manifest.
fn wat(id: &str, body: &str) -> Vec<u8> {
    let source = format!(r#"(module (@custom "rve.manifest" "id = {id}\nversion = 1\napi = 2\n") {body})"#);
    wat::parse_str(source).unwrap()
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
        harness.send(ClientToSim::Hello { protocol: PROTOCOL_VERSION, view_radius: 2 });
        harness
    }

    fn send(&self, msg: ClientToSim) {
        self.sim.send(SimMsg::FromClient { client: 1, msg });
    }

    fn load(&self, wasm: Vec<u8>) {
        self.send(ClientToSim::LoadMod { wasm: Bytes(wasm) });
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

fn logs(msgs: &[SimToClient]) -> Vec<(&str, LogLevel, &str)> {
    msgs.iter()
        .filter_map(|m| match m {
            SimToClient::Log { source, level, text } => Some((source.as_str(), *level, text.as_str())),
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
fn the_sdk_embeds_the_manifest() {
    let manifest = manifest::read(&wasm("tnt")).unwrap();
    assert_eq!((manifest.id.as_str(), manifest.name.as_str(), manifest.api), ("tnt", "TNT", ABI_VERSION));
    assert_eq!(manifest.version, env!("CARGO_PKG_VERSION"), "the version defaults to the crate's");
    assert!(manifest.description.starts_with("TNT that explodes"));
    assert_eq!(manifest.permissions.names(), ["blocks", "world", "entities", "devices"]);
    // A key given in `export!` overrides the default.
    assert_eq!(manifest::read(&wasm("probe")).unwrap().version, "9.9.9");
}

#[test]
fn fireworks_builds_pads_and_puts_on_a_show() {
    let mut harness = Harness::new(Limits::default());
    harness.load(wasm("fireworks"));
    let msgs = harness.ticks(260);

    let status = statuses(&msgs);
    let [ModStatus::Loaded(info)] = status[..] else { panic!("{status:?}") };
    assert_eq!((info.id.as_str(), info.name.as_str()), ("fireworks", "Fireworks"));
    assert!(block_named(&msgs, "fireworks:launcher").is_some());
    assert!(logs(&msgs).iter().any(|(source, level, text)| {
        *source == "fireworks" && *level == LogLevel::Info && text.starts_with("ready")
    }));
    // Rockets are single entities; a burst is seventy at once.
    let most = snapshots(&msgs).map(|s| s.entities.len()).max().unwrap();
    assert!(most >= 70, "no rocket ever burst (peak of {most} entities)");

    // A reloaded mod finds its pads again in storage and carries on.
    harness.load(wasm("fireworks"));
    let msgs = harness.ticks(120);
    assert!(matches!(statuses(&msgs)[..], [ModStatus::Loaded(_)]));
    let most = snapshots(&msgs).skip(40).map(|s| s.entities.len()).max().unwrap();
    assert!(most >= 70, "the show did not resume after a reload (peak of {most} entities)");
}

#[test]
fn tnt_placed_by_a_player_blows_a_crater() {
    let mut harness = Harness::new(Limits::default());
    harness.load(wasm("tnt"));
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

    harness.send(ClientToSim::Interact { origin: eye, dir: down, action: Action::Place(tnt), sneak: false });
    let placed = snapshots(&harness.ticks(2)).last().unwrap().target.unwrap();
    assert_eq!((placed.pos, placed.block), (before.pos.offset(0, 1, 0), tnt));

    // The fuse is a timer: nothing happens for a while, then everything.
    let fuse = harness.ticks(30);
    assert_eq!(snapshots(&fuse).last().unwrap().target, Some(placed));
    let msgs = harness.ticks(15);
    let after = snapshots(&msgs).last().unwrap().target;
    assert!(
        after.is_none_or(|t| t.pos.y <= before.pos.y - 3 && t.block != tnt),
        "the ground under the charge is still there: {after:?}"
    );
    assert!(snapshots(&msgs).any(|s| !s.entities.is_empty()), "no rubble was thrown");
}

/// The whole chain: a player's keystrokes reach a Lisp machine, whose
/// device call reaches a WebAssembly mod, which changes the world.
#[test]
fn a_computer_fires_the_charge_it_stands_on() {
    let mut harness = Harness::new(Limits::default());
    harness.load(wasm("tnt"));
    let msgs = harness.ticks(120);
    let charge = block_named(&msgs, "tnt:charge").expect("charge registered");
    let computer = block_named(&msgs, "core:computer").unwrap();
    let spawn = msgs
        .iter()
        .find_map(|m| match m {
            SimToClient::Welcome { spawn, .. } => Some(*spawn),
            _ => None,
        })
        .unwrap();
    let down = [0.0, -1.0, 0.0];
    let eye = [spawn[0], spawn[1] - 6.0, spawn[2]];
    let click = |harness: &mut Harness, block| {
        harness.send(ClientToSim::Interact { origin: eye, dir: down, action: Action::Place(block), sneak: false });
        harness.ticks(2)
    };
    harness.send(ClientToSim::Pose { pos: eye, dir: down });
    let ground = snapshots(&harness.ticks(1)).last().unwrap().target.expect("ground in reach");
    click(&mut harness, charge);
    click(&mut harness, computer);

    // Using the computer opens its terminal; wait for the prompt.
    let screens = |msgs: &[SimToClient]| -> Vec<(u64, String)> {
        msgs.iter()
            .filter_map(|m| match m {
                SimToClient::Terminal { machine, screen } => Some((*machine, screen.text.clone())),
                _ => None,
            })
            .collect()
    };
    let mut msgs = click(&mut harness, computer);
    let machine = screens(&msgs).last().expect("a terminal opened").0;
    for _ in 0..200 {
        if screens(&msgs).last().is_some_and(|(_, text)| text.contains("/>")) {
            break;
        }
        msgs = harness.ticks(1);
    }
    let input = |harness: &Harness, input| harness.send(ClientToSim::Machine { machine, input });
    input(&harness, MachineInput::Text("(print (device/call \"bottom\" :fire 5) (device/doc \"bottom\"))".into()));
    input(&harness, MachineInput::Key("enter".into()));

    let msgs = harness.ticks(40);
    let text: String = screens(&msgs).into_iter().map(|(_, text)| text).collect();
    assert!(text.contains("tnt:charge"), "the machine did not see the device: {text}");
    assert!(
        msgs.iter().any(|m| matches!(m, SimToClient::TerminalClosed { machine: closed } if *closed == machine)),
        "the computer survived the blast"
    );
    let after = snapshots(&msgs).last().unwrap().target;
    assert!(after.is_none_or(|t| t.pos.y < ground.pos.y), "the ground is still there: {after:?}");
    assert_eq!(snapshots(&msgs).last().unwrap().stats.machines, 0);
}

#[test]
fn a_panicking_mod_is_reported_and_restarted_with_its_storage() {
    let mut harness = Harness::new(Limits::default());
    harness.load(wasm("faulty"));
    let msgs = harness.ticks(4);

    let status = statuses(&msgs);
    assert_eq!(status.len(), 2, "{status:?}");
    assert!(matches!(status[1], ModStatus::Restarted { .. }));
    // The panic message reaches players even though the handler's other
    // output was discarded.
    assert!(
        logs(&msgs)
            .iter()
            .any(|(_, level, text)| { *level == LogLevel::Error && text.contains("third tick is unlucky") })
    );
    let announcements: Vec<_> = msgs
        .iter()
        .filter_map(|m| match m {
            SimToClient::Announce { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    // Once per life and nothing from the failed tick. The count of lives is
    // kept in storage: it survived the crash, and the failed handler's
    // attempt to overwrite it did not.
    assert_eq!(announcements, ["faulty started, life 1", "faulty started, life 2"]);

    // It keeps failing every third tick until the supervisor gives up.
    let msgs = harness.ticks(20);
    assert!(matches!(statuses(&msgs).last(), Some(ModStatus::Failed { .. })));
    assert_eq!(snapshots(&msgs).last().unwrap().stats.mods, 0);
}

#[test]
fn messages_reach_a_mod_through_the_sdk() {
    let mut harness = Harness::new(Limits::default());
    harness.load(wasm("probe"));
    let msgs = harness.ticks(3);
    assert!(matches!(statuses(&msgs)[..], [ModStatus::Loaded(_)]), "{:?}", logs(&msgs));
    assert_eq!(logs(&msgs), [("probe", LogLevel::Info, "heard 42 on probe:echo from probe")]);
}

/// Stands in for the engine when a mod is driven without a simulation.
#[derive(Default)]
struct FakeHost {
    sent: Vec<ModCommand>,
}

impl ModHostApi for FakeHost {
    fn send(&mut self, command: &[u8]) {
        self.sent.push(decode(command).unwrap());
    }

    fn call(&mut self, request: &[u8]) -> Vec<u8> {
        encode(&match decode(request).unwrap() {
            ModCall::RegisterBlock(_) => ModReply::Block(BlockId(9)),
            ModCall::BlockInfo(_) => {
                ModReply::Def(Some(rve_protocol::BlockDef::new("probe:button", [0; 3]).interactive()))
            }
            ModCall::RegisterDevice { .. } => ModReply::Ok,
            other => panic!("unexpected {other:?}"),
        })
    }
}

#[test]
fn device_calls_are_answered_through_the_sdk() {
    let mut instance = WasmiRuntime::default().instantiate(&wasm("probe")).unwrap();
    let mut deliver = |event: ModEvent| {
        let mut host = FakeHost::default();
        instance.deliver(&encode(&event), &mut host).unwrap();
        host.sent
    };
    deliver(ModEvent::Start { abi: ABI_VERSION, tick: 1, reason: StartReason::Loaded });

    let pos = BlockPos::new(1, 2, 3);
    let args = vec![Datum::Int(7), Datum::key("north"), Datum::List(vec!["x".into()])];
    let sent = deliver(ModEvent::DeviceCall { call: 5, pos, method: "ping".into(), args: args.clone() });
    assert_eq!(sent, [ModCommand::DeviceReply { call: 5, result: Ok(Datum::List(args)) }]);
    let sent = deliver(ModEvent::DeviceCall { call: 6, pos, method: "fly".into(), args: vec![] });
    assert_eq!(sent, [ModCommand::DeviceReply { call: 6, result: Err("a button cannot fly".into()) }]);

    let sent = deliver(ModEvent::BlockUsed { player: 3, pos, block: BlockId(9) });
    assert!(matches!(&sent[..], [ModCommand::Log { text, .. }] if text == "pressed by player 3"));
}

#[test]
fn a_handwritten_module_speaks_the_documented_interface() {
    // A mod written by hand, to check that the binary interface is what the
    // documentation says and does not depend on the Rust SDK. On every event
    // it sends the five bytes of `ModCommand::Log { level: Info, text: "hi" }`.
    let handwritten = wat(
        "byhand",
        r#"
        (import "rve" "send" (func $send (param i32 i32)))
        (memory (export "memory") 1)
        (data (i32.const 16) "\00\01\02hi")
        (func (export "rve_alloc") (param i32) (result i32) (i32.const 1024))
        (func (export "rve_receive") (param i32 i32)
          (call $send (i32.const 16) (i32.const 5)))"#,
    );
    let mut harness = Harness::new(Limits::default());
    harness.load(handwritten);
    let msgs = harness.ticks(2);
    // Only Start is delivered: the module never subscribed to ticks.
    assert_eq!(logs(&msgs), [("byhand", LogLevel::Info, "hi")]);
}

const SPINNING: &str = r#"
    (memory (export "memory") 1)
    (func (export "rve_alloc") (param i32) (result i32) (i32.const 1024))
    (func (export "rve_receive") (param i32 i32) (loop $forever (br $forever)))"#;

const GREEDY: &str = r#"
    (memory (export "memory") 1)
    (func (export "rve_alloc") (param i32) (result i32) (i32.const 1024))
    (func (export "rve_receive") (param i32 i32)
      (if (i32.eq (memory.grow (i32.const 64)) (i32.const -1)) (then unreachable)))"#;

#[test]
fn runaway_mods_are_stopped() {
    let limits = Limits { fuel_per_event: 100_000, memory_bytes: 1 << 20 };
    for (name, source) in [("spinning", SPINNING), ("greedy", GREEDY)] {
        let mut harness = Harness::new(limits);
        harness.load(wat(name, source));
        let msgs = harness.ticks(3);
        assert!(matches!(statuses(&msgs).last(), Some(ModStatus::Failed { .. })), "{name}: {:?}", statuses(&msgs));
        assert_eq!(snapshots(&msgs).last().unwrap().tick, START_TICK + 3, "{name} stalled the simulation");
    }
}

#[test]
fn modules_without_the_interface_are_rejected() {
    let mut harness = Harness::new(Limits::default());
    harness.load(wat("empty", ""));
    harness.load(wat::parse_str("(module)").unwrap());
    harness.load(vec![0, 1, 2, 3]);
    let msgs = harness.ticks(1);
    let failures: Vec<_> = msgs
        .iter()
        .filter_map(|m| match m {
            SimToClient::ModStatus { id, status: ModStatus::Failed { .. } } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    // The first has a manifest but no code; the others cannot even say who
    // they are.
    assert_eq!(failures, ["empty", "?", "?"]);
}
