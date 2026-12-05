//! Tests that need to reach inside the simulation. Everything observable by
//! a client is tested from outside, in `tests/`.

use rve_protocol::{
    BlockDef, BlockId, BlockPos, Datum, decode, encode,
    modabi::{MethodDoc, ModCall, ModCommand, ModEvent, ModReply},
};

use super::*;
use crate::{
    DeviceBus, ModError, ModHostApi, ModInstance,
    devices::TIMEOUT_TICKS,
    manifest::module_with_manifest,
    mods::{ModRequest, ModRequests},
};

/// A mod with one device type. `add` sums its arguments, `sulk` never
/// answers and `crash` takes the mod down.
struct Adder;

fn call(host: &mut dyn ModHostApi, call: ModCall) -> ModReply {
    decode(&host.call(&encode(&call))).unwrap()
}

impl ModInstance for Adder {
    fn deliver(&mut self, event: &[u8], host: &mut dyn ModHostApi) -> Result<(), ModError> {
        match decode(event).unwrap() {
            ModEvent::Start { .. } => {
                let def = BlockDef::new("adder:machine", [90, 90, 120]);
                let ModReply::Block(block) = call(host, ModCall::RegisterBlock(def)) else { panic!() };
                let device = |block| ModCall::RegisterDevice {
                    block,
                    kind: "adder".into(),
                    doc: "Adds numbers.".into(),
                    methods: vec![MethodDoc { name: "add".into(), doc: "Sums its arguments.".into() }],
                };
                assert_eq!(call(host, device(block)), ModReply::Ok);
                // Stone is not this mod's block to turn into a device.
                assert!(matches!(call(host, device(BlockId(1))), ModReply::Error(_)));
            }
            ModEvent::DeviceCall { call, pos, method, args } => {
                assert_eq!(pos, BlockPos::new(1, 2, 3));
                let result = match method.as_str() {
                    "add" => Ok(Datum::Int(args.iter().filter_map(Datum::as_int).sum())),
                    "sulk" => return Ok(()),
                    "crash" => return Err(ModError("boom".into())),
                    other => Err(format!("no method \"{other}\"")),
                };
                host.send(&encode(&ModCommand::DeviceReply { call, result }));
            }
            _ => {}
        }
        Ok(())
    }
}

struct AdderRuntime;

impl ModRuntime for AdderRuntime {
    fn instantiate(&mut self, _wasm: &[u8]) -> Result<Box<dyn ModInstance>, ModError> {
        Ok(Box::new(Adder))
    }
}

#[test]
fn device_calls_reach_the_owning_mod_and_always_complete() {
    let mut sim = Sim::new(SimConfig::default(), Box::new(AdderRuntime));
    let wasm = module_with_manifest("id = adder\nversion = 1\napi = 2\npermissions = blocks devices\n");
    sim.app.world.resource_mut::<ModRequests>().0.push(ModRequest::Load { wasm });
    sim.tick();

    let block = sim.app.world.resource::<Blocks>().registry.id("adder:machine").expect("registered");
    let bus = sim.app.world.resource::<DeviceBus>();
    let device = bus.device_at(block).expect("the block type is a device");
    assert_eq!((device.owner.as_str(), device.kind.as_str(), device.doc.as_str()), ("adder", "adder", "Adds numbers."));
    assert_eq!(device.methods[0].name, "add");
    assert!(bus.device_at(BlockId(1)).is_none());

    let pos = BlockPos::new(1, 2, 3);
    let request = |sim: &mut Sim, block, method: &str, args: Vec<Datum>| {
        sim.app.world.resource_mut::<DeviceBus>().request(pos, block, method, args)
    };
    let replies = |sim: &mut Sim| sim.app.world.resource_mut::<DeviceBus>().take_replies();
    let failed = |reason: &str| Err::<Datum, _>(reason.to_string());

    // A round trip takes one mod phase. A block that is no device is
    // answered on the spot.
    let sum = request(&mut sim, block, "add", vec![2.into(), 40.into()]);
    let unknown = request(&mut sim, block, "frobnicate", vec![]);
    let stone = request(&mut sim, BlockId(1), "add", vec![]);
    assert_eq!(replies(&mut sim), [(stone, failed("not a device"))]);
    sim.tick();
    assert_eq!(replies(&mut sim), [(sum, Ok(Datum::Int(42))), (unknown, failed("no method \"frobnicate\""))]);

    // A mod that does not answer is given up on.
    let silent = request(&mut sim, block, "sulk", vec![]);
    for _ in 0..TIMEOUT_TICKS {
        sim.tick();
    }
    assert_eq!(replies(&mut sim), []);
    sim.tick();
    assert_eq!(replies(&mut sim), [(silent, failed("the device did not answer"))]);

    // A crash fails what the mod had not answered. The restarted mod serves
    // the device again.
    let pending = request(&mut sim, block, "sulk", vec![]);
    sim.tick();
    let fatal = request(&mut sim, block, "crash", vec![]);
    sim.tick();
    let crashed = failed("the device's mod crashed");
    assert_eq!(replies(&mut sim), [(pending, crashed.clone()), (fatal, crashed)]);
    let sum = request(&mut sim, block, "add", vec![1.into()]);
    sim.tick();
    assert_eq!(replies(&mut sim), [(sum, Ok(Datum::Int(1)))]);

    // Unloading the mod fails what is in flight and removes the device.
    let orphan = request(&mut sim, block, "add", vec![]);
    sim.app.world.resource_mut::<ModRequests>().0.push(ModRequest::Unload { id: "adder".into() });
    sim.tick();
    assert_eq!(replies(&mut sim), [(orphan, failed("the device's mod was unloaded"))]);
    assert!(sim.app.world.resource::<DeviceBus>().device_at(block).is_none());
    let late = request(&mut sim, block, "add", vec![]);
    assert_eq!(replies(&mut sim), [(late, failed("not a device"))]);
}
