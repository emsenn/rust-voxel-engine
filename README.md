# rust-voxel-engine

A voxel game engine for the web, written in Rust, built to be programmed:
by mod authors, who change the rules of the world, and by players, who
write programs on computers that stand in it.

The engine runs in the browser as WebAssembly. **Mods** are WebAssembly
too: small sandboxed modules that anyone can write, drop onto the page, and
reload while the world keeps running. **Computers** are blocks. Each is a
Lisp machine with a screen, a disk and a manual, and a **turtle** is one
that can move, dig and build. A mod or a program that misbehaves is
stopped and restarted; neither can take the engine down, or stall it.

This is a foundation, not a finished game. What exists today:

- an endless generated world with a climate, strata of different rock, ore
  veins that follow the rock, loose blocks that fall, and a calendar with
  days and seasons;
- cubic chunks streamed around the player and drawn with WebGPU (falling
  back to WebGL 2);
- a versioned mod interface with manifests, permissions, transactions,
  timers, storage and messaging, an SDK, and two example mods;
- in-game Lisp machines: computers and turtles with processes, a file
  system, an editor, a radio, sensors, and devices that mods provide.

| | |
|---|---|
| [docs/architecture.md](docs/architecture.md) | How the engine is put together, and why. |
| [docs/mod-api.md](docs/mod-api.md) | The mod interface: reference for writing and hosting mods. |
| [docs/machines.md](docs/machines.md) | The in-game computers and their Lisp. |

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
| Right click | place the selected block, or use the block in the crosshair: a computer opens its terminal (Shift: always place) |
| 1–9, mouse wheel | choose a block |
| Esc | release the mouse |

The page takes a few URL parameters: `?radius=6` sets the view distance in
chunks (2–16, default 8), `?seed=42` picks the world, and `?mods=tnt` chooses
which bundled mods load at start (`none` for none).

The two bundled mods load automatically. *fireworks* puts three launch pads
in front of you; place more launcher blocks to add to the show. *tnt* adds a
block that explodes two seconds after you place it, and a charge that waits
for a computer to fire it.

### Your first program

Choose `core:turtle` in the hotbar (the last slot before the mods' blocks),
place it, and right-click it. A terminal opens:

```
Lodestone LM-1   4096K memory   256K disk free   unit 1
Type help for the manual.

/> (turtle/dig :down)
"core:grass"
/> (defn shaft [n] (dotimes [i n] (turtle/dig :down) (turtle/down)))
/> (shaft 20)
/> (turtle/scan)
{"core:coal_ore" 7 "core:limestone" 512 "core:shale" 96 ...}
/> help turtle
```

`help` is the machine's manual, `edit FILE` its editor, and `/startup.lisp`
runs whenever it starts. Esc leaves the terminal; the machine keeps
working. If you break it, the Safe mode button on the terminal's frame
starts it without your startup file. [docs/machines.md](docs/machines.md)
has the rest.

## Architecture

The engine is a handful of **isolates** that share no memory and talk only
by message. Inside an isolate, work is organised as **actors**; inside the
simulation actor, game state lives in an **ECS**. Mods and in-game programs
are guests, each in its own metered sandbox.

```
 main thread                      simulation worker
┌───────────────────┐            ┌──────────────────────────────────────────────┐
│ client            │ ClientToSim│ Sim actor                                    │
│  input, camera    ├───────────►│ ┌──────────────────────────────────────────┐ │
│  wgpu renderer    │◄───────────┤ │ ECS world                                │ │
│  page: HUD,       │ SimToClient│ │  terrain · players · entities · calendar │ │
│  terminal overlay │            │ │  machines ── device bus ──┐              │ │
└───────────────────┘            │ └───────▲───────────────────┼──────────────┘ │
     postMessage,                │  events │ commands          │ device calls   │
     buffers transferred         │ ┌───────┴───────────────────▼──────────────┐ │
                                 │ │ mod host: fireworks.wasm  tnt.wasm  …    │ │
                                 │ └──────────────────────────────────────────┘ │
                                 │ WorldGen actor            Mesher actor       │
                                 └──────────────────────────────────────────────┘
```

- **Messages are the only interface.** Everything that crosses a boundary
  is a plain value from `rve-protocol`. Nothing in the client's messages
  assumes `postMessage`; the same pair is meant to cross a WebSocket to a
  dedicated server.
- **Actors** (`rve-actor`) are the unit of concurrency: private state, a
  mailbox, an address that hides where the actor runs. The same model
  repeats at two smaller scales. A mod is a guest actor; a process inside
  an in-game computer is an actor again.
- **The ECS** (`rve-sim`, on `bevy_ecs`) holds all game state and never
  does I/O, which keeps the game deterministic and lets the whole
  simulation be tested natively, driven exactly as a browser client drives
  it.
- **Guests are metered and capability-bound.** Mods run in a WebAssembly
  interpreter with a fuel budget per event and can do what their manifest
  was granted. Programs run in a Lisp VM with an instruction budget per
  tick and can do what the devices attached to their machine offer. Budgets
  are counted in instructions, never time, so a guest is cut off at the
  same point on every computer.

One tick, twenty times a second: **input** (client messages), **mods**
(each handles its events; changes are queued), **simulate** (queued changes
are applied, machines run, loose blocks fall, entities move, chunks stream,
snapshots go out).

[docs/architecture.md](docs/architecture.md) is the full account: the
layers, the three sandboxes, determinism, and how to extend the engine.

### Crates

| Crate | Role |
|---|---|
| `rve-protocol` | Wire types: client ↔ simulation messages, the mod interface, the calendar. `no_std`. |
| `rve-actor` | Actor kernel: mailboxes, addresses, cooperative scheduler. |
| `rve-voxel` | Chunks, block registry, greedy mesher with ambient occlusion, terrain generator (climate, strata, ore), ray casting. |
| `rve-lisp` | The machines' language: a metered, memory-bounded, resumable Lisp with processes. Knows nothing about games. |
| `rve-machine` | The in-game computer: processor, terminal, file system, device bus, and its system software in Lisp. Knows nothing about voxels. |
| `rve-sim` | The simulation: ECS world, chunk streaming, mod host, machines in the world. Platform-independent. |
| `rve-mod` | SDK for writing mods. |
| `rve-mod-wasmi` | The mod runtime: an interpreter with CPU and memory limits, used natively and in the browser. |
| `rve-sim-web` | Hosts the simulation in a Web Worker. |
| `rve-client-web` | Main thread: renderer, input, events for the page. |
| `mods/*` | Example mods. |
| `xtask` | `cargo xtask build`, `cargo xtask serve`. |
| `web/` | The page: HTML, the HUD, the terminal, the worker bootstrap. |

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
| Read the world | `block`, `block_id`, `block_info`, `surface_height`, `climate`; the date from `rve_mod::calendar` | |
| Choose events | `subscribe`, `watch` (block types), `after` (timers), `listen` (topics) | |
| Log | `log`, `warn`, `error` | |
| Define blocks | `register_block`: colour, whether players can use it, whether it falls, how hard it is to dig | `blocks` |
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

### Mods and machines

A mod extends what programs can do by making a block a **device**:

```rust
// In `start`:
host.register_device(self.charge, "charge", "An explosive charge.", &[
    ("fire", "(ticks) Sets the charge off after a delay."),
]).expect("register the charge");

// A handler of the `Mod` trait:
fn device_call(&mut self, host: &mut Host, request: DeviceRequest) -> Result<Datum, String> {
    match request.method.as_str() {
        "fire" => { self.light(host, request.pos, 20); Ok(Datum::Bool(true)) }
        other => Err(format!("a charge cannot {other}")),
    }
}
```

A computer placed against that block finds it on its bus, with the mod's
documentation as its manual page:

```
/> lsdev
bottom       tnt:charge
/> (device/call "bottom" :fire)
```

## Testing

```bash
cargo test
```

runs everything that does not need a browser: unit tests for the voxel
algorithms and the actor kernel; tests of the Lisp and of a whole machine
driven through its keyboard and screen; black-box tests that drive the
simulation through its message interface, including placing a turtle and
typing at its terminal; and end-to-end tests that compile the example mods
to WebAssembly and run them against a real simulation (these need the
`wasm32-unknown-unknown` target). One of them goes all the way: keystrokes
reach a Lisp machine, whose device call reaches a WebAssembly mod, which
blows a crater.

```bash
cargo clippy --workspace --all-targets --exclude rve-client-web --exclude rve-sim-web
```

```bash
cargo clippy -p rve-client-web -p rve-sim-web --target wasm32-unknown-unknown
```

The browser crates and the page have no automated tests yet.

## Known limits

- **Nothing is saved.** Edited chunks, mods' storage and machines' disks
  are kept in memory while the page is open and lost on reload. Breaking a
  computer destroys its disk.
- **No survival game yet.** The player flies, has no inventory and breaks
  blocks at once; turtles need no fuel. Hardness, climate, seasons and ore
  are in the world for mods and machines to build on, but nothing yet makes
  the player need them.
- **Single player.** The protocol and the simulation are written for several
  clients, but there is no server and no network transport yet.
- **Blocks are flat-coloured, opaque cubes.** No textures, no transparency
  (water is drawn solid and does not flow), no lighting beyond a sun that
  follows the time of day and ambient occlusion.
- **Guests are interpreted.** That is what lets the engine meter mods and
  machines and stop one that loops, in the browser too. It is slower than
  compiled code, and the two interpreters make up most of the simulation's
  3.8 MB module.
- **Nobody approves a mod's permissions.** A mod gets what its manifest asks
  for unless the embedder's policy says otherwise; the page shows them but
  does not ask.
- **Terrain generation and meshing share the simulation's worker.** They are
  separate actors so they can move to a worker pool, but that is not done.
  Deep chunks are stored uncompressed.
- **Machines are text only**, at most 256 to a world, and talk to each
  other only by radio. See [docs/machines.md](docs/machines.md#known-limits).
- **The mod interface is version 2 and will change.** `docs/mod-api.md`
  says what can change without a new version number.
