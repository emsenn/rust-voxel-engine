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
| Right click | place the selected block |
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
| `rve-mod-wasmi` | Runs mods natively in an interpreter, with CPU and memory limits. Used by tests; intended for a server. |
| `rve-sim-web` | Hosts the simulation in a Web Worker; runs mods on the browser's WebAssembly engine. |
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
    fn init(&mut self, host: &mut Host) {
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

rve_mod::export!(Midas);
```

A crate placed under `mods/` is built and bundled by `cargo xtask build`.
To build one by hand:

```bash
cargo build -p midas --release --target wasm32-unknown-unknown
```

Drop the resulting `.wasm` file onto the running page to load it. Dropping a
file with the same name again replaces the running mod, so the edit–build–
drop loop never restarts the world.

What a mod can do today:

| | |
|---|---|
| Events | `init`, `tick`, `block_changed`, `entity_expired`, `player_joined`, `player_left` |
| Read | `block`, `block_id`, `surface_height`, `players` |
| Change | `register_block`, `set_block`, `spawn`, `announce`, `log` |

Things to know:

- A mod's state is created with `Default` when it loads and is lost when it
  is reloaded or restarted after a crash.
- Reads show the world as it was when the tick's mod phase began. Changes
  take effect after all mods have run. (`register_block` is the exception:
  it is immediate.)
- Mods have no clock and no randomness of their own. `rve_mod::Rng` is a
  seedable generator; given the same events, a mod behaves the same way.
- Handlers must return promptly. See the first item under Known limits.

`mods/fireworks` and `mods/tnt` are short, complete examples. Mods do not
have to be written in Rust: the binary interface is three exports and three
imports, documented in `crates/rve-protocol/src/modabi.rs`, and the test
suite includes a mod written by hand in WebAssembly text.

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

- **A mod that loops forever freezes the simulation in the browser.** The
  native runtime meters execution and stops it; the browser's engine cannot
  be interrupted from the same thread. The fix is to run mods in their own
  workers or to instrument them with fuel on load.
- **Nothing is saved.** Edited chunks are kept in memory while the page is
  open and lost on reload.
- **No collision for the player.** The camera flies. Movement is driven by
  the client; the simulation only records where the player is.
- **Single player.** The protocol and the simulation are written for several
  clients, but there is no server and no network transport yet.
- **Blocks are flat-coloured, opaque cubes.** No textures, no transparency
  (water is drawn solid), no lighting beyond a fixed sun and ambient
  occlusion.
- **Mods are fully trusted with the world.** There are no permissions, and
  the only quotas are on entities and on output per handler.
- **Terrain generation and meshing share the simulation's worker.** They are
  separate actors so they can move to a worker pool, but that is not done.
- **The mod interface is version 1 and will change.**
