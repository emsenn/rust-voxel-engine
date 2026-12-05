# rust-voxel-engine

A voxel game engine for the web, written in Rust, built to be modded.

The engine runs in the browser as WebAssembly. Mods are WebAssembly too:
small sandboxed modules that anyone can write, drop onto the page, and
reload while the world keeps running. A mod that crashes is restarted; it
cannot take the engine down with it.

This is an early foundation, not a finished engine. What exists today:

- an endless procedurally generated world of cubic chunks, streamed around
  the player and drawn with WebGPU (falling back to WebGL 2);
- breaking and placing blocks;
- simple physical entities;
- a mod interface with an SDK, two example mods, hot loading and crash
  supervision.

See [Known limits](#known-limits) for what is not there yet.

## Quick start

You need a Rust toolchain (1.90 or newer) and two extras:

```bash
rustup target add wasm32-unknown-unknown
```

```bash
cargo install wasm-bindgen-cli --version 0.2.130 --locked
```

Then build and serve:

```bash
cargo xtask serve
```

Open <http://localhost:8080>. Click the view to capture the mouse.

| Input | Action |
|---|---|
| W A S D | move |
| Space / Q | up / down |
| Shift | move fast |
| Left click | break the block in the crosshair |
| Right click | place the selected block, or use the block in the crosshair (Shift: always place) |
| 1–9, mouse wheel | choose a block |
| Esc | release the mouse |

The page takes a few URL parameters: `?radius=6` sets the view distance in
chunks (2–16, default 8), `?seed=42` picks the world, and `?mods=tnt` chooses
which bundled mods load at start (`none` for none).

The two bundled mods load automatically. *fireworks* puts three launch pads
in front of you; place more launcher blocks to add to the show. *tnt* adds a
block that explodes two seconds after you place it.

## Architecture

The engine is a handful of **isolates** that share no memory and talk only
by message. Inside an isolate, work is organised as **actors**; inside the
simulation actor, game state lives in an **ECS**.

```
 main thread                         simulation worker
┌──────────────────────┐            ┌───────────────────────────────────────┐
│ client               │            │ Sim actor                             │
│  input, camera       │ ClientToSim│  ┌─────────────────────────────────┐  │
│  wgpu renderer       ├───────────►│  │ ECS world (bevy_ecs)            │  │
│  HUD events → page   │◄───────────┤  │  input → mods → simulate        │  │
└──────────────────────┘ SimToClient│  └─────────────────────────────────┘  │
        postMessage,                │     ▲ events        │ commands        │
        buffers transferred         │  ┌──┴─────────────────▼────────────┐  │
                                    │  │ mod host                        │  │
                                    │  │  fireworks.wasm  tnt.wasm  …    │  │
                                    │  └─────────────────────────────────┘  │
                                    │ WorldGen actor        Mesher actor    │
                                    └───────────────────────────────────────┘
```

**Messages are the only interface.** Everything that crosses a boundary is a
plain value from `rve-protocol`, serialised with
[postcard](https://postcard.jamesmunns.com/wire-format). The client and the
simulation exchange `ClientToSim` / `SimToClient`; nothing in those messages
assumes they travel over `postMessage`, so the same pair is meant to cross a
WebSocket to a dedicated server later.

**Actors** (`rve-actor`) are the unit of concurrency. An actor has private
state and a mailbox, and is reached through an `Addr<M>`. An address may lead
to an actor in the same isolate or be a proxy that encodes the message and
posts it elsewhere; the sender cannot tell, so an actor can be moved to
another thread without touching the code that talks to it. Terrain
generation and meshing are already separate actors for that reason. The
scheduler is cooperative and hands out one message at a time, which lets the
worker run actors in 10 ms slices and stay responsive.

**The ECS** (`rve-sim`, on `bevy_ecs`) holds all game state: players and
entities as components, terrain and the block table as resources. It never
does I/O and never holds an address. A thin actor shell around it turns
incoming messages into ECS input and drains an outbox afterwards. That keeps
game logic deterministic and lets the whole simulation be tested natively
(`cargo test` drives it exactly as a browser client would).

One tick, twenty times a second:

1. **Input** — queued client messages are applied.
2. **Mods** — each mod handles the events addressed to it. Mods can read
   the world but only *queue* changes.
3. **Simulate** — queued mod commands are applied, entities move, chunks are
   scheduled for generation and meshing, and a snapshot goes to each client.

**Mods are guest actors.** Each is its own WebAssembly instance with its own
memory. It receives events in order and answers with commands, which are
applied after every mod has run, so all mods see the same world within a
tick. The mod host supervises them: a trap or panic discards whatever the
failing handler had queued, reports the error, and restarts the mod with
fresh state; a mod that keeps crashing is switched off.

### Crates

| Crate | Role |
|---|---|
| `rve-protocol` | Wire types: client ↔ simulation messages and the mod interface. `no_std`. |
| `rve-actor` | Actor kernel: mailboxes, addresses, cooperative scheduler. |
| `rve-voxel` | Chunks, block registry, greedy mesher with ambient occlusion, terrain generator, ray casting. |
| `rve-sim` | The simulation: ECS world, chunk streaming, mod host. Platform-independent. |
| `rve-mod` | SDK for writing mods. |
| `rve-mod-wasmi` | The mod runtime: an interpreter with CPU and memory limits, used natively and in the browser. |
| `rve-sim-web` | Hosts the simulation in a Web Worker. |
| `rve-client-web` | Main thread: renderer, input, events for the page. |
| `mods/*` | Example mods. |
| `xtask` | `cargo xtask build`, `cargo xtask serve`. |
| `web/` | The page: HTML, the HUD, the worker bootstrap. |

## Writing a mod

A mod is a Rust library compiled to WebAssembly. Create a crate:

```toml
[package]
name = "midas"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
rve-mod = { path = "../../crates/rve-mod" }
```

```rust
use rve_mod::prelude::*;

#[derive(Default)]
struct Midas {
    gold: BlockId,
}

impl Mod for Midas {
    fn start(&mut self, host: &mut Host, _reason: StartReason) {
        self.gold = host.register_block(BlockDef::new("midas:gold", [240, 200, 60])).unwrap();
        host.subscribe(Topics::BLOCKS);
    }

    // Everything a player places turns to gold.
    fn block_changed(&mut self, host: &mut Host, change: BlockChange) {
        if matches!(change.cause, Cause::Player(_)) && !change.new.is_air() {
            host.set_block(change.pos, self.gold);
        }
    }
}

rve_mod::export! {
    mod: Midas,
    id: "midas",
    name: "Midas",
    description: "Everything a player places turns to gold.",
    permissions: "blocks world",
}
```

`export!` embeds a manifest in the module: the mod's id, which is also the
namespace of its blocks, and the permissions it asks for. The engine reads
it before running any of the mod's code.

A crate placed under `mods/` is built and bundled by `cargo xtask build`.
To build one by hand:

```bash
cargo build -p midas --release --target wasm32-unknown-unknown
```

Drop the resulting `.wasm` file onto the running page to load it. Dropping a
module whose id is already running replaces that mod, so the edit–build–drop
loop never restarts the world.

What a mod can do:

| | | permission |
|---|---|---|
| Events | `start`, `tick`, `timer`, `block_changed`, `block_used`, `entity_expired`, `player_joined`, `player_left`, `message`, `device_call` | |
| Read the world | `block`, `block_id`, `block_info`, `surface_height` | |
| Choose events | `subscribe`, `watch` (block types), `after` (timers), `listen` (topics) | |
| Log | `log`, `warn`, `error` | |
| Define blocks | `register_block`, including blocks players can use | `blocks` |
| Change the world | `set_block` | `world` |
| Spawn entities | `spawn` | `entities` |
| Talk to players | `announce` | `chat` |
| See players | `players`, join and leave events | `players` |
| Keep data | `load`, `save`: survives crashes and reloads | `storage` |
| Talk to other mods | `publish` | `messages` |
| Offer devices | `register_device`: blocks with methods that in-game computers can call | `devices` |

Things to know:

- A handler is a transaction. If it panics or runs out of its execution
  budget, nothing it queued happens (except its log lines), and the mod is
  restarted.
- A mod's own state is created with `Default` when it starts and is lost
  when it is reloaded or restarted. What must survive goes in storage.
- Reads show the world as it was when the tick's mod phase began. Changes
  take effect after all mods have run.
- Anything a mod tries without the permission for it is refused and
  reported once in the log.
- Mods have no clock and no randomness of their own. `rve_mod::Rng` is a
  seedable generator; given the same events, a mod behaves the same way.

**[docs/mod-api.md](docs/mod-api.md) is the full reference**: every event,
command and call, the manifest, limits, and the binary interface for mods
not written in Rust (one custom section, three exports, three imports; the
test suite includes a mod written by hand in WebAssembly text).
`mods/fireworks` and `mods/tnt` are short, complete examples.

## Testing

```bash
cargo test
```

runs everything that does not need a browser: unit tests for the voxel
algorithms and the actor kernel, black-box tests that drive the simulation
through its message interface, and end-to-end tests that compile the example
mods to WebAssembly and run them against a real simulation (these need the
`wasm32-unknown-unknown` target).

```bash
cargo clippy --workspace --all-targets --exclude rve-client-web --exclude rve-sim-web
```

```bash
cargo clippy -p rve-client-web -p rve-sim-web --target wasm32-unknown-unknown
```

The browser crates have no automated tests yet.

## Known limits

- **Mods are interpreted.** That is what lets the engine meter them and
  stop one that loops, in the browser too, but it is slower than compiled
  WebAssembly and adds about 2 MB to the simulation's module.
- **Nothing is saved.** Edited chunks and mods' storage are kept in memory
  while the page is open and lost on reload.
- **No collision for the player.** The camera flies. Movement is driven by
  the client; the simulation only records where the player is.
- **Single player.** The protocol and the simulation are written for several
  clients, but there is no server and no network transport yet.
- **Blocks are flat-coloured, opaque cubes.** No textures, no transparency
  (water is drawn solid), no lighting beyond a fixed sun and ambient
  occlusion.
- **Nobody approves a mod's permissions.** A mod gets what its manifest asks
  for unless the embedder's policy says otherwise; the page shows them but
  does not ask.
- **Terrain generation and meshing share the simulation's worker.** They are
  separate actors so they can move to a worker pool, but that is not done.
- **The mod interface is version 2 and will change.** `docs/mod-api.md`
  says what can change without a new version number.
