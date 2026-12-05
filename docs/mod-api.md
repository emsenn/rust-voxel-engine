# Mod interface, version 2

This is the reference for writing mods and for hosting them. It describes
the interface as the engine implements it today. The definitions it refers
to are in `crates/rve-protocol/src/modabi.rs` and
`crates/rve-protocol/src/manifest.rs`; where this document and the code
disagree, the code is right and this document has a bug.

Contents:

1. [What a mod is](#1-what-a-mod-is)
2. [Life of a mod](#2-life-of-a-mod)
3. [A tick, from a mod's point of view](#3-a-tick-from-a-mods-point-of-view)
4. [Handlers are transactions](#4-handlers-are-transactions)
5. [The manifest](#5-the-manifest)
6. [Permissions](#6-permissions)
7. [Events](#7-events)
8. [Commands](#8-commands)
9. [Calls](#9-calls)
10. [Blocks](#10-blocks)
11. [Entities](#11-entities)
12. [Timers](#12-timers)
13. [Storage](#13-storage)
14. [Messages between mods](#14-messages-between-mods)
15. [Devices](#15-devices)
16. [The Rust SDK](#16-the-rust-sdk)
17. [The binary interface](#17-the-binary-interface)
18. [Limits](#18-limits)
19. [Determinism](#19-determinism)
20. [Versioning](#20-versioning)
21. [Known gaps](#21-known-gaps)

## 1. What a mod is

A mod is a WebAssembly module that the engine runs as a **guest actor**:

- It has private state. The engine cannot see it and other mods cannot
  touch it.
- It receives **events**, one at a time, in order.
- It affects the world only by sending messages back: **commands**, which
  are queued, and **calls**, which are answered at once and are limited to
  reads and registration.

A mod shares no memory with the engine. Everything that crosses the boundary
is a value from `rve-protocol`, encoded with
[postcard](https://postcard.jamesmunns.com/wire-format).

Mods run inside the simulation, wherever that is: in a browser worker today,
on a server later. They run in an interpreter (`wasmi`) that meters
execution, in the browser too, so a mod behaves the same in both places and
cannot stall either.

A mod is identified by the `id` in its manifest. The id is also its
namespace: its blocks are named `<id>:…` and the topics it publishes are
named `<id>:…`.

## 2. Life of a mod

1. **Load.** A client sends the module's bytes. The host reads the
   [manifest](#5-the-manifest) from a custom section, without running any of
   the module's code. A module with no manifest, an invalid one, or one
   built for a different interface version is rejected.
2. **Grant.** The host computes the mod's permissions: what the manifest
   asks for, filtered by the embedder's policy (`SimConfig::mod_policy`; by
   default everything asked for is granted).
3. **Instantiate.** The runtime compiles and instantiates the module.
4. **Start.** The first event a fresh instance receives is `Start`, with the
   reason: `Loaded`, `Reloaded` or `Restarted`. The mod registers its
   blocks and asks for the events it wants.
5. **Run.** Events arrive during the mod phase of each tick.
6. **Crash.** If a handler traps, runs out of fuel, grows its memory past
   the limit, or sends something malformed, the instance is discarded. The
   supervisor makes a fresh instance from the same bytes and sends it
   `Start { reason: Restarted }`. After three restarts the mod is switched
   off. Crashes are forgiven after 1200 ticks (one minute) without one.
7. **Reload.** Loading a module whose id is already running replaces the
   running instance. The new one receives `Start { reason: Reloaded }`.
8. **Unload.** A client asks for it by id.

What survives what:

| | crash and restart | reload | unload, then load |
|---|---|---|---|
| The mod's own memory | no | no | no |
| Subscriptions, watches, listens, timers | no | no | no |
| [Storage](#13-storage) | yes | yes | yes, and it is saved with the world |
| Blocks it registered | yes | yes | yes |
| Entities it spawned | yes | yes | yes |
| Device registrations | yes | no (register again in `Start`) | no |
| Unanswered device calls | fail | fail | fail |

A fresh instance always starts from nothing and asks again for what it
wants. Storage is the only thing it gets back.

## 3. A tick, from a mod's point of view

The simulation advances 20 times a second. Each tick has three phases:

1. **Input.** What clients sent is applied to the world.
2. **Mods.** Each mod, in the order the mods were loaded, handles the
   events in its mailbox.
3. **Simulate.** The world-changing commands the mods queued are applied
   (mods in load order, each mod's commands in the order sent), then the
   in-game machines run, loose blocks fall, entities move, and so on.

Within one tick a mod's mailbox is filled in this order:

1. `Start`, if the instance is new
2. `Tick`
3. `Timer`, for timers that are due, earliest first, then in the order set
4. world events since the last mod phase: players joining and leaving, then
   block changes, then block uses, then expired entities
5. `Message`, for what was published in the previous tick
6. `DeviceCall`, for requests made since the last mod phase

An event is delivered only if the mod has asked for its kind (see
[Events](#7-events)). That is checked at the moment of delivery, so a
subscription made in `Start` already applies to the `Tick` that follows it
in the same mailbox.

Consequences worth knowing:

- All mods see the same world during a mod phase. Nothing a mod queues
  changes the world until every mod has run.
- A read in a handler does not show what that handler has queued.
- A block a mod sets in tick *T* is reported back (to it and to others) as
  `BlockChanged` in tick *T + 1*.
- A message published in tick *T* is delivered in tick *T + 1*.
- A timer set in tick *T* with a delay of *n* fires in tick *T + n*.

## 4. Handlers are transactions

While a handler runs, its commands are only collected. When it returns
normally, they take effect:

- commands about the mod itself (`Subscribe`, `Watch`, `Listen`,
  `SetTimer`, `StorageSet`, `Publish`, `DeviceReply`, `Log`, `Announce`)
  as soon as the handler returns;
- commands that change the world (`SetBlock`, `Spawn`) in the simulate
  phase of the same tick.

When a handler fails, **everything it queued is discarded.** No block is
set, no timer armed, no value stored. The one exception is `Log`: log lines
sent before the failure are kept, because that is how an error message gets
out (the SDK sends a panic's message this way).

So a mod's state in storage and the world never reflect half a handler.

Calls are not part of the transaction. The two that have effects,
`RegisterBlock` and `RegisterDevice`, happen immediately and are idempotent.

## 5. The manifest

The manifest is a WebAssembly custom section named `rve.manifest`. Its
contents are UTF-8 text with one `key = value` per line:

```text
id = tnt
version = 0.1.0
api = 2
name = TNT
description = A block that explodes two seconds after it is placed.
permissions = blocks world entities
```

| key | required | meaning |
|---|---|---|
| `id` | yes | Identity and namespace. `[a-z][a-z0-9_]*`, at most 32 characters. `core` is reserved. |
| `version` | yes | Free text, shown to players. |
| `api` | yes | Interface version the mod was built for. Must be `2`. |
| `name` | no | Display name. Defaults to the id. |
| `description` | no | One line. |
| `authors` | no | Free text. |
| `permissions` | no | Space-separated names from the [table below](#6-permissions). An unknown name is an error. |

Rules: text before the first `=` is the key, the rest is the value, and both
are trimmed. Blank lines and lines starting with `#` are ignored. Unknown
keys are ignored. If a key appears more than once, the last one wins. A
value is at most 512 bytes.

The Rust SDK writes the section for you ([`export!`](#16-the-rust-sdk)).
From other languages, add the section with whatever your toolchain offers;
in the text format it is `(@custom "rve.manifest" "id = …\n…")`.

## 6. Permissions

Reading the world and writing to the log are always allowed. Everything
else needs a permission.

| name | allows |
|---|---|
| `blocks` | `RegisterBlock` |
| `world` | `SetBlock` |
| `entities` | `Spawn` |
| `chat` | `Announce` |
| `players` | the `Players` call; subscribing to `PLAYERS` (join and leave events) |
| `storage` | `StorageGet`, `StorageSet` |
| `messages` | `Publish` (listening needs no permission) |
| `devices` | `RegisterDevice`, `DeviceReply` |

A mod has a permission if its manifest asks for it **and** the host's policy
grants it. The policy can take away, never add.

Anything attempted without its permission is refused: a command is dropped,
a call returns `ModReply::Error`. The first refusal of each permission is
written to the log as an error on the mod's behalf; later ones are silent.
A `Subscribe` that includes `PLAYERS` without the permission keeps its other
topics.

The granted permissions are reported to clients when the mod loads, so a
page can show players what a mod may do.

## 7. Events

`ModEvent`, engine → mod. The number is the variant's index in the encoding.

| # | event | fields | delivered when |
|---|---|---|---|
| 0 | `Start` | `abi: u32`, `tick: u64`, `reason: StartReason` | always, first |
| 1 | `Tick` | `tick: u64` | subscribed to `TICK` |
| 2 | `Timer` | `token: u64` | always (the mod set the timer) |
| 3 | `BlockChanged` | `pos`, `old`, `new: BlockId`, `cause: Cause` | subscribed to `BLOCKS`, or watching `old` or `new` |
| 4 | `BlockUsed` | `player: u32`, `pos`, `block: BlockId` | subscribed to `BLOCKS`, or watching `block` |
| 5 | `EntityExpired` | `tag: u32`, `pos`, `vel: Vec3` | subscribed to `ENTITIES`; only for entities the mod spawned |
| 6 | `PlayerJoined` | `player: u32` | subscribed to `PLAYERS` |
| 7 | `PlayerLeft` | `player: u32` | subscribed to `PLAYERS` |
| 8 | `Message` | `from: String`, `topic: String`, `payload: Bytes` | listening to `topic` |
| 9 | `DeviceCall` | `call: u64`, `pos`, `method: String`, `args: Vec<Datum>` | always (the mod registered the device) |

`StartReason` is `Loaded` (0), `Reloaded` (1) or `Restarted` (2).

`Cause` says who changed a block: `Player(id)` (0); `Mod { own }` (1), where
`own` is true if it was the mod receiving the event; `Engine` (2), the
world's own rules, such as a loose block falling; or `Machine(id)` (3), an
in-game machine, such as a turtle digging. A mod that reacts to block
changes by changing blocks should check the cause, or it will react to
itself.

`Topics` is a bit set: `TICK` = 1, `BLOCKS` = 2, `ENTITIES` = 4,
`PLAYERS` = 8.

Prefer the narrow ways of asking. A mod that subscribes to `TICK` runs 20
times a second for as long as it is loaded, and one that subscribes to
`BLOCKS` runs for every block edit in the world. A timer and a watch on the
mod's own block types usually do the same job for nothing.

## 8. Commands

`ModCommand`, mod → engine, queued until the handler returns (see
[transactions](#4-handlers-are-transactions)).

| # | command | fields | effect | permission |
|---|---|---|---|---|
| 0 | `Log` | `level: LogLevel`, `text` | A line in the players' log, attributed to the mod. | — |
| 1 | `Subscribe` | `Topics` | Replaces the set of topics the mod receives. | `players` for `PLAYERS` |
| 2 | `Watch` | `block: BlockId` | Also deliver block events involving this block type. Adds to earlier watches. | — |
| 3 | `SetBlock` | `pos`, `block` | Replaces a block. Ignored where the world is not loaded or the block id is unknown. | `world` |
| 4 | `Spawn` | `SpawnEntity` | See [Entities](#11-entities). | `entities` |
| 5 | `Announce` | `text` | Shows a line to every player. | `chat` |
| 6 | `SetTimer` | `delay: u32`, `token: u64` | See [Timers](#12-timers). | — |
| 7 | `StorageSet` | `key`, `value: Option<Bytes>` | Stores a value; `None` deletes the key. | `storage` |
| 8 | `Publish` | `topic`, `payload: Bytes` | Publishes on `<id>:<topic>`. | `messages` |
| 9 | `Listen` | `topic` | Receive what is published on this full topic name. Adds to earlier listens. | — |
| 10 | `DeviceReply` | `call: u64`, `result: Result<Datum, String>` | Completes a device call. | `devices` |

`LogLevel` is `Debug` (0), `Info` (1), `Warn` (2) or `Error` (3). Log and
announcement text longer than 1024 bytes is cut.

## 9. Calls

`ModCall`, mod → engine, answered with a `ModReply` before the call returns.

| # | call | reply | notes | permission |
|---|---|---|---|---|
| 0 | `RegisterBlock(BlockDef)` | `Block(id)` | Registers a block type or updates it. Immediate. | `blocks` |
| 1 | `BlockByName(String)` | `MaybeBlock(Option<id>)` | | — |
| 2 | `BlockInfo(BlockId)` | `Def(Option<BlockDef>)` | | — |
| 3 | `GetBlock(BlockPos)` | `Block(id)` | Air where the world is not loaded. | — |
| 4 | `SurfaceHeight { x, z }` | `Height(Option<i32>)` | Highest solid block of a loaded column. | — |
| 5 | `Players` | `Players(Vec<PlayerInfo>)` | Id, position and view direction of each. | `players` |
| 6 | `StorageGet { key }` | `Bytes(Option<Bytes>)` | What earlier handlers stored. | `storage` |
| 7 | `RegisterDevice { block, kind, doc, methods }` | `Ok` | See [Devices](#15-devices). Immediate. | `devices` |
| 8 | `Climate(BlockPos)` | `Climate(Climate)` | See [Climate and the calendar](#climate-and-the-calendar). Known for any position, loaded or not. | — |

`ModReply` variants in order: `Ok` (0), `Block` (1), `MaybeBlock` (2),
`Def` (3), `Height` (4), `Players` (5), `Bytes` (6), `Error(String)` (7),
`Climate` (8).
Any call can be answered with `Error`: it was malformed, not permitted, or
its arguments were refused. The text says which.

## 10. Blocks

A block type is a `BlockDef`:

| field | meaning |
|---|---|
| `name` | `"<mod id>:<block>"`, at most 64 bytes. A mod can only register names in its own namespace. |
| `color` | RGB of the faces. |
| `top_color` | RGB of the upward face, if different. |
| `solid` | Whether entities and rays collide with it. |
| `glow` | Drawn at full brightness. |
| `interactive` | A player who "places" against it uses it instead. |
| `falls` | The block drops when nothing solid is beneath it, like sand. |
| `hardness` | Ticks an in-game machine takes to dig it. 10 unless set; the core blocks range from 1 (leaves) to 22 (granite). |

`RegisterBlock` returns the block's `BlockId`. Ids are assigned in
registration order and are only valid in the running world; the durable
identity of a block is its name. Registering a name again returns the same
id and updates the definition, so a mod registers its blocks in every
`Start`. Blocks are never unregistered: when a mod is unloaded its blocks
stay in the world and in the table.

A saved world records its blocks by name. When it is opened again a mod's
block may well get another id than last time, and a mod should not store
ids, only names. Blocks whose mod has not been loaded yet stand in the
world as plain placeholders under their name, and become themselves again
when the mod registers them.

**Interactive blocks.** When a player right-clicks while aiming at a block
whose definition is `interactive`, nothing is placed. Instead `BlockUsed` is
delivered to the mods that watch the block (or subscribe to `BLOCKS`).
Holding shift places as usual.

**Loose blocks.** A block whose definition `falls` drops to the first
solid footing below it when what it stood on is removed, or when it is
placed over a gap. The block above it follows in the next tick, so a
column comes down one block per tick. Each move is reported as two
`BlockChanged` events with cause `Engine`.

**Machine blocks.** `core:computer` and `core:turtle` are in-game
computers: the engine runs a machine wherever one of these blocks is,
whoever put it there. A mod with the `world` permission that sets one
creates a machine; replacing the block destroys it.

### Climate and the calendar

`Climate(pos)` answers with the weather at a position:

| field | meaning |
|---|---|
| `temperature` | Degrees Celsius, now: the place's mean, shifted by the season and the time of day. |
| `mean_temperature` | Degrees Celsius averaged over the year. Falls with height. |
| `rainfall` | Millimetres a year, from 0 to 2000. |

Climate is a property of the place, decided by the world's seed, so it is
known where the world is not loaded.

The date is a function of the tick alone, and a mod already knows the tick
(from `Start` and `Tick`). `rve_protocol::calendar`, re-exported as
`rve_mod::calendar`, does the arithmetic: `Date(tick)` has `day()`,
`year()`, `season()`, `hour()`, `daylight()` and `temperature_offset()`. A
day is 24 000 ticks (twenty minutes), a season eight days, a year four
seasons. A new world starts at tick 150 000: six in the morning, late in
spring.

## 11. Entities

`Spawn` creates a simple physical entity, drawn as a cube in a block's
colour:

| field | meaning |
|---|---|
| `pos`, `vel` | Position in blocks; velocity in blocks per second. |
| `block` | Block whose colour and glow the cube takes. |
| `scale` | Edge length in blocks; clamped to 0.05–4. |
| `gravity` | Downward acceleration, blocks per second squared. |
| `lifetime` | Ticks until it is removed; clamped to 1–6000. |
| `tag` | Echoed in `EntityExpired`. Its meaning is the mod's. |

Entities bounce off solid blocks. When one reaches the end of its lifetime,
the mod that spawned it receives `EntityExpired` with its last position and
velocity (if subscribed to `ENTITIES`). A spawn is dropped if a value is not
finite or the world already holds 20 000 entities.

## 12. Timers

`SetTimer { delay, token }` delivers `Timer { token }` after `delay` ticks.
A delay of 0 is treated as 1: a timer never fires in the tick it was set.
Timers due in the same tick fire in the order they were set.

Timers cannot be cancelled; ignore the ones you no longer want (keep the
tokens that are still meaningful, and return early for the rest). Timers do
not survive a restart or a reload. If something must survive, record it in
storage and set the timer again in `Start`.

## 13. Storage

Each mod has a private key–value store, kept by the host under the mod's id.

- Keys are strings of at most 128 bytes. Values are bytes.
- A mod may hold 1 MiB in total (keys plus values). A write that would
  exceed that is dropped and an error is logged.
- `StorageSet` is a command: it takes effect when the handler returns, and
  not at all if the handler fails. `StorageGet` in the same handler still
  returns the old value.
- Storage survives crashes, reloads and unloading, and it is saved with
  the world: a mod loaded into a world it has been in before finds what
  it stored there. It is the only thing a mod keeps between sessions;
  timers, subscriptions and device registrations are set up again in
  `Start`.

Because writes commit with the handler, a pattern like "read a counter, add
one, store it" is safe against crashes in between.

## 14. Messages between mods

Mods talk to each other by publishing.

- `Publish { topic, payload }` sends `payload` on the topic
  `<publisher's id>:<topic>`. A mod can only publish in its own namespace.
  `topic` is 1 to 64 bytes.
- `Listen { topic }` asks for a full topic name, such as `weather:storm`.
  Listening needs no permission. A mod may listen to its own topics.
- Each listener receives `Message { from, topic, payload }` in the tick
  after the one in which it was published. `from` is the publisher's id.

Messages are not queued for mods that are not listening at the time of
delivery, and there is no reply mechanism other than publishing back. The
payload format is between the two mods; the SDK offers postcard.

## 15. Devices

A device is a block type with methods that can be called from inside the
game. The callers are the in-game computers ([machines.md](machines.md)): a
machine standing against a device block finds it on its bus, named after
the side it is on, and a program calls it:

```lisp
(device/call "north" :fire 40)
```

A mod supplies the things machines can be attached to. This is the only
way a player's program and a mod can reach each other.

**Registering.** `RegisterDevice { block, kind, doc, methods }` makes every
block of type `block` a device. The block must be one the mod registered.
`kind` names the sort of device (`"detonator"`, 1 to 32 bytes). `doc` and
`methods` (name and one line of documentation each, at most 64) are for the
people who will program against it. Registering again replaces the
description.

**Being called.** A call arrives as
`DeviceCall { call, pos, method, args }`: which block, which method, and
the arguments as [`Datum`](#datum) values. The mod answers with
`DeviceReply { call, result }`, where `result` is `Ok(Datum)` or
`Err(String)`. It may answer in the same handler or in a later one.

A call always completes for the caller. If the mod has not answered within
100 ticks, or crashes, or is unloaded or reloaded, the call completes with
an error. A reply to a call that has already completed is ignored.

Method names and arguments are not checked by the engine against `methods`;
the mod decides what it accepts. `doc` and `methods` are what a player sees
when they type `help north` at the machine, so write them for that reader.

A program passes Lisp values and gets Lisp values back. Numbers, strings,
keywords, vectors and tables cross as the corresponding `Datum`; functions
cannot cross. A `List` arrives in the program as a vector and a `Map` as a
table.

### Datum

`Datum` is the value type shared with things that are not written against
the engine's Rust types.

| # | variant | notes |
|---|---|---|
| 0 | `Nil` | |
| 1 | `Bool(bool)` | |
| 2 | `Int(i64)` | |
| 3 | `Float(f64)` | |
| 4 | `Str(String)` | Text. |
| 5 | `Key(String)` | A symbolic constant, such as `north` or `ok`; distinct from text. |
| 6 | `List(Vec<Datum>)` | |
| 7 | `Map(Vec<(Datum, Datum)>)` | Entries keep their order. |

### On the engine's side

Code in the simulation reaches devices through the `DeviceBus` resource
(`rve_sim::DeviceBus`), not through the mod host:

- `device_at(block)` returns the `DeviceDef` (owner, kind, doc, methods) for
  a block type, if it is a device.
- `request(pos, block, method, args)` queues a call and returns its id.
- `take_reply(id)` returns the `Result<Datum, String>` of one call, once it
  has completed; `take_replies()` returns everything that has completed.

A request made in one tick is delivered to the mod in the next mod phase, so
the earliest a reply can be collected is after that phase. The machines
(`rve_sim::machines`) are the bus's caller in the engine: a program that
calls a mod's device waits one tick for the answer.

## 16. The Rust SDK

`crates/rve-mod` hides the binary interface behind a trait.

`Cargo.toml`:

```toml
[package]
name = "doorbell"
version = "0.1.0"
edition = "2024"

[lib]
crate-type = ["cdylib"]

[dependencies]
rve-mod = { path = "../../crates/rve-mod" }
```

`src/lib.rs`:

```rust
use rve_mod::prelude::*;

/// A button that rings when pressed, and counts how often.
#[derive(Default)]
struct Doorbell {
    button: BlockId,
    rings: u32,
}

impl Mod for Doorbell {
    fn start(&mut self, host: &mut Host, _reason: StartReason) {
        let def = BlockDef::new("doorbell:button", [220, 180, 60]).interactive();
        self.button = host.register_block(def).expect("register the button");
        host.watch(self.button);
        // The count outlives reloads and crashes.
        self.rings = host.load("rings").unwrap_or(0);
    }

    fn block_used(&mut self, host: &mut Host, used: BlockUse) {
        self.rings += 1;
        host.save("rings", &self.rings);
        host.announce(format!("Ding dong! Player {} rang ({} so far).", used.player, self.rings));
    }
}

rve_mod::export! {
    mod: Doorbell,
    id: "doorbell",
    name: "Doorbell",
    description: "A button that rings when pressed.",
    permissions: "blocks chat storage",
}
```

Build it:

```bash
cargo build --release --target wasm32-unknown-unknown
```

and drop the `.wasm` on the running page. A crate placed under `mods/` is
built and bundled by `cargo xtask build`.

### `export!`

`export!` makes a type the module's entry point and embeds the manifest.
`mod` and `id` come first. Any further `key: "value"` lines are written to
the manifest as they are. `version` defaults to the crate's version, and
`api` is filled in.

### `Mod`

Implement the handlers you need; the rest default to doing nothing.

| handler | event |
|---|---|
| `start(&mut self, host, reason)` | `Start` |
| `tick(&mut self, host, tick)` | `Tick` |
| `timer(&mut self, host, token)` | `Timer` |
| `block_changed(&mut self, host, BlockChange)` | `BlockChanged` |
| `block_used(&mut self, host, BlockUse)` | `BlockUsed` |
| `entity_expired(&mut self, host, Expired)` | `EntityExpired` |
| `player_joined(&mut self, host, player)` / `player_left` | `PlayerJoined` / `PlayerLeft` |
| `message(&mut self, host, Message)` | `Message` |
| `device_call(&mut self, host, DeviceRequest) -> Result<Datum, String>` | `DeviceCall`; the return value is the reply |

The mod's type is created with `Default` for every `Start`. A panic in a
handler is a crash: the SDK logs the panic message and the engine restarts
the mod.

### `Host`

| | methods |
|---|---|
| Events | `subscribe(topics)`, `watch(block)`, `after(ticks, token)` |
| Log | `log`, `warn`, `error`, `announce` |
| World | `set_block`, `spawn`, `register_block`, `block_id(name)`, `block_info(id)`, `block(pos)`, `surface_height(x, z)`, `climate(pos)`, `players()` |
| Storage | `storage_get`, `storage_set`, `storage_delete` (bytes); `load::<T>(key)`, `save(key, &T)` (any serde type, encoded with postcard) |
| Messages | `publish(topic, bytes)`, `publish_value(topic, &T)`, `listen(full_topic)`; `Message::value::<T>()` decodes |
| Devices | `register_device(block, kind, doc, &[(method, doc)])` |

Methods that take `&self` read and are answered at once. Methods that take
`&mut self` queue a command, except `register_block` and `register_device`,
which are immediate and return a `Result`.

For types kept in storage, derive serde's traits through the re-export so
the versions match: `#[derive(rve_mod::serde::Serialize)]` with
`#[serde(crate = "rve_mod::serde")]`.

`rve_mod::Rng` is a small seedable random number generator. Mods have no
clock and no entropy of their own; see [Determinism](#19-determinism).

The SDK does not expose replying to a device call from a later handler.
The binary interface allows it.

`mods/tnt` and `mods/fireworks` are complete examples. TNT shows `watch`,
timers and a device (the charge, which a computer fires); fireworks shows
entities, timers and storage.

## 17. The binary interface

A mod does not have to be written in Rust. The whole interface is one
custom section, three exports and three imports.

The module carries the [manifest](#5-the-manifest) in the custom section
`rve.manifest`.

The module exports:

| export | signature | purpose |
|---|---|---|
| `memory` | linear memory | The engine reads and writes messages here. |
| `rve_alloc` | `(len: i32) -> i32` | Returns a pointer to `len` writable bytes. |
| `rve_receive` | `(ptr: i32, len: i32)` | Handles one encoded `ModEvent`. The buffer is the mod's to free. |

The module imports, from the module `rve`:

| import | signature | purpose |
|---|---|---|
| `send` | `(ptr: i32, len: i32)` | Queues one encoded `ModCommand`. |
| `call` | `(ptr: i32, len: i32) -> i32` | Answers one encoded `ModCall`; returns the length of the reply. |
| `reply` | `(out: i32)` | Copies the encoded `ModReply` of the last `call` to `out`. |

Delivering an event goes like this: the engine calls `rve_alloc(len)`,
writes the encoded event at the returned pointer, and calls
`rve_receive(ptr, len)`. During that call the mod may call `send`, `call`
and `reply` as often as it likes. The engine copies what `send` and `call`
point at before returning, so the mod may reuse those buffers immediately.
`reply` exists so the mod can allocate a buffer of the right size after
learning the length from `call`.

A module's start function, if it has one, runs at instantiation with the
same fuel budget as a handler and without access to the engine.

**Encoding.** Messages are postcard: integers are variable-length (signed
ones zig-zag encoded), `f32` is four little-endian bytes, a string or byte
buffer is a length followed by the bytes, an `Option` is a 0 or 1 byte
followed by the value, a struct is its fields in order, and an enum is its
variant index followed by the variant's fields. The variant indices are the
numbers in the tables above. `BlockId` is a `u16`, `BlockPos` is three
`i32`, `Vec3` is three `f32`.

For example, `ModCommand::Log { level: Info, text: "hi" }` is the five
bytes `00 01 02 68 69`: variant 0, level 1, length 2, `h`, `i`. The test
suite contains a mod written by hand in the text format that sends exactly
that (`crates/rve-mod-wasmi/tests/mods.rs`).

An event a mod cannot decode should be ignored, not treated as an error: a
newer engine may send events an older mod does not know.

## 18. Limits

| what | limit | when exceeded |
|---|---|---|
| Execution per handler | 50 000 000 units of fuel natively, 20 000 000 in the browser | crash |
| Linear memory | 64 MiB | growth fails; usually a crash |
| Output of one handler (`send`) | 4 MiB | crash |
| Restarts | 3, forgiven after 1200 ticks without a crash | switched off |
| Log and announcement text | 1024 bytes | cut |
| Block name | 64 bytes | call refused |
| Block types, all mods together | 65 536 | call refused |
| Entities in the world | 20 000 | spawn dropped |
| Storage per mod | 1 MiB; keys 128 bytes | write dropped, error logged |
| Pending timers per mod | 4096 | timer dropped, error logged |
| Watched block types per mod | 256 | watch dropped, error logged |
| Topics listened to per mod | 64 | listen dropped, error logged |
| Topic name | 64 bytes | publish dropped, error logged |
| Device kind; methods per device | 32 bytes; 64 | call refused |
| Device call | 100 ticks to answer | completes with an error |
| Manifest value | 512 bytes | module rejected |

"Error logged" happens once per mod for the limits that drop a request;
after that, requests over a limit are dropped silently.

Fuel is roughly the number of WebAssembly instructions executed. The
runtime's limits are set by the embedder (`rve_mod_wasmi::Limits`).

## 19. Determinism

Given the same events, a mod should do the same thing. That is what lets a
world be replayed, or run in step on several machines. The interface is
built for it:

- A mod has no clock, no randomness and no I/O other than this interface.
- Events arrive in a defined order ([section 3](#3-a-tick-from-a-mods-point-of-view)).
- Commands are applied in a defined order.
- Execution is metered in fuel, not time, so a handler is cut off at the
  same point everywhere.

For randomness, seed `rve_mod::Rng` from something in the world, such as a
tick or a position.

Floating-point arithmetic inside WebAssembly is deterministic except for the
bit patterns of NaN. Do not branch on those.

## 20. Versioning

The interface has one version number, `ABI_VERSION`, which a mod states as
`api` in its manifest. A module is loaded only if the two are equal.

Changes that do **not** change the number:

- new variants at the end of `ModEvent`, `ModCommand`, `ModCall`, `ModReply`
  and `Datum`;
- new permissions, new manifest keys, new `Topics` bits;
- new limits being raised.

A mod built against an older revision of the same version keeps working:
it does not send what it does not know, and it ignores events it cannot
decode. A mod built against a newer revision that uses a command an older
engine does not know has sent something malformed, and is treated as
crashed.

Everything else changes the number: removing or reordering variants,
changing a variant's fields, changing an export or an import, changing the
encoding. Version 1 had no manifest and named mods by file; modules built
for it are rejected for lacking a manifest.

## 21. Known gaps

- A world remembers what its mods stored and the blocks they placed, but
  not which mods it had. Whoever opens the world loads them again.
- Timers cannot be cancelled.
- There are no events for chunks loading and unloading, and no way to ask
  whether a position is loaded other than reading it.
- Players can be listed but not moved, messaged individually, or given
  anything.
- A mod cannot depend on another mod or check that one is loaded; it can
  only listen for its messages.
- The policy hook decides permissions from the manifest alone. There is no
  interface for a player to approve them.
- A mod cannot add pages or libraries to the machines' ROM. A device's
  `doc` and `methods` are its whole manual.
- A mod cannot send an event to a machine unasked; it can only answer
  calls.
