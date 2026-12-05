# Architecture

This document describes how the engine is put together and why. It is for
people changing the engine. People writing mods want
[mod-api.md](mod-api.md); people programming the in-game computers want
[machines.md](machines.md).

## The idea in one paragraph

The engine is a set of **isolates** that share no memory and talk only by
message. Three kinds of code run in it, each trusted less than the one
before: the engine itself (Rust), **mods** (WebAssembly modules written by
anyone, changing the rules of the world), and **programs** (Lisp typed by
players into computers that stand in the world). Each kind runs in its own
sandbox with its own budget, and each reaches the layer below only through
a small, documented set of messages.

```
 main thread                  simulation worker                          terrain workers
┌───────────────────┐        ┌──────────────────────────────────────┐   ┌──────────────┐
│ client            │ Client │ Sim actor                            │   │ generate     │
│  input, camera    │ ToSim  │ ┌──────────────────────────────────┐ │Job│ mesh         │
│  wgpu renderer    ├───────►│ │ ECS world, one subsystem each:   │ ├──►│              │
│  page: HUD,       │◄───────┤ │  terrain · players · bodies ·    │ │◄──┤  × spare     │
│  terminal overlay │ SimTo  │ │  loose blocks · machines · mods  │ │Done│   processors │
└───────────────────┘ Client │ └──────▲──────────────┬────────────┘ │   └──────────────┘
     postMessage,            │ events │ commands     │ device calls │
     buffers transferred     │ ┌──────┴──────────────▼────────────┐ │   ┌──────────────┐
                             │ │ mod host: fireworks.wasm tnt.wasm│ │   │ store        │
                             │ └──────────────────────────────────┘ ├──►│  IndexedDB   │
                             └──────────────────────────────────────┘◄──┤              │
                                                                        └──────────────┘
```

## Layers

Dependencies point downwards only.

| Layer | Crates | Knows about |
|---|---|---|
| Vocabulary | `rve-protocol` | Nothing. Wire types, the mod interface, the calendar. `no_std`. |
| Kernels | `rve-actor`, `rve-voxel`, `rve-lisp` | The vocabulary at most. Actors; chunks, meshing and terrain, and those two as [jobs](#work-off-the-simulations-thread); a Lisp. |
| Machine | `rve-machine` | `rve-lisp`. A computer: processor, screen, disk, bus. Nothing about voxels. |
| Simulation | `rve-sim` | Everything above. The ECS world, the mod host, machines in the world. No platform. |
| Guests | `rve-mod`, `mods/*` | The vocabulary only. Mods never link the engine. |
| Runtimes | `rve-mod-wasmi` | The simulation's `ModRuntime` trait. Executes mods. |
| Platform | `rve-sim-web`, `rve-jobs-web`, `rve-client-web`, `web/` | The browser. Hosts the simulation in a worker, with a pool of terrain workers and a store beside it; renders; draws the page. |

Three of these are deliberately ignorant, and that is what keeps the design
honest:

- **`rve-lisp` knows nothing about games.** It is a language with fuel, a
  memory limit and processes. An embedder gives it abilities by registering
  host functions.
- **`rve-machine` knows nothing about voxels.** A machine has a `Bus`; what
  is on the bus is the embedder's business. The same machine could sit in a
  different game, or in a test with a fake bus, which is how it is tested.
- **`rve-sim` knows nothing about the browser.** It is driven by messages
  and a tick. The test suite drives it natively exactly as a browser client
  does, and a dedicated server would too.

## Isolates and messages

Everything that crosses an isolate boundary is a plain value from
`rve-protocol`, encoded with
[postcard](https://postcard.jamesmunns.com/wire-format):

| Boundary | Messages |
|---|---|
| client ↔ simulation | `ClientToSim`, `SimToClient` |
| simulation ↔ mod | `ModEvent`, `ModCommand`, `ModCall`/`ModReply` |
| machine ↔ world | `Datum` (device calls and events) |
| simulation ↔ terrain worker | `Job`, `Done` (`rve-voxel::jobs`, with their own compact encoding) |
| simulation ↔ store | `StoreMsg`, `StoreReply`: named records of bytes |

Nothing in the client messages assumes `postMessage`; the same pair is
meant to cross a WebSocket.

Every boundary that can have two builds on its two sides says which
version it speaks. A client opens with `Hello { protocol }` and is
answered with `Welcome` or `Refused`; those three are frozen so that the
check survives any other change. A mod's manifest names the interface
version it was built for. Every saved record starts with a version byte.

## Actors

`rve-actor` is the unit of concurrency. An actor has private state and a
mailbox and is reached through an `Addr<M>`. An address may lead to an
actor in the same isolate or to a proxy that encodes the message and posts
it elsewhere; the sender cannot tell. The scheduler is cooperative and
hands out one message at a time, so the worker can run actors in short
slices and stay responsive.

The same model appears twice more, at smaller scales. A **mod** is a guest
actor: private memory, a mailbox of events, effects only by message,
supervised restarts. A **process** inside a machine is an actor again:
`spawn`, `send`, `receive`, `monitor`. One idea, three sizes.

## The simulation

The `Sim` actor wraps an ECS world (`bevy_ecs`). The ECS holds all game
state and never does I/O or holds an address; a thin shell turns incoming
messages into ECS input and drains an outbox afterwards.

### Subsystems

The simulation is assembled from subsystems, one module each. A subsystem
has an `install` function that adds its resources, its messages and its
systems to the `App`; nothing outside it lists what it consists of.

| Subsystem | Module | Owns |
|---|---|---|
| Base | `base` | The clock, the block table, the outbox, the messages every subsystem shares. |
| Store | `store` | The `Archive`: what was read from the world's store and what is to be written. |
| Terrain | `terrain` | Loaded chunks, what clients have been shown, which chunks to fetch and forget. |
| Players | `players` | Joining and leaving, movement, reach, the snapshot each client gets. |
| Bodies | `bodies` | Entities that move, bounce and expire. |
| Loose blocks | `loose` | Sand and gravel falling. |
| Devices | `devices` | Device types registered by mods, and calls in flight. |
| Machines | `machines` | In-game computers and their bodies in the world. |
| Mods | `mods` | The mod host. |

Subsystems do not call each other. They communicate through ECS messages
(`BlockChanged`, `BlockUsed`, `EntityExpired`, `PlayerJoined`,
`ChunkRestored`, and `FromClient` for what clients send). A turtle that
digs, a player who digs and a mod that digs all produce the same
`BlockChanged`, and gravity, the mod host and the machine index react to
it without knowing who did it.

### The tick

A tick, twenty times a second, is a fixed list of **steps**. A system
belongs to one step. Within a step, systems run in the order they were
added, which is the order of the `install` calls in `Sim::new`. So the
order of everything that happens in a tick can be read off two short
lists, and nothing depends on a scheduler's choice.

| Step | What happens |
|---|---|
| `input` | What clients sent since the last tick is applied: movement, block edits, terminal input, requests to load mods. |
| `mods` | Each mod handles the events addressed to it, in load order. Mods read the world but only *queue* changes. Each handler is a transaction: if it traps or runs out of fuel, what it queued is dropped. |
| `commands` | The changes mods queued are carried out. |
| `machines` | Machines are created and destroyed to match the blocks; each runs its share of instructions. |
| `blocks` | Loose blocks fall. |
| `bodies` | Entities are spawned, move and expire. |
| `terrain` | Chunks are fetched, sent for meshing, saved and forgotten. |
| `publish` | A snapshot goes to each client. |

Each step is timed, and the times travel to clients with the statistics
in every snapshot; the page shows the costliest. That is the first place
to look when a tick is slow.

A message can be read until the end of the tick after the one it was
written in, so a system that runs earlier in the tick than the writer
still hears it, one tick later, exactly once.

### State

| Resource | Holds |
|---|---|
| `Terrain` | Loaded chunks and what the mesher knows of each. |
| `Blocks` | The block table: names, colours, and the properties the rules read (`solid`, `interactive`, `falls`, `hardness`). |
| `Clock` | The tick. The calendar is a pure function of it (`rve_protocol::calendar`). |
| `Geology` | The world generator, kept for what it knows of any place: its climate. |
| `Machines` | Every in-game computer, by id and by position. |
| `DeviceBus` | Device types registered by mods, and calls in flight. |
| `Anchors` | What the world is kept loaded around this tick: players, and machines. |
| `Archive` | The simulation's side of the world's store. |
| Entities | Players and physical bodies are ECS entities with components. |

Machines are a resource rather than entities because they are ticked in a
fixed order and need each other (radio) and the terrain at the same time;
a map by id expresses that directly.

## Work off the simulation's thread

Generating a chunk and meshing one are pure functions and by far the
most expensive things the engine does. They are packaged as messages: a
`Job` goes out, a `Done` comes back (`rve-voxel::jobs`). The simulation
sends jobs to an address and does not know what is behind it:

- By default, a `LocalWorker`: an actor in the simulation's own isolate.
  This is what tests and the profiler use, and what a browser falls back
  to if it cannot start workers from a worker.
- In the browser, a pool: the simulation worker starts one terrain worker
  for each processor it can spare (`rve-jobs-web`, a module of under a
  hundred kilobytes that contains none of the simulation) and gives each
  job to the one with the fewest unfinished. Jobs and results cross as
  transferred buffers.

Which worker gets a job is decided by a `Balancer` that both kinds of
address share. Generation jobs for one column of chunks go to the same
worker while it is not far behind the others, because a worker keeps the
heights and climate of the columns it has worked out (`ColumnCache`, up
to 192 stacks) and a chunk below one it already made costs
little more than filling in its blocks. A worker's results do not depend
on what it has cached: the golden tests in `rve-voxel/tests/golden.rs`
pin the bytes of generated chunks and meshes, so a change that makes
them faster cannot also make them different.

A tick therefore never waits for terrain, and a world appears as fast as
the computer has processors. The simulation keeps only a bounded number
of jobs under way for each worker, so that a player who turns around is
not stuck behind a queue of work for the place they left.

## Saving

The simulation does not know where a world is kept. It talks to a
**store**: something that holds named records of bytes and answers three
messages (list, load, write). In the browser that is IndexedDB, one
database per seed; in tests a map in memory; on a server it would be
files. `Sim::with_store` is the whole of the wiring.

Inside the simulation, each subsystem owns the records under its own
prefix and their format:

| Records | Owner | Hold |
|---|---|---|
| `world` | the shell | The seed and the tick. |
| `player/<client>` | players | Where each player was last seen. |
| `chunk/<x>/<y>/<z>` | terrain | Chunks somebody changed. Untouched terrain is not saved; it is generated again. |
| `machine/<id>` | machines | A machine's disk, label, place, facing and cargo. |
| `mod/<id>` | mods | What a mod put in its storage. |

Three rules make this hold up over time:

- **A save is a moment.** Every five seconds a tick is *due*. On that
  tick each subsystem writes what changed since it last did, and
  everything written in one tick is committed together or not at all. A
  turtle is never saved in one place and its block in another.
- **Records say what they are.** Each starts with a version byte, and a
  record nobody can read is treated as absent: the world starts, made
  anew where it could not be read. Saved terrain names its blocks, because
  block ids are handed out as mods register and differ between sessions;
  a block whose mod is not loaded is kept under its name until the mod
  returns.
- **Only what is needed is in memory.** Everything but chunks is read
  before the first tick. Chunks are read when someone comes near, and a
  changed chunk nobody is near is written and forgotten.

Not saved: entities in flight, the memory of running machines (a machine
that was on starts again from its disk, as after a power cut), mods'
timers, and which mods were loaded.

## The three sandboxes

| | Engine | Mod | Program |
|---|---|---|---|
| Written in | Rust | anything that compiles to WebAssembly | Lisp |
| Written by | engine developers | mod authors | players, in the game |
| Runs in | the simulation | `wasmi`, an interpreter | `rve-lisp`, a bytecode VM |
| CPU budget | — | fuel per event handler | instructions per tick, shared fairly |
| Memory budget | — | 64 MiB linear memory | 4 MiB heap, 256 KiB disk |
| Reaches the world through | — | commands and calls, gated by permissions | devices on its bus |
| When it misbehaves | — | handler rolled back, mod restarted, then switched off | process ends; machine halts on out-of-memory |
| Can be recovered by | — | reloading the mod | ctrl-c, restart, safe mode |

Both guest runtimes are interpreters on purpose. An interpreter can count
what it executes, so a runaway guest is stopped at the same point on every
computer, in the browser as on a server. A JIT, or the browser's own
WebAssembly engine, cannot promise that.

### Capabilities

Nothing is ambient. A mod can do what its manifest asks for and the
embedder's policy grants, and nothing else; the permissions are checked on
every command. A program can do what the devices on its machine's bus
offer, and which devices are there depends on where the machine stands. A
computer has a sensor and a radio; a turtle also has a motor; a machine
against a mod's device block has that device. There is no call by which a
program reaches a mod, another machine's memory, or the engine, other than
these.

## Machines in the world

`rve-sim::machines` gives `rve-machine` a body. A machine exists wherever a
`core:computer` or `core:turtle` block does, whoever placed it. Each tick:

1. Answers to device calls that have arrived are handed to the processes
   waiting for them.
2. Radio messages sent last tick are delivered to machines in range.
3. Each machine, in id order, completes the turtle action that is due and
   then runs at most its share of instructions with its bus plugged in.
4. Screens that changed are sent to the players watching them.

Turtle actions are a queue with one entry under way, carried out at a known
tick. Several processes on one turtle cannot make it work faster, and what
a turtle does is as deterministic as the rest of the tick.

A call from a machine to a mod's device crosses two sandboxes: the program
parks, the request waits on the `DeviceBus` for the next mod phase, the mod
answers in its handler, and the program resumes with the result a tick
later. If the mod crashes, is unloaded or stays silent, the call completes
with an error; a program is never left waiting forever.

## The world

The generator (`rve-voxel::worldgen`) is a pure function of the seed and a
position. It borrows its outlook from TerraFirmaCraft: the world is not
decoration over uniform stone.

- **Climate** (temperature and rainfall, varying over hundreds of blocks,
  colder with height) decides the surface and how thick the forest is.
- **Rock** comes in three strata (sedimentary over metamorphic over
  igneous) with two kinds of each by region, uplifted under mountains.
- **Ore** lies in veins, and which ore a vein holds depends on its host
  rock.
- **Blocks have properties the rules read.** Sand and gravel fall when
  their footing goes. Rock is harder than soil, and takes a turtle longer.
- **Time passes.** A day is twenty minutes, a year thirty-two days in four
  seasons, and the temperature a sensor reads follows both.

A loaded chunk keeps its blocks as a small **palette** of the kinds it
contains and an index into it for each block, packed into as few bits as
the palette needs. A chunk of one kind (air, deep rock) takes a few bytes,
a typical surface chunk a few kilobytes, about a seventh of what a plain
array of block ids would. The mesher works on a padded copy of a chunk
and its neighbours' borders and finds faces a row of blocks at a time
with bitmasks, rather than block by block.

## Determinism

The simulation is meant to be replayable: the same inputs in the same
ticks give the same world. The rules that keep it so:

- Time is the tick count. Nothing in the simulation reads a clock. (The
  one clock is for reporting how long a tick took.)
- Guests are metered in instructions, never in time.
- Guests have no randomness of their own: mods seed a generator from the
  world; a machine's generator is seeded from its id and boot tick.
- Iteration order never comes from a hash map. Machines run in id order,
  mods in load order, timers in the order they were set, Lisp tables in
  key order.
- Systems run in an order fixed by the steps and by the order in which
  subsystems are installed, never one a scheduler picked.
- Work done elsewhere (terrain generation, meshing) is either a pure
  function of its inputs or presentation only. When its results arrive
  does vary; what they are does not.

## Extending the engine

- **A new rule of the world** is a subsystem: a module in `rve-sim` with
  an `install` function, called from `Sim::new`. It adds systems to the
  steps they belong in, listens for the messages it cares about, and, if
  it has something worth keeping, reads and writes records under its own
  prefix through the `Archive`. `loose.rs` is the smallest example.
- **A new block property** goes in `BlockDef` (`rve-protocol`), with a
  builder method; mods get it for free. The subsystem that reads it
  decides what it means.
- **A new message between client and simulation** is a variant at the end
  of `ClientToSim` or `SimToClient`, and a higher `PROTOCOL_VERSION`.
- **A new thing mods can do** is a variant at the end of `ModCommand` or
  `ModCall`, a permission if it needs one, a method on the SDK's `Host`,
  and a section in `mod-api.md`. Appending variants does not change the
  interface version.
- **A new built-in device** is a branch in `WorldBus` (`rve-sim::machines`)
  plus, if it deserves one, a library in `rom/lib/<kind>.lisp` and a page
  in `rom/help/`. Machines load the library for each kind of device they
  find.
- **A new device from a mod** needs no engine change at all:
  `register_device` in the mod, and it appears on the bus of any machine
  placed against the block.
- **A new host** (a dedicated server, say) implements what `rve-sim-web`
  does: create a `Sim`, give it a store and somewhere to send jobs,
  connect clients' addresses, send `Tick` on a timer.

## What is not there yet

See the README's list of known limits. The ones that shape the
architecture: there is one player and no network transport, and a world
remembers its mods' data but not which mods it had.
