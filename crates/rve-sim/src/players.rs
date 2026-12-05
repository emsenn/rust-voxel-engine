//! Players: joining and leaving, moving, reaching into the world, and the
//! snapshot each is sent at the end of a tick.

use std::collections::{BTreeMap, BTreeSet};

use bevy_ecs::prelude::*;
use rve_protocol::{
    BlockId, BlockPos, Vec3,
    client::{Action, ClientToSim, EntityState, PROTOCOL_VERSION, SimStats, SimToClient, Snapshot, Target},
};
use rve_voxel::{ChunkPos, raycast};
use serde::{Deserialize, Serialize};

use crate::{
    TICK_MILLIS,
    app::{App, Step},
    base::{
        BlockChanged, BlockUsed, Blocks, ChangeCause, ClientId, ClientLeft, Clock, FromClient, Outbox, PlayerJoined,
        PlayerLeft, Position, Stats,
    },
    bodies::Model,
    store::Archive,
    terrain::{Anchor, Anchors, Terrain},
};

/// How far a player can reach, in blocks.
const REACH: f32 = 12.0;
/// Which way a new player faces: north, and a little down at the ground.
const FIRST_LOOK: Vec3 = [0.0, -0.247, -0.969];

#[derive(Component)]
pub struct Player {
    pub client: ClientId,
    /// In chunks.
    pub view_radius: i32,
}

/// Direction a player faces.
#[derive(Component)]
pub struct Look(pub Vec3);

/// Where new players appear.
#[derive(Resource)]
pub struct SpawnPoint(pub Vec3);

/// Where each player was last seen, for when they come back. This is what
/// the records `player/<client>` hold.
#[derive(Resource, Default)]
pub struct LastSeen {
    poses: BTreeMap<ClientId, Pose>,
    /// Players whose record is older than what is known here.
    unsaved: BTreeSet<ClientId>,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Pose {
    pos: Vec3,
    dir: Vec3,
}

const RECORDS: &str = "player/";
const RECORD_VERSION: u8 = 1;

pub fn install(app: &mut App, spawn: Vec3) {
    app.world.insert_resource(SpawnPoint(spawn));
    app.world.init_resource::<LastSeen>();
    app.add_systems(Step::Input, (restore, leave, receive, anchor));
    app.add_systems(Step::Publish, (publish, save));
}

fn restore(mut archive: ResMut<Archive>, mut seen: ResMut<LastSeen>) {
    for (client, pose) in archive.take_all::<Pose>(RECORDS, RECORD_VERSION) {
        if let Ok(client) = client.parse() {
            seen.poses.insert(client, pose);
        }
    }
}

fn leave(
    mut commands: Commands,
    mut gone: MessageReader<ClientLeft>,
    mut left: MessageWriter<PlayerLeft>,
    mut seen: ResMut<LastSeen>,
    players: Query<(Entity, &Player, &Position, &Look)>,
) {
    for &ClientLeft(client) in gone.read() {
        for (entity, player, position, look) in &players {
            if player.client == client {
                seen.poses.insert(client, Pose { pos: position.0, dir: look.0 });
                seen.unsaved.insert(client);
                commands.entity(entity).despawn();
                left.write(PlayerLeft(client));
            }
        }
    }
}

fn save(mut archive: ResMut<Archive>, mut seen: ResMut<LastSeen>, players: Query<(&Player, &Position, &Look)>) {
    if !archive.due() {
        return;
    }
    let seen = &mut *seen;
    for (player, position, look) in &players {
        let pose = Pose { pos: position.0, dir: look.0 };
        if seen.poses.insert(player.client, pose) != Some(pose) {
            seen.unsaved.insert(player.client);
        }
    }
    for client in std::mem::take(&mut seen.unsaved) {
        archive.put(format!("{RECORDS}{client}"), RECORD_VERSION, &seen.poses[&client]);
    }
}

fn receive(
    mut commands: Commands,
    mut inbox: MessageReader<FromClient>,
    mut outbox: ResMut<Outbox>,
    mut terrain: ResMut<Terrain>,
    mut joined: MessageWriter<PlayerJoined>,
    mut changed: MessageWriter<BlockChanged>,
    mut used: MessageWriter<BlockUsed>,
    blocks: Res<Blocks>,
    spawn: Res<SpawnPoint>,
    seen: Res<LastSeen>,
    mut players: Query<(&Player, &mut Position, &mut Look)>,
) {
    // Players who joined in this batch are not in the query yet.
    let mut newcomers: Vec<ClientId> = Vec::new();
    for FromClient { client, msg } in inbox.read() {
        let client = *client;
        match *msg {
            ClientToSim::Hello { protocol, view_radius } => {
                if protocol != PROTOCOL_VERSION {
                    outbox.send(client, SimToClient::Refused { protocol: PROTOCOL_VERSION });
                    continue;
                }
                if newcomers.contains(&client) || players.iter().any(|(p, ..)| p.client == client) {
                    continue;
                }
                newcomers.push(client);
                let view_radius = i32::from(view_radius).clamp(2, 16);
                // Someone who has been here before is put back where they were.
                let pose = seen.poses.get(&client).copied().unwrap_or(Pose { pos: spawn.0, dir: FIRST_LOOK });
                commands.spawn((Player { client, view_radius }, Position(pose.pos), Look(pose.dir)));
                joined.write(PlayerJoined(client));
                outbox.send(
                    client,
                    SimToClient::Welcome {
                        protocol: PROTOCOL_VERSION,
                        player: client,
                        spawn: pose.pos,
                        dir: pose.dir,
                        tick_millis: TICK_MILLIS,
                    },
                );
                outbox.send(client, SimToClient::Registry { blocks: blocks.registry.defs().to_vec() });
                // The newcomer has no geometry yet.
                terrain.show_again();
            }
            ClientToSim::Pose { pos, dir } => {
                if !pos.iter().chain(&dir).all(|v| v.is_finite()) {
                    continue;
                }
                for (player, mut position, mut look) in &mut players {
                    if player.client == client {
                        position.0 = pos;
                        look.0 = dir;
                    }
                }
            }
            ClientToSim::Interact { origin, dir, action, sneak } => {
                let registry = &blocks.registry;
                let solid = |p| terrain.voxels.block(p).is_some_and(|b| registry.is_solid(b));
                let Some(hit) = raycast(origin, dir, REACH, solid) else { continue };
                let target = terrain.voxels.block(hit.pos).unwrap_or(BlockId::AIR);
                if matches!(action, Action::Place(_))
                    && !sneak
                    && registry.get(target).is_some_and(|def| def.interactive)
                {
                    used.write(BlockUsed { player: client, pos: hit.pos, block: target });
                    continue;
                }
                let (pos, block) = match action {
                    Action::Break => (hit.pos, BlockId::AIR),
                    Action::Place(block) if hit.previous != hit.pos && registry.contains(block) => {
                        (hit.previous, block)
                    }
                    Action::Place(_) => continue,
                };
                if let Some(old) = terrain.set_block(pos, block)
                    && old != block
                {
                    changed.write(BlockChanged { pos, old, new: block, cause: ChangeCause::Player(client) });
                }
            }
            _ => {}
        }
    }
}

/// Keeps the world loaded around each player.
fn anchor(players: Query<(&Player, &Position)>, mut anchors: ResMut<Anchors>) {
    anchors.0.extend(
        players
            .iter()
            .map(|(player, pos)| Anchor::view(ChunkPos::containing(BlockPos::containing(pos.0)), player.view_radius)),
    );
}

fn publish(
    clock: Res<Clock>,
    blocks: Res<Blocks>,
    terrain: Res<Terrain>,
    mut stats: ResMut<Stats>,
    mut outbox: ResMut<Outbox>,
    players: Query<(&Player, &Position, &Look)>,
    models: Query<(Entity, &Position, &Model)>,
) {
    let entities: Vec<EntityState> = models
        .iter()
        .map(|(entity, position, model)| EntityState {
            id: entity.to_bits(),
            pos: position.0,
            scale: model.scale,
            block: model.block,
        })
        .collect();
    stats.entities = entities.len() as u32;
    let sim_stats = SimStats {
        chunks_loaded: terrain.voxels.len() as u32,
        chunks_pending: (terrain.pending.len() + terrain.meshing) as u32,
        entities: stats.entities,
        mods: stats.mods,
        machines: stats.machines,
        tick_micros: stats.tick_micros,
        step_micros: stats.step_micros,
    };
    for (player, position, look) in &players {
        let registry = &blocks.registry;
        let solid = |p| terrain.voxels.block(p).is_some_and(|b| registry.is_solid(b));
        let target = raycast(position.0, look.0, REACH, solid)
            .map(|hit| Target { pos: hit.pos, block: terrain.voxels.block(hit.pos).unwrap_or(BlockId::AIR) });
        let snapshot = Snapshot { tick: clock.tick, entities: entities.clone(), target, stats: sim_stats };
        outbox.send(player.client, SimToClient::Snapshot(snapshot));
    }
}
