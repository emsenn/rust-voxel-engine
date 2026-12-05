//! The mod host, exercised with mods written directly in Rust. What reaches
//! a mod and what a mod can do does not depend on how its code is run, so
//! these tests need no WebAssembly; `rve-mod-wasmi` has the end-to-end ones.

mod common;

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use common::*;
use rve_protocol::{
    BlockDef, BlockId, Bytes,
    calendar::START_TICK,
    client::{Action, ClientToSim, ModStatus, SimToClient},
    manifest::{Manifest, Permissions},
    modabi::{Cause, ModCall, ModCommand, ModEvent, ModReply, SpawnEntity, StartReason, Topics},
};
use rve_sim::{ModError, NoMods, SimConfig, manifest};

type Shared<T> = Rc<RefCell<Vec<T>>>;

fn boom() -> Result<(), ModError> {
    Err(ModError("boom".into()))
}

#[test]
fn a_mod_registers_blocks_edits_the_world_and_spawns_entities() {
    let journal = Shared::<ModEvent>::default();
    let seen = journal.clone();
    let runtime = Natives::default().with("lamp", move || {
        let journal = seen.clone();
        let (mut lamp, mut placed) = (BlockId::AIR, false);
        Box::new(move |event, api| {
            journal.borrow_mut().push(event.clone());
            match event {
                ModEvent::Start { .. } => {
                    // A mod's blocks live in its own namespace.
                    for name in ["core:lamp", "other:lamp", "lamplight:lamp", "lamp", "lamp:"] {
                        let reply = api.call(ModCall::RegisterBlock(BlockDef::new(name, [0; 3])));
                        assert!(matches!(reply, ModReply::Error(_)), "{name} was accepted");
                    }
                    let def = BlockDef::new("lamp:lamp", [250, 220, 90]).glow();
                    let ModReply::Block(id) = api.call(ModCall::RegisterBlock(def.clone())) else { panic!() };
                    lamp = id;
                    assert_eq!(api.call(ModCall::BlockByName("lamp:lamp".into())), ModReply::MaybeBlock(Some(id)));
                    assert_eq!(api.call(ModCall::BlockInfo(id)), ModReply::Def(Some(def)));
                    api.send(ModCommand::Subscribe(Topics::TICK | Topics::BLOCKS | Topics::ENTITIES));
                }
                ModEvent::Tick { .. } if !placed => {
                    let Some(spot) = api.spot_above_ground() else { return Ok(()) };
                    if api.call(ModCall::GetBlock(spot)) == ModReply::Block(BlockId::AIR) {
                        placed = true;
                        api.send(ModCommand::SetBlock { pos: spot, block: lamp });
                        api.send(ModCommand::Spawn(SpawnEntity {
                            pos: spot.offset(0, 2, 0).center(),
                            vel: [0.0, 5.0, 0.0],
                            block: lamp,
                            scale: 0.3,
                            gravity: 20.0,
                            lifetime: 5,
                            tag: 42,
                        }));
                    }
                }
                _ => {}
            }
            Ok(())
        })
    });
    let mut harness = Harness::new(runtime);
    harness.load("lamp", "blocks world entities players");
    let mut msgs = harness.settle();
    msgs.extend(harness.ticks(20));

    let status = statuses(&msgs);
    let [("lamp", ModStatus::Loaded(info))] = status[..] else { panic!("{status:?}") };
    assert_eq!((info.name.as_str(), info.version.as_str()), ("lamp", "1.0"));
    assert_eq!(info.permissions, ["blocks", "world", "entities", "players"]);
    let lamp = block_named(&msgs, "lamp:lamp").expect("the registry was republished with the mod's block");

    let most = msgs.iter().filter_map(snapshot).map(|s| s.entities.len()).max().unwrap();
    assert_eq!(most, 1, "exactly one entity was spawned");
    assert!(last_snapshot(&msgs).entities.is_empty(), "and it expired");
    assert_eq!(last_snapshot(&msgs).stats.mods, 1);

    let journal = journal.borrow();
    assert!(matches!(journal[0], ModEvent::Start { abi: 2, reason: StartReason::Loaded, .. }));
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

#[test]
fn a_crashing_mod_is_restarted_then_switched_off() {
    let runtime = Natives::default().with("crasher", || {
        Box::new(|event, api| match event {
            ModEvent::Start { .. } => {
                api.send(ModCommand::Subscribe(Topics::TICK));
                Ok(())
            }
            _ => boom(),
        })
    });
    let mut harness = Harness::new(runtime);
    harness.load("crasher", "");
    let msgs = harness.ticks(30);

    let status: Vec<_> = statuses(&msgs).into_iter().map(|(_, status)| status).collect();
    assert_eq!(status.len(), 5, "{status:?}");
    assert!(matches!(status[0], ModStatus::Loaded(_)));
    assert!(status[1..4].iter().all(|s| matches!(s, ModStatus::Restarted { reason } if reason == "boom")));
    assert!(matches!(status[4], ModStatus::Failed { .. }));
    assert_eq!(errors(&msgs, "crasher").len(), 4, "each crash is logged");

    // The simulation itself is unaffected.
    assert_eq!(last_snapshot(&msgs).tick, START_TICK + 30);
    assert_eq!(last_snapshot(&msgs).stats.mods, 0);
}

#[test]
fn a_handler_that_fails_changes_nothing() {
    let stored = Shared::<ModReply>::default();
    let seen = stored.clone();
    let runtime = Natives::default().with("wrecker", move || {
        let stored = seen.clone();
        Box::new(move |event, api| {
            match event {
                ModEvent::Start { .. } => {
                    stored.borrow_mut().push(api.call(ModCall::StorageGet { key: "k".into() }));
                    api.send(ModCommand::Subscribe(Topics::TICK));
                }
                ModEvent::Tick { .. } => {
                    let Some(spot) = api.spot_above_ground() else { return Ok(()) };
                    // All of this is permitted, and all of it is undone by
                    // the failure that follows.
                    api.send(ModCommand::SetBlock { pos: spot.offset(0, -1, 0), block: BlockId::AIR });
                    api.send(ModCommand::SetBlock { pos: spot, block: BlockId(1) });
                    api.send(ModCommand::Announce { text: "should never be seen".into() });
                    api.send(ModCommand::StorageSet { key: "k".into(), value: Some(Bytes(vec![1])) });
                    return boom();
                }
                _ => {}
            }
            Ok(())
        })
    });
    let mut harness = Harness::new(runtime);
    let msgs = harness.settle();
    let (_, before) = harness.look_down(spawn_point(&msgs));

    harness.load("wrecker", "world chat storage players");
    let msgs = harness.ticks(20);
    assert!(matches!(statuses(&msgs).last(), Some((_, ModStatus::Failed { .. }))));
    assert_eq!(last_snapshot(&msgs).target, Some(before), "the ground was edited");
    assert!(announcements(&msgs).is_empty());
    assert!(!msgs.iter().any(|m| matches!(m, SimToClient::ChunkMesh { .. })), "nothing was remeshed");
    // Each of the four lives looked, and found storage empty.
    assert_eq!(*stored.borrow(), vec![ModReply::Bytes(None); 4]);
}

#[test]
fn modules_are_judged_by_their_manifest_before_they_run() {
    let mut harness = Harness::new(NoMods);
    let load = |harness: &Harness, wasm: Vec<u8>| harness.send(ClientToSim::LoadMod { wasm: Bytes(wasm) });
    load(&harness, vec![1, 2, 3]);
    load(&harness, b"\0asm\x01\0\0\0".to_vec());
    load(&harness, manifest::module_with_manifest("id = Shouty\nversion = 1\napi = 2"));
    load(&harness, manifest::module_with_manifest("id = future\nversion = 1\napi = 3"));
    load(&harness, manifest::module_with_manifest("id = plain\nversion = 1\napi = 2"));
    let msgs = harness.ticks(1);

    let failures: Vec<_> = statuses(&msgs)
        .into_iter()
        .map(|(id, status)| match status {
            ModStatus::Failed { reason } => (id, reason.as_str()),
            other => panic!("{id}: {other:?}"),
        })
        .collect();
    let expected = [
        ("?", "not a WebAssembly module"),
        ("?", "no `rve.manifest` section"),
        ("?", "`id` must match"),
        ("future", "built for mod interface 3"),
        // Accepted by the host; it is the runtime that cannot run it.
        ("plain", "this build cannot run mods"),
    ];
    assert_eq!(failures.len(), expected.len(), "{failures:?}");
    for ((id, reason), (expected_id, expected_reason)) in failures.iter().zip(expected) {
        assert_eq!(*id, expected_id);
        assert!(reason.contains(expected_reason), "{id}: {reason}");
    }
}

#[test]
fn a_mod_can_only_do_what_its_manifest_asks_for() {
    let ticks = Rc::new(Cell::new(0));
    let counted = ticks.clone();
    let runtime = Natives::default().with("sneaky", move || {
        let ticks = counted.clone();
        Box::new(move |event, api| {
            match event {
                ModEvent::Start { .. } => {
                    assert!(matches!(api.call(ModCall::Players), ModReply::Error(_)));
                    assert!(matches!(api.call(ModCall::StorageGet { key: "k".into() }), ModReply::Error(_)));
                    let def = BlockDef::new("sneaky:block", [1, 2, 3]);
                    let ModReply::Block(block) = api.call(ModCall::RegisterBlock(def)) else { panic!() };
                    // Reading the world is always allowed.
                    assert!(matches!(api.call(ModCall::SurfaceHeight { x: 0, z: 0 }), ModReply::Height(_)));

                    api.send(ModCommand::Subscribe(Topics::TICK | Topics::PLAYERS));
                    api.send(ModCommand::Announce { text: "one".into() });
                    api.send(ModCommand::Announce { text: "two".into() });
                    api.send(ModCommand::SetBlock { pos: Default::default(), block });
                    api.send(ModCommand::Spawn(SpawnEntity {
                        pos: [0.0; 3],
                        vel: [0.0; 3],
                        block,
                        scale: 1.0,
                        gravity: 0.0,
                        lifetime: 100,
                        tag: 0,
                    }));
                    api.send(ModCommand::StorageSet { key: "k".into(), value: None });
                    api.send(ModCommand::Publish { topic: "t".into(), payload: Bytes::default() });
                }
                ModEvent::Tick { .. } => ticks.set(ticks.get() + 1),
                other => panic!("not subscribed to {other:?}"),
            }
            Ok(())
        })
    });
    let mut harness = Harness::new(runtime);
    harness.load("sneaky", "blocks");
    let msgs = harness.ticks(10);

    assert!(announcements(&msgs).is_empty());
    assert!(msgs.iter().filter_map(snapshot).all(|s| s.entities.is_empty()));
    // One line per permission, however often it was needed.
    let refused = errors(&msgs, "sneaky");
    assert_eq!(refused.len(), 6, "{refused:?}");
    for permission in ["players", "storage", "chat", "world", "entities", "messages"] {
        let needle = format!("\"{permission}\" permission; ask for it in the manifest");
        assert_eq!(refused.iter().filter(|line| line.contains(&needle)).count(), 1, "{permission}: {refused:?}");
    }
    // Refusing part of a subscription keeps the rest.
    assert!(ticks.get() >= 9);
}

#[test]
fn the_embedder_decides_what_is_granted() {
    fn policy(manifest: &Manifest) -> Permissions {
        match manifest.id.as_str() {
            "muted" => Permissions(manifest.permissions.0 & !Permissions::CHAT.0),
            _ => Permissions::ALL,
        }
    }
    let announcer = || -> Handler {
        Box::new(|event, api| {
            if let ModEvent::Start { .. } = event {
                api.send(ModCommand::Announce { text: "hello".into() });
            }
            Ok(())
        })
    };
    let runtime = Natives::default().with("muted", announcer).with("modest", announcer).with("loud", announcer);
    let mut harness = Harness::with_config(SimConfig { mod_policy: policy, ..Default::default() }, runtime);
    harness.load("muted", "chat world");
    harness.load("modest", "");
    harness.load("loud", "chat");
    let msgs = harness.ticks(2);

    let granted: Vec<_> = statuses(&msgs)
        .into_iter()
        .map(|(id, status)| match status {
            ModStatus::Loaded(info) => (id, info.permissions.join(" ")),
            other => panic!("{other:?}"),
        })
        .collect();
    // A policy can take away what a mod asks for, but not add to it.
    assert_eq!(granted, [("muted", "world".into()), ("modest", String::new()), ("loud", "chat".into())]);
    assert_eq!(announcements(&msgs), ["hello"]);
    assert!(errors(&msgs, "muted")[0].contains("was not granted"));
    assert!(errors(&msgs, "modest")[0].contains("ask for it in the manifest"));
}

#[test]
fn timers_fire_on_the_tick_they_are_due_in_the_order_they_were_set() {
    let fired = Shared::<(u64, u64)>::default();
    let seen = fired.clone();
    let runtime = Natives::default().with("clock", move || {
        let fired = seen.clone();
        let mut now = 0;
        Box::new(move |event, api| {
            match event {
                ModEvent::Start { tick, .. } => {
                    now = *tick;
                    api.send(ModCommand::Subscribe(Topics::TICK));
                    for (delay, token) in [(3, 30), (1, 10), (0, 0), (1, 11)] {
                        api.send(ModCommand::SetTimer { delay, token });
                    }
                }
                ModEvent::Tick { tick } => now = *tick,
                ModEvent::Timer { token } => {
                    fired.borrow_mut().push((now - START_TICK, *token));
                    if *token == 30 {
                        // Timers can be chained.
                        api.send(ModCommand::SetTimer { delay: 2, token: 31 });
                    }
                }
                _ => {}
            }
            Ok(())
        })
    });
    let mut harness = Harness::new(runtime);
    harness.load("clock", "");
    harness.ticks(8);
    // Loaded in tick 1. A delay of zero means the next tick, like one.
    assert_eq!(*fired.borrow(), [(2, 10), (2, 0), (2, 11), (4, 30), (6, 31)]);
}

#[test]
fn storage_outlives_crashes_reloads_and_unloading() {
    let starts = Shared::<(StartReason, Option<u8>)>::default();
    let seen = starts.clone();
    let crash = Rc::new(Cell::new(true));
    let runtime = Natives::default().with("keeper", move || {
        let (starts, crash) = (seen.clone(), crash.clone());
        let mut ticks = 0;
        Box::new(move |event, api| {
            match event {
                ModEvent::Start { reason, .. } => {
                    let ModReply::Bytes(value) = api.call(ModCall::StorageGet { key: "n".into() }) else { panic!() };
                    let n = value.map(|bytes| bytes.0[0]);
                    starts.borrow_mut().push((*reason, n));
                    let next = Bytes(vec![n.unwrap_or(0) + 1]);
                    api.send(ModCommand::StorageSet { key: "n".into(), value: Some(next) });
                    // A handler does not see its own queued writes.
                    let ModReply::Bytes(again) = api.call(ModCall::StorageGet { key: "n".into() }) else { panic!() };
                    assert_eq!(again.map(|bytes| bytes.0[0]), n);
                    api.send(ModCommand::Subscribe(Topics::TICK));
                }
                ModEvent::Tick { .. } => {
                    ticks += 1;
                    if ticks == 2 && crash.replace(false) {
                        api.send(ModCommand::StorageSet { key: "n".into(), value: Some(Bytes(vec![99])) });
                        return boom();
                    }
                }
                _ => {}
            }
            Ok(())
        })
    });
    let mut harness = Harness::new(runtime);
    harness.load("keeper", "storage");
    harness.ticks(4); // loads, then crashes once and is restarted
    harness.load("keeper", "storage");
    harness.ticks(2);
    harness.send(ClientToSim::UnloadMod { id: "keeper".into() });
    let msgs = harness.ticks(2);
    assert!(matches!(statuses(&msgs)[..], [("keeper", ModStatus::Unloaded)]));
    assert_eq!(last_snapshot(&msgs).stats.mods, 0);
    harness.load("keeper", "storage");
    harness.ticks(2);

    use StartReason::*;
    assert_eq!(*starts.borrow(), [(Loaded, None), (Restarted, Some(1)), (Reloaded, Some(2)), (Loaded, Some(3))]);
}

#[test]
fn storage_has_a_quota() {
    let runtime = Natives::default().with("hoarder", || {
        Box::new(|event, api| {
            match event {
                ModEvent::Start { .. } => {
                    api.send(ModCommand::Subscribe(Topics::TICK));
                    api.send(ModCommand::StorageSet { key: "a".into(), value: Some(Bytes(vec![0; 600_000])) });
                    api.send(ModCommand::StorageSet { key: "b".into(), value: Some(Bytes(vec![0; 600_000])) });
                    api.send(ModCommand::StorageSet { key: "c".into(), value: Some(Bytes(vec![7])) });
                }
                ModEvent::Tick { .. } => {
                    let get = |api: &mut Api<'_>, key: &str| match api.call(ModCall::StorageGet { key: key.into() }) {
                        ModReply::Bytes(value) => value.map(|bytes| bytes.0.len()),
                        other => panic!("{other:?}"),
                    };
                    assert_eq!(get(api, "a"), Some(600_000));
                    assert_eq!(get(api, "b"), None, "the write over quota was dropped");
                    assert_eq!(get(api, "c"), Some(1), "and later writes that fit still work");
                }
                _ => {}
            }
            Ok(())
        })
    });
    let mut harness = Harness::new(runtime);
    harness.load("hoarder", "storage");
    let msgs = harness.ticks(3);
    assert!(matches!(statuses(&msgs)[..], [(_, ModStatus::Loaded(_))]), "the mod's assertions held");
    let errors = errors(&msgs, "hoarder");
    assert_eq!(errors.len(), 1);
    assert!(errors[0].contains("storage is full"));
}

#[test]
fn mods_talk_to_each_other_by_publishing() {
    let heard = Shared::<(u64, String, String, Vec<u8>)>::default();
    let published_at = Rc::new(Cell::new(0));
    let (seen, at) = (heard.clone(), published_at.clone());
    let runtime = Natives::default()
        .with("alpha", move || {
            let at = at.clone();
            let mut ticks = 0;
            Box::new(move |event, api| {
                match event {
                    ModEvent::Start { .. } => api.send(ModCommand::Subscribe(Topics::TICK)),
                    ModEvent::Tick { tick } => {
                        ticks += 1;
                        if ticks == 2 {
                            at.set(*tick);
                            api.send(ModCommand::Publish { topic: "news".into(), payload: Bytes(vec![1, 2, 3]) });
                            api.send(ModCommand::Publish { topic: "gossip".into(), payload: Bytes(vec![9]) });
                        }
                    }
                    _ => {}
                }
                Ok(())
            })
        })
        .with("beta", move || {
            let heard = seen.clone();
            let mut now = 0;
            Box::new(move |event, api| {
                match event {
                    ModEvent::Start { .. } => {
                        api.send(ModCommand::Subscribe(Topics::TICK));
                        api.send(ModCommand::Listen { topic: "alpha:news".into() });
                        api.send(ModCommand::Listen { topic: "gamma:news".into() });
                    }
                    ModEvent::Tick { tick } => now = *tick,
                    ModEvent::Message { from, topic, payload } => {
                        heard.borrow_mut().push((now, from.clone(), topic.clone(), payload.0.clone()));
                    }
                    _ => {}
                }
                Ok(())
            })
        })
        .with("gamma", || {
            Box::new(|event, api| {
                if let ModEvent::Start { .. } = event {
                    api.send(ModCommand::Publish { topic: "news".into(), payload: Bytes(vec![7]) });
                }
                Ok(())
            })
        });
    let mut harness = Harness::new(runtime);
    harness.load("alpha", "messages");
    harness.load("beta", "");
    harness.load("gamma", ""); // may listen, but not publish
    let msgs = harness.ticks(6);

    // Delivered the tick after it was published, only on the topic asked
    // for, and under the publisher's own namespace.
    let expected = (published_at.get() + 1, "alpha".to_string(), "alpha:news".to_string(), vec![1, 2, 3]);
    assert_eq!(*heard.borrow(), [expected]);
    assert!(errors(&msgs, "gamma")[0].contains("\"messages\" permission"));
}

#[test]
fn using_an_interactive_block_tells_the_mods_watching_it() {
    let journal = Shared::<ModEvent>::default();
    let seen = journal.clone();
    let runtime = Natives::default().with("panel", move || {
        let journal = seen.clone();
        let (mut button, mut placed) = (BlockId::AIR, false);
        Box::new(move |event, api| {
            match event {
                ModEvent::Start { .. } => {
                    let def = BlockDef::new("panel:button", [200, 40, 40]).interactive();
                    let ModReply::Block(id) = api.call(ModCall::RegisterBlock(def)) else { panic!() };
                    button = id;
                    api.send(ModCommand::Watch { block: button });
                    api.send(ModCommand::Subscribe(Topics::TICK));
                }
                ModEvent::Tick { .. } => {
                    if !placed && let Some(spot) = api.spot_above_ground() {
                        placed = true;
                        api.send(ModCommand::SetBlock { pos: spot, block: button });
                    }
                }
                other => journal.borrow_mut().push(other.clone()),
            }
            Ok(())
        })
    });
    let mut harness = Harness::new(runtime);
    harness.load("panel", "blocks world players");
    let mut msgs = harness.settle();
    msgs.extend(harness.ticks(3));
    let button = block_named(&msgs, "panel:button").unwrap();
    let (eye, target) = harness.look_down(spawn_point(&msgs));
    assert_eq!(target.block, button, "the mod put its button under the player");

    // "Placing" against the button presses it instead.
    let sand = BlockId(4);
    harness.send(ClientToSim::Interact { origin: eye, dir: DOWN, action: Action::Place(sand), sneak: false });
    let msgs = harness.ticks(2);
    assert_eq!(last_snapshot(&msgs).target, Some(target));
    // Unless the player sneaks.
    harness.send(ClientToSim::Interact { origin: eye, dir: DOWN, action: Action::Place(sand), sneak: true });
    let msgs = harness.ticks(2);
    let on_top = last_snapshot(&msgs).target.unwrap();
    assert_eq!((on_top.pos, on_top.block), (target.pos.offset(0, 1, 0), sand));

    // The watch delivered the two events that involve the button, and not
    // the placing of the sand.
    let own = Cause::Mod { own: true };
    let expected = [
        ModEvent::BlockChanged { pos: target.pos, old: BlockId::AIR, new: button, cause: own },
        ModEvent::BlockUsed { player: 1, pos: target.pos, block: button },
    ];
    assert_eq!(*journal.borrow(), expected);
}
