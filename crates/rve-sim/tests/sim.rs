//! Drives the simulation the way a client does: only through messages.

mod common;

use common::*;
use rve_protocol::{
    BlockId,
    client::{Action, ClientToSim, SimToClient},
};
use rve_sim::NoMods;
use rve_voxel::{ChunkPos, mesh::QUAD_SIZE};

#[test]
fn terrain_streams_to_a_new_client() {
    let mut harness = Harness::new(NoMods);
    let msgs = harness.settle();

    assert!(matches!(msgs[0], SimToClient::Welcome { player: 1, .. }));
    assert!(matches!(&msgs[1], SimToClient::Registry { blocks } if blocks[1].name == "core:stone"));
    let meshes: Vec<_> = msgs
        .iter()
        .filter_map(|m| match m {
            SimToClient::ChunkMesh { pos, vertices } => Some((pos, &vertices.0)),
            _ => None,
        })
        .collect();
    assert!(meshes.len() > 4, "only {} meshes", meshes.len());
    assert!(meshes.iter().all(|(_, v)| !v.is_empty() && v.len() % QUAD_SIZE == 0));
    let mut positions: Vec<_> = meshes.iter().map(|(pos, _)| **pos).collect();
    positions.sort_unstable();
    positions.dedup();
    assert_eq!(positions.len(), meshes.len(), "a chunk was meshed twice without changing");
    assert!(last_snapshot(&msgs).stats.chunks_loaded > 100);

    // Nothing more to do: a settled world sends snapshots and nothing else.
    let idle = harness.ticks(10);
    assert_eq!(idle.len(), 10);
    assert!(idle.iter().all(|m| snapshot(m).is_some()));
}

#[test]
fn breaking_and_placing_blocks_updates_the_mesh() {
    let mut harness = Harness::new(NoMods);
    let msgs = harness.settle();
    // A long reach is not part of the game: walk the camera down to the ground.
    let (eye, target) = harness.look_down(spawn_point(&msgs));
    assert_ne!(target.block, BlockId::AIR);

    harness.send(ClientToSim::Interact { origin: eye, dir: DOWN, action: Action::Break, sneak: false });
    let msgs = harness.ticks(3);
    let chunk = ChunkPos::containing(target.pos).to_array();
    assert!(
        msgs.iter().any(|m| matches!(m, SimToClient::ChunkMesh { pos, .. } if *pos == chunk)),
        "the edited chunk was not remeshed"
    );
    let below = last_snapshot(&msgs).target.expect("ground under the hole");
    assert_eq!(below.pos, target.pos.offset(0, -1, 0));

    harness.send(ClientToSim::Interact { origin: eye, dir: DOWN, action: Action::Place(BlockId(4)), sneak: false });
    let msgs = harness.ticks(3);
    let refilled = last_snapshot(&msgs).target.unwrap();
    assert_eq!((refilled.pos, refilled.block), (target.pos, BlockId(4)));
}
