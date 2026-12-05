//! Measures where the simulation's time and memory go.
//!
//! ```bash
//! cargo run --release -p rve-sim --example profile
//! ```
//!
//! The numbers are for comparing one revision of the engine with another on
//! the same computer; they say nothing absolute.

use std::{cell::RefCell, rc::Rc, time::Instant};

use rve_actor::{Addr, System};
use rve_protocol::{
    BlockId,
    client::{Action, ClientToSim, MachineInput, PROTOCOL_VERSION, SimToClient},
};
use rve_sim::{NoMods, Sim, SimConfig, SimMsg};
use rve_voxel::{
    BlockRegistry, Chunk, ChunkPos, VoxelWorld, core,
    mesh::{MeshPalette, mesh},
    worldgen::{ColumnCache, Generator},
};

fn millis(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

fn main() {
    let generator = Generator::new(1337);
    let spawn = generator.spawn_point();
    let center = ChunkPos::containing(rve_protocol::BlockPos::containing(spawn));

    // ---- generation
    let positions: Vec<ChunkPos> =
        (-4..=4).flat_map(|y| (-6..=6).flat_map(move |z| (-6..=6).map(move |x| center.offset(x, y, z)))).collect();
    let start = Instant::now();
    // As a worker does it: with a cache of the columns it has worked out.
    // The order visits every stack before it comes back to the first.
    let mut columns = ColumnCache::new();
    let chunks: Vec<(ChunkPos, Chunk)> =
        positions.iter().map(|pos| (*pos, generator.generate_with(*pos, &mut columns))).collect();
    let generation = millis(start);
    let bytes: usize = chunks.iter().map(|(_, chunk)| chunk.heap_bytes()).sum();
    let uniform = chunks.iter().filter(|(_, chunk)| chunk.uniform().is_some()).count();
    println!(
        "generate   {:>6} chunks  {:>8.1} ms  {:>6.1} us/chunk   {} uniform, {:.1} MiB, {:.1} KiB/chunk",
        chunks.len(),
        generation,
        generation * 1000.0 / chunks.len() as f64,
        uniform,
        bytes as f64 / (1 << 20) as f64,
        bytes as f64 / 1024.0 / chunks.len() as f64,
    );

    // ---- meshing
    let mut world = VoxelWorld::new();
    for (pos, chunk) in chunks {
        world.insert(pos, chunk);
    }
    let palette = MeshPalette::new(BlockRegistry::new().defs());
    let inner: Vec<ChunkPos> =
        (-3..=3).flat_map(|y| (-5..=5).flat_map(move |z| (-5..=5).map(move |x| center.offset(x, y, z)))).collect();
    let start = Instant::now();
    let padded: Vec<_> = inner.iter().filter_map(|pos| world.padded(*pos)).collect();
    let copying = millis(start);
    let start = Instant::now();
    let quads: usize = padded.iter().map(|chunk| mesh(chunk, &palette).len() / rve_voxel::mesh::QUAD_SIZE).sum();
    let meshing = millis(start);
    println!(
        "mesh       {:>6} chunks  {:>8.1} ms  {:>6.1} us/chunk   copy {:.1} us/chunk, {} quads",
        padded.len(),
        meshing,
        meshing * 1000.0 / padded.len() as f64,
        copying * 1000.0 / padded.len() as f64,
        quads,
    );

    // ---- block access
    let start = Instant::now();
    let mut solid = 0u64;
    let origin = center.origin();
    for i in 0..4_000_000i32 {
        let pos = origin.offset(i % 61, (i / 61) % 53 - 20, (i / 3233) % 59);
        solid += u64::from(world.block(pos).is_some_and(|block| block != BlockId::AIR));
    }
    println!(
        "block()    4000000 reads   {:>8.1} ms  {:>6.1} ns/read      ({solid} solid)",
        millis(start),
        millis(start) / 4.0
    );

    // ---- a client joins and the world streams in
    for radius in [4u8, 8] {
        let mut system = System::new();
        let sim = system.spawn(Sim::new(SimConfig { seed: 1337, ..SimConfig::default() }, Box::new(NoMods)));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        sim.send(SimMsg::Connect { client: 1, addr: Addr::from_fn(move |msg| sink.borrow_mut().push(msg)) });
        sim.send(SimMsg::FromClient {
            client: 1,
            msg: ClientToSim::Hello { protocol: PROTOCOL_VERSION, view_radius: radius },
        });
        let start = Instant::now();
        let (mut ticks, mut meshes, mut mesh_bytes, mut loaded, mut worst) = (0, 0, 0usize, 0, 0.0f64);
        loop {
            let tick = Instant::now();
            sim.send(SimMsg::Tick);
            system.run_until_idle();
            worst = worst.max(millis(tick));
            ticks += 1;
            let mut pending = 1;
            for msg in seen.borrow_mut().drain(..) {
                match msg {
                    SimToClient::ChunkMesh { vertices, .. } => {
                        meshes += 1;
                        mesh_bytes += vertices.0.len();
                    }
                    SimToClient::Snapshot(snapshot) => {
                        pending = snapshot.stats.chunks_pending;
                        loaded = snapshot.stats.chunks_loaded;
                    }
                    _ => {}
                }
            }
            if pending == 0 && ticks > 3 {
                break;
            }
        }
        let streaming = millis(start);
        // A settled world: what a tick costs when nothing is happening.
        let start = Instant::now();
        for _ in 0..200 {
            sim.send(SimMsg::Tick);
            system.run_until_idle();
        }
        let idle = millis(start) / 200.0;
        seen.borrow_mut().clear();
        println!(
            "join r={radius:<2}  {loaded:>6} chunks  {streaming:>8.1} ms  in {ticks} ticks (worst {worst:.1} ms)   {meshes} meshes, {:.1} MiB; idle tick {:.0} us",
            mesh_bytes as f64 / (1 << 20) as f64,
            idle * 1000.0,
        );

        if radius == 4 {
            machines(&mut system, &sim, &seen, spawn);
        }
    }
}

/// Places a row of computers and keeps them all busy.
fn machines(system: &mut System, sim: &Addr<SimMsg>, seen: &Rc<RefCell<Vec<SimToClient>>>, spawn: [f32; 3]) {
    let mut tick = |n: usize| {
        for _ in 0..n {
            sim.send(SimMsg::Tick);
            system.run_until_idle();
        }
    };
    let send = |msg| sim.send(SimMsg::FromClient { client: 1, msg });
    const COUNT: usize = 32;
    for i in 0..COUNT {
        let origin = [spawn[0] + (i % 8) as f32, spawn[1], spawn[2] + (i / 8) as f32];
        let click = |action| ClientToSim::Interact { origin, dir: [0.0, -1.0, 0.0], action, sneak: true };
        send(click(Action::Place(core::COMPUTER)));
        tick(2);
        // Use it, wait for the prompt, start a loop that never ends.
        send(ClientToSim::Interact { origin, dir: [0.0, -1.0, 0.0], action: Action::Place(core::DIRT), sneak: false });
        tick(40);
        let machine = seen.borrow().iter().rev().find_map(|msg| match msg {
            SimToClient::Terminal { machine, .. } => Some(*machine),
            _ => None,
        });
        let Some(machine) = machine else { continue };
        let line = "(spawn (fn [] (let [n 0] (while true (set! n (+ n 1))))))";
        send(ClientToSim::Machine { machine, input: MachineInput::Text(line.into()) });
        send(ClientToSim::Machine { machine, input: MachineInput::Key("enter".into()) });
        send(ClientToSim::Machine { machine, input: MachineInput::Close });
        tick(2);
        seen.borrow_mut().clear();
    }
    tick(20);
    let running = seen.borrow().iter().rev().find_map(|msg| match msg {
        SimToClient::Snapshot(snapshot) => Some(snapshot.stats.machines),
        _ => None,
    });
    let start = Instant::now();
    tick(200);
    println!("machines   {:>6} busy    {:>8.0} us/tick", running.unwrap_or(0), millis(start) / 200.0 * 1000.0);
    seen.borrow_mut().clear();
}
