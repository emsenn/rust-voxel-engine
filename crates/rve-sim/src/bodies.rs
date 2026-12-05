//! Physical entities: things that move, bounce and expire.

use bevy_ecs::prelude::*;
use rve_protocol::{BlockId, BlockPos, Vec3, modabi::SpawnEntity};

use crate::{
    TICK_MILLIS,
    app::{App, Step},
    base::{Blocks, ModId, Position, Stats},
    terrain::Terrain,
};

const TICK_SECONDS: f32 = TICK_MILLIS as f32 / 1000.0;
const MAX_ENTITIES: u32 = 20_000;
const MAX_LIFETIME: u32 = 20 * 60 * 5;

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

/// An entity's lifetime ran out.
#[derive(Message, Clone, Copy)]
pub struct EntityExpired {
    pub owner: ModId,
    pub tag: u32,
    pub pos: Vec3,
    pub vel: Vec3,
}

/// Entities waiting to be created, queued by whoever wants them.
#[derive(Resource, Default)]
pub struct Spawns(pub Vec<(ModId, SpawnEntity)>);

pub fn install(app: &mut App) {
    app.world.init_resource::<Spawns>();
    app.add_message::<EntityExpired>();
    app.add_systems(Step::Bodies, (spawn, physics, lifetimes));
}

fn spawn(mut commands: Commands, mut queued: ResMut<Spawns>, stats: Res<Stats>) {
    let mut entities = stats.entities;
    for (module, spawn) in queued.0.drain(..) {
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
