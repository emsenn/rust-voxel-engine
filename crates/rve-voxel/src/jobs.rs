//! The engine's heavy work, as messages.
//!
//! Generating a chunk and meshing one are pure functions of their inputs
//! and take most of the time a world needs to appear. Packaged as a
//! [`Job`] in and a [`Done`] out, with an encoding for both, they can run
//! wherever there is a free processor: in the simulation's own thread, in
//! a pool of Web Workers, or on other machines. The simulation only ever
//! sees the two message types.

use rve_protocol::BlockDef;

use crate::{Chunk, ChunkPos, PaddedChunk, mesh::MeshPalette, mesh::mesh, worldgen::Generator};

/// Something for a [`Worker`] to do.
#[derive(Clone, PartialEq, Debug)]
pub enum Job {
    /// Which world to generate. Sent before the first [`Job::Generate`].
    World { seed: u32 },
    /// The block table to mesh with. Sent before the first [`Job::Mesh`]
    /// and whenever the table changes.
    Blocks(Vec<BlockDef>),
    /// Answered with [`Done::Generated`].
    Generate { pos: ChunkPos },
    /// Answered with [`Done::Meshed`]. `revision` comes back unchanged, so
    /// the sender can tell which state of the chunk the mesh shows.
    Mesh { pos: ChunkPos, revision: u32, chunk: PaddedChunk },
}

/// The result of a [`Job`].
#[derive(Clone, PartialEq, Debug)]
pub enum Done {
    Generated { pos: ChunkPos, chunk: Chunk },
    Meshed { pos: ChunkPos, revision: u32, vertices: Vec<u8> },
}

/// Carries out jobs. It remembers only what [`Job::World`] and
/// [`Job::Blocks`] told it, so any worker that was told the same gives the
/// same answer.
pub struct Worker {
    generator: Generator,
    palette: MeshPalette,
}

impl Default for Worker {
    fn default() -> Self {
        Self::new()
    }
}

impl Worker {
    pub fn new() -> Self {
        Self { generator: Generator::new(0), palette: MeshPalette::new(&[]) }
    }

    pub fn run(&mut self, job: Job) -> Option<Done> {
        match job {
            Job::World { seed } => self.generator = Generator::new(seed),
            Job::Blocks(defs) => self.palette = MeshPalette::new(&defs),
            Job::Generate { pos } => return Some(Done::Generated { pos, chunk: self.generator.generate(pos) }),
            Job::Mesh { pos, revision, chunk } => {
                return Some(Done::Meshed { pos, revision, vertices: mesh(&chunk, &self.palette) });
            }
        }
        None
    }
}

const WORLD: u8 = 0;
const BLOCKS: u8 = 1;
const GENERATE: u8 = 2;
const MESH: u8 = 3;
const GENERATED: u8 = 0;
const MESHED: u8 = 1;

fn header(tag: u8, pos: ChunkPos, extra: usize) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(13 + extra);
    bytes.push(tag);
    for part in pos.to_array() {
        bytes.extend(part.to_le_bytes());
    }
    bytes
}

fn take_u32(bytes: &mut &[u8]) -> Option<u32> {
    let (head, rest) = bytes.split_first_chunk::<4>()?;
    *bytes = rest;
    Some(u32::from_le_bytes(*head))
}

fn take_pos(bytes: &mut &[u8]) -> Option<ChunkPos> {
    let mut part = || take_u32(bytes).map(|part| part as i32);
    Some(ChunkPos::new(part()?, part()?, part()?))
}

impl Job {
    /// Whether this job tells a worker something rather than asking for
    /// something. Such jobs go to every worker of a pool.
    pub fn is_setup(&self) -> bool {
        matches!(self, Job::World { .. } | Job::Blocks(_))
    }

    /// The job as bytes: a tag, then the fields, integers little-endian.
    pub fn encode(self) -> Vec<u8> {
        match self {
            Job::World { seed } => {
                let mut bytes = vec![WORLD];
                bytes.extend(seed.to_le_bytes());
                bytes
            }
            Job::Blocks(defs) => {
                let mut bytes = vec![BLOCKS];
                bytes.extend(rve_protocol::encode(&defs));
                bytes
            }
            Job::Generate { pos } => header(GENERATE, pos, 0),
            Job::Mesh { pos, revision, chunk } => {
                let chunk = chunk.into_bytes();
                let mut bytes = header(MESH, pos, 4 + chunk.len());
                bytes.extend(revision.to_le_bytes());
                bytes.extend(chunk);
                bytes
            }
        }
    }

    /// Reads what [`Job::encode`] wrote. `None` for anything else.
    pub fn decode(bytes: &[u8]) -> Option<Job> {
        let (&tag, mut rest) = bytes.split_first()?;
        Some(match tag {
            WORLD => {
                let seed = take_u32(&mut rest)?;
                rest.is_empty().then_some(Job::World { seed })?
            }
            BLOCKS => Job::Blocks(rve_protocol::decode(rest).ok()?),
            GENERATE => {
                let pos = take_pos(&mut rest)?;
                rest.is_empty().then_some(Job::Generate { pos })?
            }
            MESH => {
                let pos = take_pos(&mut rest)?;
                let revision = take_u32(&mut rest)?;
                Job::Mesh { pos, revision, chunk: PaddedChunk::from_bytes(rest.to_vec())? }
            }
            _ => return None,
        })
    }
}

impl Done {
    /// The result as bytes, in the manner of [`Job::encode`].
    pub fn encode(self) -> Vec<u8> {
        match self {
            Done::Generated { pos, chunk } => {
                let chunk = chunk.encode();
                let mut bytes = header(GENERATED, pos, chunk.len());
                bytes.extend(chunk);
                bytes
            }
            Done::Meshed { pos, revision, vertices } => {
                let mut bytes = header(MESHED, pos, 4 + vertices.len());
                bytes.extend(revision.to_le_bytes());
                bytes.extend(vertices);
                bytes
            }
        }
    }

    /// Reads what [`Done::encode`] wrote. `None` for anything else.
    pub fn decode(bytes: &[u8]) -> Option<Done> {
        let (&tag, mut rest) = bytes.split_first()?;
        let pos = take_pos(&mut rest)?;
        Some(match tag {
            GENERATED => Done::Generated { pos, chunk: Chunk::decode(rest)? },
            MESHED => {
                let revision = take_u32(&mut rest)?;
                Done::Meshed { pos, revision, vertices: rest.to_vec() }
            }
            _ => return None,
        })
    }
}

/// Shares jobs among the workers of a pool: each goes to the worker with
/// the fewest unfinished ones.
pub struct Balancer {
    unfinished: Vec<usize>,
}

impl Balancer {
    pub fn new(workers: usize) -> Self {
        Self { unfinished: vec![0; workers] }
    }

    /// The worker to give the next job to. The job counts as its until
    /// [`finished`](Self::finished) says otherwise.
    pub fn pick(&mut self) -> usize {
        let (worker, load) =
            self.unfinished.iter_mut().enumerate().min_by_key(|(_, load)| **load).expect("a pool has workers");
        *load += 1;
        worker
    }

    pub fn finished(&mut self, worker: usize) {
        self.unfinished[worker] = self.unfinished[worker].saturating_sub(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::BlockRegistry;

    fn workers() -> (Worker, Vec<BlockDef>) {
        let defs = BlockRegistry::new().defs().to_vec();
        let mut worker = Worker::new();
        assert_eq!(worker.run(Job::World { seed: 7 }), None);
        assert_eq!(worker.run(Job::Blocks(defs.clone())), None);
        (worker, defs)
    }

    #[test]
    fn jobs_and_results_survive_the_wire() {
        let (mut worker, defs) = workers();
        let generator = Generator::new(7);
        let pos = ChunkPos::containing(crate::BlockPos::containing(generator.spawn_point()));

        let mut world = crate::VoxelWorld::default();
        for dz in -1..=1 {
            for dy in -1..=1 {
                for dx in -1..=1 {
                    world.insert(pos.offset(dx, dy, dz), generator.generate(pos.offset(dx, dy, dz)));
                }
            }
        }
        let jobs = [
            Job::World { seed: 0xdead_beef },
            Job::Blocks(defs),
            Job::Generate { pos: ChunkPos::new(-3, 2, i32::MIN) },
            Job::Mesh { pos, revision: 9, chunk: world.padded(pos).expect("all 27 chunks are there") },
        ];
        for job in jobs {
            assert_eq!(Job::decode(&job.clone().encode()), Some(job.clone()));
            if let Some(done) = worker.run(job) {
                assert_eq!(Done::decode(&done.clone().encode()), Some(done));
            }
        }
    }

    #[test]
    fn a_remote_worker_gives_the_same_answers() {
        let (mut here, _) = workers();
        let (mut there, _) = workers();
        let job = Job::Generate { pos: ChunkPos::new(1, 2, 3) };
        let remote = there.run(Job::decode(&job.clone().encode()).unwrap()).unwrap();
        assert_eq!(Done::decode(&remote.encode()), here.run(job));
    }

    #[test]
    fn nonsense_is_refused() {
        for bytes in [&[][..], &[9], &[WORLD, 1], &[GENERATE, 0, 0], &[MESH, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 2]]
        {
            assert_eq!(Job::decode(bytes), None, "{bytes:?}");
        }
        for bytes in [&[][..], &[GENERATED], &[7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], &[MESHED, 0, 0, 0, 0]] {
            assert_eq!(Done::decode(bytes), None, "{bytes:?}");
        }
    }

    #[test]
    fn the_least_busy_worker_gets_the_job() {
        let mut balancer = Balancer::new(3);
        assert_eq!([balancer.pick(), balancer.pick(), balancer.pick()], [0, 1, 2]);
        balancer.finished(1);
        assert_eq!(balancer.pick(), 1);
        balancer.finished(2);
        balancer.finished(2);
        assert_eq!([balancer.pick(), balancer.pick()], [2, 0]);
    }
}
