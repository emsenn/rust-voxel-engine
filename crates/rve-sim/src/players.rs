//! Players: joining and leaving, moving, reaching into the world, and the
//! snapshot each is sent at the end of a tick.

use bevy_ecs::prelude::*;
use rve_protocol::{
    BlockId, BlockPos, Vec3,
    client::{Action, ClientToSim, EntityState, PROTOCOL_VERSION, SimStats, SimToClient, Snapshot, Target},
};
use rve_voxel::{ChunkPos, raycast};

use crate::{
    TICK_MILLIS,
    app::{App, Step},
    base::{
        BlockChanged, BlockUsed, Blocks, ChangeCause, ClientId, ClientLeft, Clock, FromClient, Outbox, PlayerJoined,
        PlayerLeft, Position, Stats,
    },
    bodies::Model,
    terrain::{Anchor, Anchors, Terrain},
};

/// How far a player can reach, in blocks.
const REACH: f32 = 12.0;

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

pub fn install(app: &mut App, spawn: Vec3) {
    app.world.insert_resource(SpawnPoint(spawn));
    app.add_systems(Step::Input, (leave, receive, anchor));
    app.add_systems(Step::Publish, publish);
}

fn leave(
    mut commands: Commands,
    mut gone: MessageReader<ClientLeft>,
    mut left: MessageWriter<PlayerLeft>,
    players: Query<(Entity, &Player)>,
) {
    for &ClientLeft(client) in gone.read() {
        for (entity, player) in &players {
            if player.client == client {
                commands.entity(entity).despawn();
                left.write(PlayerLeft(client));
            }
        }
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
                commands.spawn((Player { client, view_radius }, Position(spawn.0), Look([0.0, 0.0, -1.0])));
                joined.write(PlayerJoined(client));
                outbox.send(
                    client,
                    SimToClient::Welcome {
                        protocol: PROTOCOL_VERSION,
                        player: client,
                        spawn: spawn.0,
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
    anchors.0.extend(players.iter().map(|(player, pos)| Anchor {
        chunk: ChunkPos::containing(BlockPos::containing(pos.0)),
        view_radius: player.view_radius,
    }));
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
        chunks_pending: (terrain.generating.len() + terrain.meshing) as u32,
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
