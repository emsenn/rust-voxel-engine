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

## Layers

Dependencies point downwards only.

| Layer | Crates | Knows about |
|---|---|---|
| Vocabulary | `rve-protocol` | Nothing. Wire types, the mod interface, the calendar. `no_std`. |
| Kernels | `rve-actor`, `rve-voxel`, `rve-lisp` | The vocabulary at most. Actors; chunks, meshing and terrain; a Lisp. |
| Machine | `rve-machine` | `rve-lisp`. A computer: processor, screen, disk, bus. Nothing about voxels. |
| Simulation | `rve-sim` | Everything above. The ECS world, the mod host, machines in the world. No platform. |
| Guests | `rve-mod`, `mods/*` | The vocabulary only. Mods never link the engine. |
| Runtimes | `rve-mod-wasmi` | The simulation's `ModRuntime` trait. Executes mods. |
| Platform | `rve-sim-web`, `rve-client-web`, `web/` | The browser. Hosts the simulation in a worker; renders; draws the page. |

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

Nothing in the client messages assumes `postMessage`; the same pair is
meant to cross a WebSocket.

## Actors

`rve-actor` is the unit of concurrency. An actor has private state and a
mailbox and is reached through an `Addr<M>`. An address may lead to an
actor in the same isolate or to a proxy that encodes the message and posts
it elsewhere; the sender cannot tell. Terrain generation and meshing are
separate actors for that reason: they can move to other workers without
the simulation changing. The scheduler is cooperative and hands out one
message at a time, so the worker can run actors in short slices and stay
responsive.

The same model appears twice more, at smaller scales. A **mod** is a guest
actor: private memory, a mailbox of events, effects only by message,
supervised restarts. A **process** inside a machine is an actor again:
`spawn`, `send`, `receive`, `monitor`. One idea, three sizes.

## The simulation

The `Sim` actor wraps an ECS world (`bevy_ecs`). The ECS holds all game
state and never does I/O or holds an address; a thin shell turns incoming
messages into ECS input and drains an outbox afterwards.

One tick, twenty times a second:

1. **Input.** Queued client messages are applied: movement, block edits,
   terminal input, mod loading.
2. **Mods.** Each mod handles the events addressed to it, in load order.
   Mods read the world but only *queue* changes. Each handler is a
   transaction: if it traps or runs out of fuel, what it queued is dropped.
3. **Simulate.** In order: mod commands are applied; machines are created
   and destroyed to match the blocks, then each runs its share of
   instructions; loose blocks fall; entities move; chunks are scheduled for
   generation and meshing; a snapshot goes to each client.

Systems communicate through ECS messages (`BlockChanged`, `BlockUsed`,
`EntityExpired`) rather than by calling each other. A turtle that digs, a
player who digs and a mod that digs all produce the same `BlockChanged`,
and gravity, the mod host and the machine index react to it without
knowing who did it.

### State

| Resource | Holds |
|---|---|
| `Terrain` | Loaded chunks and what the mesher knows of each. |
| `Blocks` | The block table: names, colours, and the properties the rules read (`solid`, `interactive`, `falls`, `hardness`). |
| `Clock` | The tick. The calendar is a pure function of it (`rve_protocol::calendar`). |
| `Geology` | The world generator, kept for what it knows of any place: its climate. |
| `Machines` | Every in-game computer, by id and by position. |
| `DeviceBus` | Device types registered by mods, and calls in flight. |
| Entities | Players and physical bodies are ECS entities with components. |

Machines are a resource rather than entities because they are ticked in a
fixed order and need each other (radio) and the terrain at the same time;
a map by id expresses that directly.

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
- Work done by other actors (terrain generation, meshing) is either a pure
  function of its inputs or presentation only.

## Extending the engine

- **A new block property** goes in `BlockDef` (`rve-protocol`), with a
  builder method; mods get it for free. The system that reads it lives in
  `rve-sim::ecs`.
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
  does: create a `Sim`, connect clients' addresses, send `Tick` on a timer.

## What is not there yet

See the README's list of known limits. The ones that shape the
architecture: nothing is saved (worlds, mods' storage and machines' disks
live in memory), there is one player and no network transport, and terrain
generation and meshing still share the simulation's worker.
