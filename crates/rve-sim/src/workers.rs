//! Stateless helpers the simulation delegates heavy work to.
//!
//! Each is an actor with no shared state: a job goes in as a message, the
//! result comes back as a message. Today they run in the simulation's own
//! isolate; nothing but the spawning code changes when they move to a pool
//! of workers.

use rve_actor::{Actor, Addr, Context};
use rve_voxel::{BlockDef, ChunkPos, PaddedChunk, mesh::MeshPalette, mesh::mesh, worldgen::Generator};

use crate::SimMsg;

pub enum WorldGenMsg {
    Generate { pos: ChunkPos },
}

/// Generates terrain.
pub struct WorldGen {
    pub generator: Generator,
    pub reply: Addr<SimMsg>,
}

impl Actor for WorldGen {
    type Msg = WorldGenMsg;

    fn handle(&mut self, msg: WorldGenMsg, _cx: &mut Context<'_, WorldGenMsg>) {
        match msg {
            WorldGenMsg::Generate { pos } => {
                let chunk = self.generator.generate(pos);
                self.reply.send(SimMsg::Generated { pos, chunk });
            }
        }
    }
}

pub enum MesherMsg {
    /// The block table changed. Always sent before any job that uses it.
    Registry(Vec<BlockDef>),
    Mesh {
        pos: ChunkPos,
        revision: u32,
        chunk: PaddedChunk,
    },
}

/// Turns chunk snapshots into geometry.
pub struct Mesher {
    pub palette: MeshPalette,
    pub reply: Addr<SimMsg>,
}

impl Actor for Mesher {
    type Msg = MesherMsg;

    fn handle(&mut self, msg: MesherMsg, _cx: &mut Context<'_, MesherMsg>) {
        match msg {
            MesherMsg::Registry(defs) => self.palette = MeshPalette::new(&defs),
            MesherMsg::Mesh { pos, revision, chunk } => {
                let vertices = mesh(&chunk, &self.palette);
                self.reply.send(SimMsg::Meshed { pos, revision, vertices });
            }
        }
    }
}
