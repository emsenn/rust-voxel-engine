//! A world outlives the simulation that ran it: what was built, where the
//! player stood, what machines and mods remembered.

mod common;

use common::*;
use rve_protocol::{
    BlockDef, BlockId, Bytes, LogLevel,
    client::{Action, ClientToSim, MachineInput, SimToClient},
    modabi::{ModCall, ModCommand, ModEvent, ModReply, Topics},
};
use rve_sim::{NoMods, store::Shelf};
use rve_voxel::core;

#[test]
fn a_world_is_as_it_was_left() {
    let shelf = Shelf::default();
    let mut player = Player::of(Harness::on(&shelf, NoMods));
    assert!(shelf.is_empty(), "nothing is written before a save is due");
    player.place(core::GRANITE);
    let wall = player.ground.offset(0, 1, 0);
    player.click(3.0, Action::Break, false);
    player.below(); // tells the simulation where the player stands
    let eye = player.eye;
    let tick = last_snapshot(&player.harness.ticks(1)).tick;
    player.harness.save();
    assert!(shelf.keys().iter().any(|key| key.starts_with("chunk/")), "{:?}", shelf.keys());
    drop(player);

    // Another simulation, another day: the same world.
    let mut harness = Harness::on(&shelf, NoMods);
    let msgs = harness.settle();
    assert_eq!(spawn_point(&msgs), eye, "the player is back where they stood");
    assert!(last_snapshot(&msgs).tick > tick, "time went on from where it stopped");
    let mut player = Player { harness, eye, ground: wall.offset(0, -1, 0) };
    assert_eq!(player.below(), (wall, core::GRANITE));
    player.eye[0] += 3.0;
    assert_eq!(player.below().0, wall.offset(3, -2, 0), "the hole is still there");
}

#[test]
fn nothing_is_kept_without_a_store() {
    let mut player = Player::new(NoMods);
    player.place(core::GRANITE);
    let msgs = player.harness.save();
    assert!(msgs.iter().all(|msg| !matches!(msg, SimToClient::Log { level: LogLevel::Error, .. })));
}

#[test]
fn machines_keep_their_disks_and_turtles_their_cargo() {
    let shelf = Shelf::default();
    let mut player = Player::of(Harness::on(&shelf, NoMods));
    player.place(core::TURTLE);
    let mut terminal = player.open(0.0);
    terminal.enter(&mut player, "(fs/write \"/notes.txt\" \"remember the tin\")");
    terminal.enter(&mut player, "label Digger");
    assert_eq!(terminal.enter(&mut player, "(turtle/dig :down)"), format!("{:?}", "core:grass"));
    assert_eq!(terminal.enter(&mut player, "(turtle/down)"), "true");
    assert_eq!(terminal.enter(&mut player, "(turtle/right)"), ":east");
    let id = terminal.machine;
    let ground = player.ground;
    let eye = player.eye;
    player.harness.save();
    drop(player);

    let mut harness = Harness::on(&shelf, NoMods);
    harness.settle();
    assert_eq!(last_snapshot(&harness.ticks(1)).stats.machines, 1);
    let mut player = Player { harness, eye, ground };
    // The turtle is where it dug itself in, one block down.
    assert_eq!(player.below(), (ground, core::TURTLE));
    let mut terminal = player.open(0.0);
    assert_eq!(terminal.machine, id);
    assert_eq!(terminal.screen.label, "Digger");
    assert_eq!(terminal.enter(&mut player, "(fs/read \"/notes.txt\")"), format!("{:?}", "remember the tin"));
    assert_eq!(terminal.enter(&mut player, "(turtle/inventory)"), "{\"core:grass\" 1}");
    assert_eq!(terminal.enter(&mut player, "(turtle/facing)"), ":east");

    // A machine made now does not get the old one's number.
    player.eye[0] += 2.0;
    player.place(core::COMPUTER);
    let other = player.open(0.0);
    assert!(other.machine > id);

    // Breaking a machine removes it from the saved world too.
    player.click(0.0, Action::Break, false);
    player.harness.save();
    assert_eq!(shelf.keys().iter().filter(|key| key.starts_with("machine/")).count(), 1);
}

/// Counts the times it has been started, in its storage.
fn counter() -> Handler {
    Box::new(|event, api| {
        if let ModEvent::Start { .. } = event {
            let ModReply::Bytes(value) = api.call(ModCall::StorageGet { key: "starts".into() }) else { panic!() };
            let starts = value.map_or(0, |bytes| bytes.0[0]) + 1;
            api.send(ModCommand::StorageSet { key: "starts".into(), value: Some(Bytes(vec![starts])) });
            api.send(ModCommand::Announce { text: format!("start {starts}") });
        }
        Ok(())
    })
}

#[test]
fn mods_get_their_storage_back() {
    let shelf = Shelf::default();
    for visit in 1..=3 {
        let mut harness = Harness::on(&shelf, Natives::default().with("counter", counter));
        harness.load("counter", "storage chat");
        let msgs = harness.ticks(3);
        assert_eq!(announcements(&msgs), [format!("start {visit}")]);
        harness.save();
    }
}

/// Registers a block type and puts one above the ground.
fn gem() -> Handler {
    let mut placed = false;
    Box::new(move |event, api| {
        if let ModEvent::Start { .. } = event {
            api.send(ModCommand::Subscribe(Topics::TICK));
        }
        if let ModEvent::Tick { .. } = event
            && !placed
            && let Some(spot) = api.spot_above_ground()
        {
            let ModReply::Block(block) = api.call(ModCall::RegisterBlock(BlockDef::new("gem:ruby", [200, 20, 40])))
            else {
                panic!()
            };
            api.send(ModCommand::SetBlock { pos: spot, block });
            placed = true;
        }
        Ok(())
    })
}

/// Registers a block type, and so takes the next free id.
fn filler() -> Handler {
    Box::new(|event, api| {
        if let ModEvent::Start { .. } = event {
            api.call(ModCall::RegisterBlock(BlockDef::new("filler:stuff", [1, 2, 3])));
        }
        Ok(())
    })
}

fn natives() -> Natives {
    Natives::default().with("gem", gem).with("filler", filler)
}

#[test]
fn saved_terrain_names_its_blocks() {
    let shelf = Shelf::default();
    let mut harness = Harness::on(&shelf, natives());
    harness.load("gem", "blocks world players");
    let mut msgs = harness.settle();
    msgs.extend(harness.ticks(3));
    let ruby = block_named(&msgs, "gem:ruby").expect("registered");
    let spawn = spawn_point(&msgs);
    let (_, target) = harness.look_down(spawn);
    assert_eq!(target.block, ruby);
    harness.save();
    drop(harness);

    // Without its mod, the block is still there under its own name.
    let mut harness = Harness::on(&shelf, natives());
    let mut msgs = harness.settle();
    let (_, target) = harness.look_down(spawn);
    msgs.extend(harness.ticks(1));
    assert_eq!(block_named(&msgs, "gem:ruby"), Some(target.block));
    assert_eq!(target.pos, last_target(&msgs));
    drop(harness);

    // With another mod loaded first, the ids are dealt differently, and
    // the terrain follows the names.
    let mut harness = Harness::on(&shelf, natives());
    harness.load("filler", "blocks");
    harness.ticks(2);
    harness.load("gem", "blocks world players");
    let mut msgs = harness.settle();
    let (_, target) = harness.look_down(spawn);
    msgs.extend(harness.ticks(1));
    let now = block_named(&msgs, "gem:ruby").expect("registered again");
    assert_ne!(now, ruby, "the test means to shift the ids");
    assert_eq!(target.block, now);
}

fn last_target(msgs: &[SimToClient]) -> rve_protocol::BlockPos {
    last_snapshot(msgs).target.expect("looking at something").pos
}

#[test]
fn terrain_left_behind_is_put_away_and_fetched_again() {
    let shelf = Shelf::default();
    let mut player = Player::of(Harness::on(&shelf, NoMods));
    player.place(core::GRANITE);
    let wall = player.ground.offset(0, 1, 0);
    let home = player.eye;
    let loaded = last_snapshot(&player.harness.ticks(1)).stats.chunks_loaded;

    // Far away, the edited chunk is not needed. It goes to the store, not
    // to waste.
    let far = [home[0] + 2000.0, home[1], home[2]];
    player.harness.send(ClientToSim::Pose { pos: far, dir: DOWN });
    player.harness.settle();
    player.harness.ticks(40);
    assert!(shelf.keys().iter().any(|key| key.starts_with("chunk/")), "{:?}", shelf.keys());
    let now = last_snapshot(&player.harness.ticks(1)).stats.chunks_loaded;
    assert!(now <= loaded, "{now} chunks in memory after leaving, {loaded} before");

    player.harness.send(ClientToSim::Pose { pos: home, dir: DOWN });
    player.harness.settle();
    assert_eq!(player.below(), (wall, core::GRANITE));
}

#[test]
fn a_damaged_save_costs_what_was_damaged_and_no_more() {
    let shelf = Shelf::default();
    let mut player = Player::of(Harness::on(&shelf, NoMods));
    player.place(core::COMPUTER);
    player.below();
    player.harness.save();
    let (eye, ground) = (player.eye, player.ground);
    drop(player);

    for key in shelf.keys() {
        if key.starts_with("chunk/") || key.starts_with("machine/") || key == "world" {
            shelf.set(&key, vec![1, 0xff, 0xff, 0xff]);
        }
    }
    shelf.set("chunk/not/a/place", vec![1]);
    shelf.set("machine/nine", vec![1]);
    shelf.set("mystery", vec![7; 100]);

    // The world starts, made anew where it could not be read.
    let mut harness = Harness::on(&shelf, NoMods);
    let msgs = harness.settle();
    assert_eq!(spawn_point(&msgs), eye, "the player's record was not damaged");
    assert!(msgs.iter().any(|msg| matches!(msg, SimToClient::Log { source, .. } if source == "store")));
    let mut player = Player { harness, eye, ground };
    assert_eq!(player.below().0, ground);
    assert_eq!(last_snapshot(&player.harness.ticks(1)).stats.machines, 0);
}

#[test]
fn a_store_that_fails_is_reported_and_survived() {
    let mut player = Player::of(Harness::on_broken_store(NoMods));
    player.place(core::GRANITE);
    let msgs = player.harness.save();
    let msgs = [msgs, player.harness.ticks(1)].concat();
    let complaint = msgs.iter().find_map(|msg| match msg {
        SimToClient::Log { source, level: LogLevel::Error, text } if source == "store" => Some(text.as_str()),
        _ => None,
    });
    assert!(complaint.is_some_and(|text| text.contains("the disk is full")), "{complaint:?}");
    assert_eq!(player.below().1, core::GRANITE);
}

#[test]
fn a_client_from_another_build_is_refused() {
    let mut harness = Harness::new(NoMods);
    harness.settle();
    // A second client, speaking an older protocol.
    let seen = harness.connect(2);
    harness.send_as(2, ClientToSim::Hello { protocol: 1, view_radius: 4 });
    harness.ticks(2);
    let seen = seen.borrow();
    assert!(
        matches!(seen[..], [SimToClient::Refused { protocol }] if protocol == rve_protocol::client::PROTOCOL_VERSION)
    );
    let _ = (BlockId::AIR, MachineInput::Close);
}
