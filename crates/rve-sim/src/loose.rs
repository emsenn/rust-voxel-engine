//! Gravity for blocks that [fall](rve_protocol::BlockDef::falls), such as
//! sand and gravel.

use std::collections::VecDeque;

use bevy_ecs::prelude::*;
use rve_protocol::{BlockId, BlockPos};

use crate::{
    app::{App, Step},
    base::{BlockChanged, Blocks, ChangeCause},
    terrain::Terrain,
};

/// Loose blocks allowed to drop in one tick.
const MAX_FALLS_PER_TICK: usize = 64;

/// Positions where a loose block may have lost its footing.
#[derive(Resource, Default)]
pub struct Unsettled(VecDeque<BlockPos>);

pub fn install(app: &mut App) {
    app.world.init_resource::<Unsettled>();
    app.add_systems(Step::Blocks, (disturb, settle));
}

/// Notes where the ground changed, for [`settle`] to look at.
fn disturb(mut changed: MessageReader<BlockChanged>, mut unsettled: ResMut<Unsettled>) {
    for change in changed.read() {
        unsettled.0.push_back(change.pos);
        unsettled.0.push_back(change.pos.offset(0, 1, 0));
    }
}

/// A loose block with nothing solid beneath it drops to the first footing
/// below. The block above it is looked at in the next tick, so a column
/// comes down one block per tick.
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
