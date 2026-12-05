//! Game state and the systems that advance it.

use bevy_ecs::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use rve_protocol::{
    BlockId, BlockPos, Vec3,
    client::{Action, ClientToSim, EntityState, SimStats, SimToClient, Snapshot, Target},
    modabi::SpawnEntity,
};
use rve_voxel::{BlockRegistry, ChunkPos, PaddedChunk, VoxelWorld, raycast};

use crate::{ClientId, TICK_MILLIS, machines, machines::Machines};

const TICK_SECONDS: f32 = TICK_MILLIS as f32 / 1000.0;
/// How far a player can reach, in blocks.
const REACH: f32 = 12.0;
/// Chunk layers kept loaded above and below a player.
const VERTICAL_RADIUS: i32 = 3;
/// Bounds on jobs handed to the worker actors at once. Low enough that a
/// player who moves is not stuck behind a queue of stale work.
const MAX_GENERATING: usize = 32;
const MAX_MESHING: usize = 12;
/// Ticks between sweeps for chunks nobody is near.
const UNLOAD_INTERVAL: u64 = 20;
const MAX_ENTITIES: u32 = 20_000;
const MAX_LIFETIME: u32 = 20 * 60 * 5;
/// Loose blocks allowed to drop in one tick.
const MAX_FALLS_PER_TICK: usize = 64;

/// Identifies one loaded instance of a mod.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ModId(pub u32);

// ---------------------------------------------------------------- components

#[derive(Component)]
pub struct Player {
    pub client: ClientId,
    /// In chunks.
    pub view_radius: i32,
}

#[derive(Component)]
pub struct Position(pub Vec3);

/// Direction a player faces.
#[derive(Component)]
pub struct Look(pub Vec3);

/// Blocks per second.
#[derive(Component)]
pub struct Velocity(pub Vec3);

/// Downward acceleration, blocks per second squared.
#[derive(Component)]
pub struct Gravity(pub f32);

/// Ticks left before the entity is removed.
#[derive(Component)]
pub struct Lifetime(pub u32);

/// Makes an entity visible: a cube coloured like a block.
#[derive(Component)]
pub struct Model {
    pub block: BlockId,
    pub scale: f32,
}

/// The mod that spawned an entity, and the tag it chose.
#[derive(Component)]
pub struct Owner {
    pub module: ModId,
    pub tag: u32,
}

// ----------------------------------------------------------------- resources

#[derive(Resource, Default)]
pub struct Clock {
    pub tick: u64,
}

#[derive(Default)]
pub struct ChunkMeta {
    /// Bumped whenever the chunk's mesh may have changed.
    pub revision: u32,
    /// Revision of the newest mesh built or being built.
    pub meshed: Option<u32>,
    pub meshing: bool,
    /// Whether clients currently hold geometry for the chunk.
    pub shown: bool,
    /// Whether the chunk differs from what the generator produces.
    pub modified: bool,
}

#[derive(Resource, Default)]
pub struct Terrain {
    pub voxels: VoxelWorld,
    pub meta: FxHashMap<ChunkPos, ChunkMeta>,
    pub generating: FxHashSet<ChunkPos>,
    pub meshing: usize,
}

impl Terrain {
    /// Replaces a block and schedules the affected chunks for remeshing.
    /// Returns the previous block, or `None` if the position is not loaded.
    pub fn set_block(&mut self, pos: BlockPos, block: BlockId) -> Option<BlockId> {
        let old = self.voxels.set_block(pos, block)?;
        if old == block {
            return Some(old);
        }
        let home = ChunkPos::containing(pos);
        if let Some(meta) = self.meta.get_mut(&home) {
            meta.modified = true;
        }
        // A block on a chunk's border also shapes the faces and shading of
        // the chunks it touches.
        let mut touched = [home; 27];
        let mut count = 0;
        for i in 0..27 {
            let chunk = ChunkPos::containing(pos.offset(i % 3 - 1, i / 3 % 3 - 1, i / 9 - 1));
            if !touched[..count].contains(&chunk) {
                touched[count] = chunk;
                count += 1;
            }
        }
        for chunk in &touched[..count] {
            if let Some(meta) = self.meta.get_mut(chunk) {
                meta.revision += 1;
            }
        }
        Some(old)
    }

    /// Height of the highest solid block in a loaded column.
    pub fn surface_height(&self, registry: &BlockRegistry, x: i32, z: i32) -> Option<i32> {
        let mut loaded = false;
        for y in (-128..256).rev() {
            match self.voxels.block(BlockPos::new(x, y, z)) {
                Some(block) if registry.is_solid(block) => return Some(y),
                Some(_) => loaded = true,
                // Below the loaded part of the column there is nothing to find.
                None if loaded => return None,
                None => {}
            }
        }
        None
    }
}

#[derive(Resource)]
pub struct Blocks {
    pub registry: BlockRegistry,
    /// The table changed since it was last published.
    pub dirty: bool,
    /// An existing definition changed, so existing meshes are stale.
    pub redefined: bool,
}

/// What reached the simulation since the last tick.
pub enum Input {
    Left(ClientId),
    Message(ClientId, ClientToSim),
}

#[derive(Resource, Default)]
pub struct Inbox(pub Vec<Input>);

/// Everything the tick wants sent. The actor shell delivers it afterwards.
#[derive(Resource, Default)]
pub struct Outbox {
    /// `None` addresses every client.
    pub clients: Vec<(Option<ClientId>, SimToClient)>,
    pub generate: Vec<ChunkPos>,
    pub mesh: Vec<(ChunkPos, u32, PaddedChunk)>,
    pub registry: Option<Vec<rve_protocol::BlockDef>>,
}

impl Outbox {
    pub fn broadcast(&mut self, msg: SimToClient) {
        self.clients.push((None, msg));
    }
}

pub enum ModRequest {
    Load { wasm: Vec<u8> },
    Unload { id: String },
}

#[derive(Resource, Default)]
pub struct ModRequests(pub Vec<ModRequest>);

/// A change to the world asked for by a mod.
pub enum WorldCommand {
    SetBlock { pos: BlockPos, block: BlockId },
    Spawn(SpawnEntity),
}

/// World-changing commands queued by mods during the mod phase.
#[derive(Resource, Default)]
pub struct ModCommands(pub Vec<(ModId, WorldCommand)>);

/// Things that happened which mods may want to hear about.
pub enum WorldEvent {
    BlockChanged(BlockChanged),
    BlockUsed(BlockUsed),
    EntityExpired(EntityExpired),
    PlayerJoined(u32),
    PlayerLeft(u32),
}

#[derive(Resource, Default)]
pub struct ModEvents(pub Vec<WorldEvent>);

#[derive(Resource, Default)]
pub struct Stats {
    pub entities: u32,
    pub mods: u32,
    pub machines: u32,
    pub tick_micros: u32,
}

/// Positions where a loose block may have lost its footing.
#[derive(Resource, Default)]
pub struct Unsettled(std::collections::VecDeque<BlockPos>);

// ------------------------------------------------------------------ messages

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChangeCause {
    Player(u32),
    Mod(ModId),
    /// The machine with this id.
    Machine(u64),
    /// The world's own rules, such as gravity.
    Engine,
}

#[derive(Message, Clone, Copy)]
pub struct BlockChanged {
    pub pos: BlockPos,
    pub old: BlockId,
    pub new: BlockId,
    pub cause: ChangeCause,
}

/// A player used an interactive block.
#[derive(Message, Clone, Copy)]
pub struct BlockUsed {
    pub player: u32,
    pub pos: BlockPos,
    pub block: BlockId,
}

#[derive(Message, Clone, Copy)]
pub struct EntityExpired {
    pub owner: ModId,
    pub tag: u32,
    pub pos: Vec3,
    pub vel: Vec3,
}

// ------------------------------------------------------------------- systems

pub fn input_schedule() -> Schedule {
    let mut schedule = Schedule::default();
    schedule.add_systems((receive_clients, route_events).chain());
    schedule
}

pub fn simulate_schedule() -> Schedule {
    let mut schedule = Schedule::default();
    schedule.add_systems(
        (
            apply_mod_commands,
            machines::sync,
            machines::run,
            disturb,
            settle,
            physics,
            lifetimes,
            stream_chunks,
            publish,
        )
            .chain(),
    );
    schedule
}

fn receive_clients(
    mut commands: Commands,
    mut inbox: ResMut<Inbox>,
    mut outbox: ResMut<Outbox>,
    mut terrain: ResMut<Terrain>,
    mut mod_requests: ResMut<ModRequests>,
    mut mod_events: ResMut<ModEvents>,
    mut machines: ResMut<Machines>,
    mut changed: MessageWriter<BlockChanged>,
    mut used: MessageWriter<BlockUsed>,
    blocks: Res<Blocks>,
    spawn: Res<SpawnPoint>,
    mut players: Query<(Entity, &Player, &mut Position, &mut Look)>,
) {
    for input in inbox.0.drain(..) {
        match input {
            Input::Left(client) => {
                machines.disconnect(client);
                for (entity, player, ..) in &players {
                    if player.client == client {
                        commands.entity(entity).despawn();
                        mod_events.0.push(WorldEvent::PlayerLeft(client));
                    }
                }
            }
            Input::Message(client, ClientToSim::Hello { view_radius }) => {
                if players.iter().any(|(_, p, ..)| p.client == client) {
                    continue;
                }
                let view_radius = i32::from(view_radius).clamp(2, 16);
                commands.spawn((Player { client, view_radius }, Position(spawn.0), Look([0.0, 0.0, -1.0])));
                mod_events.0.push(WorldEvent::PlayerJoined(client));
                outbox.clients.push((
                    Some(client),
                    SimToClient::Welcome { player: client, spawn: spawn.0, tick_millis: TICK_MILLIS },
                ));
                outbox.clients.push((Some(client), SimToClient::Registry { blocks: blocks.registry.defs().to_vec() }));
                // The newcomer has no geometry yet; have everything rebuilt.
                for meta in terrain.meta.values_mut() {
                    meta.meshed = None;
                }
            }
            Input::Message(client, ClientToSim::Pose { pos, dir }) => {
                if !pos.iter().chain(&dir).all(|v| v.is_finite()) {
                    continue;
                }
                for (_, player, mut position, mut look) in &mut players {
                    if player.client == client {
                        position.0 = pos;
                        look.0 = dir;
                    }
                }
            }
            Input::Message(client, ClientToSim::Interact { origin, dir, action, sneak }) => {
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
            Input::Message(_, ClientToSim::LoadMod { wasm }) => {
                mod_requests.0.push(ModRequest::Load { wasm: wasm.0 });
            }
            Input::Message(_, ClientToSim::UnloadMod { id }) => {
                mod_requests.0.push(ModRequest::Unload { id });
            }
            Input::Message(client, ClientToSim::Machine { machine, input }) => {
                machines.queue_input(client, machine, input);
            }
        }
    }
}

/// Collects what happened since the last mod phase: the tail of the previous
/// tick and the input phase of this one.
fn route_events(
    mut changed: MessageReader<BlockChanged>,
    mut used: MessageReader<BlockUsed>,
    mut expired: MessageReader<EntityExpired>,
    mut mod_events: ResMut<ModEvents>,
) {
    mod_events.0.extend(changed.read().map(|e| WorldEvent::BlockChanged(*e)));
    mod_events.0.extend(used.read().map(|e| WorldEvent::BlockUsed(*e)));
    mod_events.0.extend(expired.read().map(|e| WorldEvent::EntityExpired(*e)));
}

fn apply_mod_commands(
    mut commands: Commands,
    mut queued: ResMut<ModCommands>,
    mut terrain: ResMut<Terrain>,
    mut changed: MessageWriter<BlockChanged>,
    blocks: Res<Blocks>,
    stats: Res<Stats>,
) {
    let mut entities = stats.entities;
    for (module, command) in queued.0.drain(..) {
        match command {
            WorldCommand::SetBlock { pos, block } => {
                if blocks.registry.contains(block)
                    && let Some(old) = terrain.set_block(pos, block)
                    && old != block
                {
                    changed.write(BlockChanged { pos, old, new: block, cause: ChangeCause::Mod(module) });
                }
            }
            WorldCommand::Spawn(spawn) => {
                let finite = spawn.pos.iter().chain(&spawn.vel).chain([&spawn.scale, &spawn.gravity]);
                if entities >= MAX_ENTITIES || !finite.into_iter().all(|v| v.is_finite()) {
                    continue;
                }
                entities += 1;
                commands.spawn((
                    Position(spawn.pos),
                    Velocity(spawn.vel),
                    Gravity(spawn.gravity),
                    Lifetime(spawn.lifetime.clamp(1, MAX_LIFETIME)),
                    Model { block: spawn.block, scale: spawn.scale.clamp(0.05, 4.0) },
                    Owner { module, tag: spawn.tag },
                ));
            }
        }
    }
}

/// Notes where the ground changed, for [`settle`] to look at.
fn disturb(mut changed: MessageReader<BlockChanged>, mut unsettled: ResMut<Unsettled>) {
    for change in changed.read() {
        unsettled.0.push_back(change.pos);
        unsettled.0.push_back(change.pos.offset(0, 1, 0));
    }
}

/// Gravity for blocks that [fall](rve_protocol::BlockDef::falls): one with
/// nothing solid beneath it drops to the first footing below. The block
/// above it is looked at in the next tick, so a column comes down one
/// block per tick.
fn settle(
    mut unsettled: ResMut<Unsettled>,
    mut terrain: ResMut<Terrain>,
    mut changed: MessageWriter<BlockChanged>,
    blocks: Res<Blocks>,
) {
    let registry = &blocks.registry;
    for _ in 0..MAX_FALLS_PER_TICK {
        let Some(pos) = unsettled.0.pop_front() else { break };
        let Some(block) = terrain.voxels.block(pos) else { continue };
        if !registry.get(block).is_some_and(|def| def.falls) {
            continue;
        }
        let mut rest = pos;
        // Unloaded ground counts as footing: nothing falls out of the world.
        while terrain.voxels.block(rest.offset(0, -1, 0)).is_some_and(|below| !registry.is_solid(below)) {
            rest = rest.offset(0, -1, 0);
        }
        if rest == pos {
            continue;
        }
        let displaced = terrain.set_block(rest, block).unwrap_or(BlockId::AIR);
        terrain.set_block(pos, BlockId::AIR);
        changed.write(BlockChanged { pos, old: block, new: BlockId::AIR, cause: ChangeCause::Engine });
        changed.write(BlockChanged { pos: rest, old: displaced, new: block, cause: ChangeCause::Engine });
    }
}

fn physics(
    mut bodies: Query<(&mut Position, &mut Velocity, Option<&Gravity>)>,
    terrain: Res<Terrain>,
    blocks: Res<Blocks>,
) {
    let solid = |p: Vec3| terrain.voxels.block(BlockPos::containing(p)).is_some_and(|b| blocks.registry.is_solid(b));
    for (mut position, mut velocity, gravity) in &mut bodies {
        if let Some(gravity) = gravity {
            velocity.0[1] -= gravity.0 * TICK_SECONDS;
        }
        // Move one axis at a time so a body slides along what it hits.
        for axis in 0..3 {
            let mut next = position.0;
            next[axis] += velocity.0[axis] * TICK_SECONDS;
            if solid(next) {
                velocity.0[axis] *= -0.4;
                if axis == 1 {
                    velocity.0[0] *= 0.7;
                    velocity.0[2] *= 0.7;
                }
            } else {
                position.0 = next;
            }
        }
    }
}

fn lifetimes(
    mut commands: Commands,
    mut expired: MessageWriter<EntityExpired>,
    mut mortals: Query<(Entity, &mut Lifetime, &Position, Option<&Velocity>, Option<&Owner>)>,
) {
    for (entity, mut lifetime, position, velocity, owner) in &mut mortals {
        lifetime.0 = lifetime.0.saturating_sub(1);
        if lifetime.0 > 0 {
            continue;
        }
        commands.entity(entity).despawn();
        if let Some(owner) = owner {
            expired.write(EntityExpired {
                owner: owner.module,
                tag: owner.tag,
                pos: position.0,
                vel: velocity.map_or([0.0; 3], |v| v.0),
            });
        }
    }
}

/// Decides which chunks to generate, mesh and forget, based on where the
/// players are.
fn stream_chunks(
    players: Query<(&Player, &Position)>,
    clock: Res<Clock>,
    mut terrain: ResMut<Terrain>,
    mut outbox: ResMut<Outbox>,
) {
    let terrain = &mut *terrain;
    let anchors: Vec<(ChunkPos, i32)> = players
        .iter()
        .map(|(player, pos)| (ChunkPos::containing(BlockPos::containing(pos.0)), player.view_radius))
        .collect();

    let mut to_generate: Vec<(i32, ChunkPos)> = Vec::new();
    // Chunks already on screen come first, so edits show up at once.
    let mut to_mesh: Vec<(bool, i32, ChunkPos)> = Vec::new();
    for &(center, radius) in &anchors {
        // Meshing a chunk needs its neighbours, so data extends one further.
        let reach = radius + 1;
        for dy in -VERTICAL_RADIUS - 1..=VERTICAL_RADIUS + 1 {
            for dz in -reach..=reach {
                for dx in -reach..=reach {
                    let flat = dx * dx + dz * dz;
                    if flat > reach * reach + reach {
                        continue;
                    }
                    let pos = center.offset(dx, dy, dz);
                    let distance = flat + 4 * dy * dy;
                    let Some(meta) = terrain.meta.get(&pos) else {
                        if !terrain.generating.contains(&pos) {
                            to_generate.push((distance, pos));
                        }
                        continue;
                    };
                    let visible = flat <= radius * radius + radius && dy.abs() <= VERTICAL_RADIUS;
                    if visible && !meta.meshing && meta.meshed != Some(meta.revision) {
                        to_mesh.push((!meta.shown, distance, pos));
                    }
                }
            }
        }
    }

    to_generate.sort_unstable_by_key(|(distance, pos)| (*distance, pos.to_array()));
    to_generate.dedup_by_key(|(_, pos)| *pos);
    for (_, pos) in to_generate {
        if terrain.generating.len() >= MAX_GENERATING {
            break;
        }
        if terrain.generating.insert(pos) {
            outbox.generate.push(pos);
        }
    }

    to_mesh.sort_unstable_by_key(|(fresh, distance, pos)| (*fresh, *distance, pos.to_array()));
    for (_, _, pos) in to_mesh {
        if terrain.meshing >= MAX_MESHING {
            break;
        }
        let revision = terrain.meta[&pos].revision;
        if terrain.meta[&pos].meshed == Some(revision) {
            continue; // listed twice, by two players
        }
        if mesh_is_empty(&terrain.voxels, pos) {
            let meta = terrain.meta.get_mut(&pos).expect("listed above");
            meta.meshed = Some(revision);
            if std::mem::take(&mut meta.shown) {
                outbox.broadcast(SimToClient::ChunkMesh { pos: pos.to_array(), vertices: Default::default() });
            }
        } else if let Some(chunk) = terrain.voxels.padded(pos) {
            let meta = terrain.meta.get_mut(&pos).expect("listed above");
            meta.meshed = Some(revision);
            meta.meshing = true;
            terrain.meshing += 1;
            outbox.mesh.push((pos, revision, chunk));
        }
    }

    if clock.tick.is_multiple_of(UNLOAD_INTERVAL) && !anchors.is_empty() {
        let wanted = |pos: ChunkPos| {
            anchors.iter().any(|&(center, radius)| {
                let (dx, dy, dz) = (pos.x - center.x, pos.y - center.y, pos.z - center.z);
                let reach = radius + 3;
                dx * dx + dz * dz <= reach * reach && dy.abs() <= VERTICAL_RADIUS + 3
            })
        };
        let stale: Vec<ChunkPos> = terrain.meta.keys().copied().filter(|pos| !wanted(*pos)).collect();
        for pos in stale {
            let meta = terrain.meta.get_mut(&pos).expect("just listed");
            if std::mem::take(&mut meta.shown) {
                outbox.broadcast(SimToClient::ChunkUnload { pos: pos.to_array() });
            }
            meta.meshed = None;
            // Edited chunks stay in memory until there is a save file to
            // put them in; untouched ones can simply be generated again.
            if !meta.modified && !meta.meshing {
                terrain.meta.remove(&pos);
                terrain.voxels.remove(pos);
            }
        }
    }
}

/// Cheap test for chunks whose mesh is certainly empty, to avoid copying
/// them for the mesher: all air, or solid and surrounded by solid.
fn mesh_is_empty(voxels: &VoxelWorld, pos: ChunkPos) -> bool {
    let uniform = |p: ChunkPos| voxels.chunk(p).and_then(|c| c.uniform());
    match uniform(pos) {
        Some(block) if block.is_air() => true,
        Some(_) => [(1, 0, 0), (-1, 0, 0), (0, 1, 0), (0, -1, 0), (0, 0, 1), (0, 0, -1)]
            .into_iter()
            .all(|(dx, dy, dz)| uniform(pos.offset(dx, dy, dz)).is_some_and(|b| !b.is_air())),
        None => false,
    }
}

fn publish(
    clock: Res<Clock>,
    mut blocks: ResMut<Blocks>,
    mut terrain: ResMut<Terrain>,
    mut stats: ResMut<Stats>,
    mut outbox: ResMut<Outbox>,
    players: Query<(&Player, &Position, &Look)>,
    models: Query<(Entity, &Position, &Model)>,
) {
    if std::mem::take(&mut blocks.dirty) {
        let defs = blocks.registry.defs().to_vec();
        outbox.broadcast(SimToClient::Registry { blocks: defs.clone() });
        outbox.registry = Some(defs);
        if std::mem::take(&mut blocks.redefined) {
            for meta in terrain.meta.values_mut() {
                meta.revision += 1;
            }
        }
    }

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
    };
    for (player, position, look) in &players {
        let registry = &blocks.registry;
        let solid = |p| terrain.voxels.block(p).is_some_and(|b| registry.is_solid(b));
        let target = raycast(position.0, look.0, REACH, solid)
            .map(|hit| Target { pos: hit.pos, block: terrain.voxels.block(hit.pos).unwrap_or(BlockId::AIR) });
        let snapshot = Snapshot { tick: clock.tick, entities: entities.clone(), target, stats: sim_stats };
        outbox.clients.push((Some(player.client), SimToClient::Snapshot(snapshot)));
    }
}

/// Where new players appear.
#[derive(Resource)]
pub struct SpawnPoint(pub Vec3);
