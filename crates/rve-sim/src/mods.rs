//! Hosting mods.
//!
//! A mod is a guest actor. It owns private state the engine cannot see, has
//! a mailbox of [`ModEvent`]s, and affects the world only by sending
//! messages back. The engine schedules it at a fixed point of every tick and
//! supervises it: a mod that crashes is restarted with fresh state, and one
//! that keeps crashing is switched off. Neither takes the simulation down.
//!
//! How a mod's code is actually executed is behind [`ModRuntime`], so the
//! same host logic drives the browser's WebAssembly engine, an interpreter
//! on a server, or a plain Rust value in tests.

use std::{cell::Cell, collections::VecDeque, ptr::NonNull, rc::Rc};

use bevy_ecs::world::World;
use rve_protocol::{
    BlockId, LogLevel,
    client::{ModStatus, SimToClient},
    decode, encode,
    modabi::{ABI_VERSION, Cause, ModCall, ModCommand, ModEvent, ModReply, PlayerInfo, Topics},
};

use crate::ecs::{
    Blocks, ChangeCause, Clock, Look, ModCommands, ModEvents, ModId, ModRequest, ModRequests, Outbox,
    Player, Position, Stats, Terrain, WorldEvent,
};

/// Restarts allowed before a crashing mod is switched off.
const MAX_RESTARTS: u32 = 3;
/// Ticks of good behaviour after which earlier crashes are forgiven.
const FORGIVE_AFTER: u64 = 20 * 60;
/// Bound on what one event handler may queue, so a runaway mod cannot
/// exhaust the host's memory.
const MAX_SENT_BYTES: usize = 4 << 20;
const MAX_TEXT: usize = 1024;

/// Why a mod could not be loaded or stopped running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModError(pub String);

impl std::fmt::Display for ModError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ModError {}

/// The engine as seen from inside a mod's event handler, mirroring the
/// imports of the binary interface in [`rve_protocol::modabi`].
pub trait ModHostApi {
    /// Queues an encoded [`ModCommand`].
    fn send(&mut self, command: &[u8]);
    /// Answers an encoded [`ModCall`] with an encoded [`ModReply`].
    fn call(&mut self, request: &[u8]) -> Vec<u8>;
}

/// One running mod.
pub trait ModInstance {
    /// Runs the mod's handler for one encoded [`ModEvent`]. An error means
    /// the instance is broken and must not be used again.
    fn deliver(&mut self, event: &[u8], host: &mut dyn ModHostApi) -> Result<(), ModError>;
}

/// Something that can execute mod code.
pub trait ModRuntime {
    fn instantiate(&mut self, wasm: &[u8]) -> Result<Box<dyn ModInstance>, ModError>;
}

/// A runtime for builds that do not support mods.
pub struct NoMods;

impl ModRuntime for NoMods {
    fn instantiate(&mut self, _wasm: &[u8]) -> Result<Box<dyn ModInstance>, ModError> {
        Err(ModError("this build cannot run mods".into()))
    }
}

/// Lends the host to import callbacks for the duration of one delivery.
///
/// WebAssembly engines want import functions that live as long as the
/// instance, but the host they should talk to is only borrowed while an
/// event is being delivered. A runtime clones a `HostSlot` into its import
/// closures, wraps each delivery in [`enter`](Self::enter), and reaches the
/// host from the closures with [`with`](Self::with).
#[derive(Clone, Default)]
pub struct HostSlot {
    current: Rc<Cell<Option<NonNull<dyn ModHostApi>>>>,
}

impl HostSlot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes `host` reachable through [`with`](Self::with) while `f` runs.
    pub fn enter<R>(&self, host: &mut dyn ModHostApi, f: impl FnOnce() -> R) -> R {
        let ptr = NonNull::from(host);
        // SAFETY: only the lifetime is changed. The pointer is removed from
        // the slot before `enter` returns (also on unwind), so it is never
        // used after the borrow of `host` ends.
        let ptr: NonNull<dyn ModHostApi> = unsafe { std::mem::transmute(ptr) };
        let _restore = Restore { cell: &self.current, value: self.current.replace(Some(ptr)) };
        f()
    }

    /// Calls `f` with the host, or returns `None` when no delivery is in
    /// progress (or when called re-entrantly from within `f`).
    pub fn with<R>(&self, f: impl FnOnce(&mut dyn ModHostApi) -> R) -> Option<R> {
        let mut ptr = self.current.take()?;
        let _restore = Restore { cell: &self.current, value: Some(ptr) };
        // SAFETY: `enter` holds the unique borrow of the host for as long as
        // the pointer is in the slot, and taking the pointer out of the slot
        // above means no second reference can be created while `f` runs.
        Some(f(unsafe { ptr.as_mut() }))
    }
}

struct Restore<'a> {
    cell: &'a Cell<Option<NonNull<dyn ModHostApi>>>,
    value: Option<NonNull<dyn ModHostApi>>,
}

impl Drop for Restore<'_> {
    fn drop(&mut self) {
        self.cell.set(self.value);
    }
}

struct Slot {
    id: ModId,
    name: String,
    /// Kept to restart the mod from scratch after a crash.
    wasm: Vec<u8>,
    instance: Option<Box<dyn ModInstance>>,
    topics: Topics,
    mailbox: VecDeque<ModEvent>,
    crashes: u32,
    last_crash: u64,
}

/// Loads, schedules and supervises mods.
pub struct ModHost {
    runtime: Box<dyn ModRuntime>,
    mods: Vec<Slot>,
    next_id: u32,
}

impl ModHost {
    pub fn new(runtime: Box<dyn ModRuntime>) -> Self {
        Self { runtime, mods: Vec::new(), next_id: 0 }
    }

    /// The mod phase of a tick.
    pub fn run(&mut self, world: &mut World) {
        let tick = world.resource::<Clock>().tick;
        for request in std::mem::take(&mut world.resource_mut::<ModRequests>().0) {
            match request {
                ModRequest::Load { name, wasm } => self.load(world, name, wasm, tick),
                ModRequest::Unload { name } => self.unload(world, &name),
            }
        }

        let events = std::mem::take(&mut world.resource_mut::<ModEvents>().0);
        for slot in self.mods.iter_mut().filter(|slot| slot.instance.is_some()) {
            slot.mailbox.push_back(ModEvent::Tick { tick });
            slot.mailbox.extend(events.iter().filter_map(|event| address(event, slot.id)));
        }
        for index in 0..self.mods.len() {
            self.drain(world, index, tick);
        }
        world.resource_mut::<Stats>().mods =
            self.mods.iter().filter(|slot| slot.instance.is_some()).count() as u32;
    }

    fn load(&mut self, world: &mut World, name: String, wasm: Vec<u8>, tick: u64) {
        self.unload(world, &name);
        let status = match self.runtime.instantiate(&wasm) {
            Ok(instance) => {
                let id = ModId(self.next_id);
                self.next_id += 1;
                self.mods.push(Slot {
                    id,
                    name: name.clone(),
                    wasm,
                    instance: Some(instance),
                    topics: Topics::NONE,
                    mailbox: VecDeque::from([ModEvent::Init { abi: ABI_VERSION, tick }]),
                    crashes: 0,
                    last_crash: 0,
                });
                ModStatus::Loaded
            }
            Err(error) => ModStatus::Failed { reason: error.0 },
        };
        world.resource_mut::<Outbox>().broadcast(SimToClient::ModStatus { name, status });
    }

    fn unload(&mut self, world: &mut World, name: &str) {
        let before = self.mods.len();
        self.mods.retain(|slot| slot.name != name);
        if self.mods.len() != before {
            world
                .resource_mut::<Outbox>()
                .broadcast(SimToClient::ModStatus { name: name.into(), status: ModStatus::Unloaded });
        }
    }

    /// Delivers everything in one mod's mailbox.
    fn drain(&mut self, world: &mut World, index: usize, tick: u64) {
        while let Some(event) = self.mods[index].mailbox.pop_front() {
            let slot = &mut self.mods[index];
            let Some(instance) = slot.instance.as_mut() else {
                slot.mailbox.clear();
                return;
            };
            if event.topic().is_some_and(|topic| !slot.topics.contains(topic)) {
                continue;
            }

            let mut host = Host { world: &mut *world, sent: Vec::new(), sent_bytes: 0 };
            let mut result = instance.deliver(&encode(&event), &mut host);
            let Host { sent, sent_bytes, .. } = host;
            if result.is_ok() && sent_bytes > MAX_SENT_BYTES {
                result = Err(ModError("sent too much in one handler".into()));
            }
            let commands: Result<Vec<ModCommand>, _> = sent.iter().map(|bytes| decode(bytes)).collect();
            let commands = commands.map_err(|_| ModError("sent a malformed command".into()));
            let commands = match (result, commands) {
                (Ok(()), Ok(commands)) => commands,
                (Ok(()), Err(error)) => {
                    self.crashed(world, index, error, tick);
                    continue;
                }
                // A handler that fails has no effect: what it queued before
                // failing is discarded, except for its log lines, which are
                // how a panic message gets out.
                (Err(error), commands) => {
                    let name = self.mods[index].name.clone();
                    let mut outbox = world.resource_mut::<Outbox>();
                    for command in commands.into_iter().flatten() {
                        if let ModCommand::Log { level, text } = command {
                            outbox.broadcast(SimToClient::Log { source: name.clone(), level, text: truncate(text) });
                        }
                    }
                    self.crashed(world, index, error, tick);
                    continue;
                }
            };

            let slot = &mut self.mods[index];
            for command in commands {
                match command {
                    ModCommand::Subscribe(topics) => slot.topics = topics,
                    ModCommand::Log { level, text } => {
                        world.resource_mut::<Outbox>().broadcast(SimToClient::Log {
                            source: slot.name.clone(),
                            level,
                            text: truncate(text),
                        });
                    }
                    ModCommand::Announce { text } => {
                        world.resource_mut::<Outbox>().broadcast(SimToClient::Announce {
                            source: slot.name.clone(),
                            text: truncate(text),
                        });
                    }
                    command => world.resource_mut::<ModCommands>().0.push((slot.id, command)),
                }
            }
        }
    }

    /// The supervisor: restart with fresh state, or give up.
    fn crashed(&mut self, world: &mut World, index: usize, error: ModError, tick: u64) {
        let slot = &mut self.mods[index];
        slot.instance = None;
        slot.mailbox.clear();
        slot.topics = Topics::NONE;
        if tick.saturating_sub(slot.last_crash) > FORGIVE_AFTER {
            slot.crashes = 0;
        }
        slot.crashes += 1;
        slot.last_crash = tick;

        let status = if slot.crashes > MAX_RESTARTS {
            ModStatus::Failed { reason: format!("{error}; crashed too often, switched off") }
        } else {
            match self.runtime.instantiate(&slot.wasm) {
                Ok(instance) => {
                    slot.instance = Some(instance);
                    slot.mailbox.push_back(ModEvent::Init { abi: ABI_VERSION, tick });
                    ModStatus::Restarted { reason: error.0.clone() }
                }
                Err(restart) => ModStatus::Failed { reason: format!("{error}; restart failed: {restart}") },
            }
        };
        let mut outbox = world.resource_mut::<Outbox>();
        outbox.broadcast(SimToClient::Log {
            source: slot.name.clone(),
            level: LogLevel::Error,
            text: truncate(format!("crashed: {error}")),
        });
        outbox.broadcast(SimToClient::ModStatus { name: slot.name.clone(), status });
    }
}

/// Translates a world event for one mod, or drops it if it is not theirs.
fn address(event: &WorldEvent, me: ModId) -> Option<ModEvent> {
    Some(match event {
        WorldEvent::BlockChanged(e) => ModEvent::BlockChanged {
            pos: e.pos,
            old: e.old,
            new: e.new,
            cause: match e.cause {
                ChangeCause::Player(id) => Cause::Player(id),
                ChangeCause::Mod(id) => Cause::Mod { own: id == me },
            },
        },
        WorldEvent::EntityExpired(e) if e.owner == me => {
            ModEvent::EntityExpired { tag: e.tag, pos: e.pos, vel: e.vel }
        }
        WorldEvent::EntityExpired(_) => return None,
        WorldEvent::PlayerJoined(player) => ModEvent::PlayerJoined { player: *player },
        WorldEvent::PlayerLeft(player) => ModEvent::PlayerLeft { player: *player },
    })
}

fn truncate(mut text: String) -> String {
    if text.len() > MAX_TEXT {
        let mut end = MAX_TEXT;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push('…');
    }
    text
}

/// The host side of one delivery.
struct Host<'w> {
    world: &'w mut World,
    sent: Vec<Vec<u8>>,
    sent_bytes: usize,
}

impl ModHostApi for Host<'_> {
    fn send(&mut self, command: &[u8]) {
        self.sent_bytes += command.len();
        if self.sent_bytes <= MAX_SENT_BYTES {
            self.sent.push(command.to_vec());
        }
    }

    fn call(&mut self, request: &[u8]) -> Vec<u8> {
        let reply = match decode::<ModCall>(request) {
            Ok(call) => self.answer(call),
            Err(_) => ModReply::Error("malformed call".into()),
        };
        encode(&reply)
    }
}

impl Host<'_> {
    fn answer(&mut self, call: ModCall) -> ModReply {
        match call {
            ModCall::RegisterBlock(def) => {
                let name = &def.name;
                let (namespace, rest) = name.split_once(':').unwrap_or(("", ""));
                if namespace.is_empty() || rest.is_empty() || name.len() > 64 {
                    return ModReply::Error("block names look like \"mod:block\"".into());
                }
                if namespace == "core" {
                    return ModReply::Error("the \"core\" namespace belongs to the engine".into());
                }
                let mut blocks = self.world.resource_mut::<Blocks>();
                let existing = blocks.registry.id(name);
                if existing.is_some_and(|id| blocks.registry.get(id) == Some(&def)) {
                    return ModReply::Block(existing.expect("checked"));
                }
                match blocks.registry.register(def) {
                    Some(id) => {
                        blocks.dirty = true;
                        blocks.redefined |= existing.is_some();
                        ModReply::Block(id)
                    }
                    None => ModReply::Error("the block table is full".into()),
                }
            }
            ModCall::BlockByName(name) => ModReply::MaybeBlock(self.world.resource::<Blocks>().registry.id(&name)),
            ModCall::GetBlock(pos) => {
                ModReply::Block(self.world.resource::<Terrain>().voxels.block(pos).unwrap_or(BlockId::AIR))
            }
            ModCall::SurfaceHeight { x, z } => {
                let registry = &self.world.resource::<Blocks>().registry;
                ModReply::Height(self.world.resource::<Terrain>().surface_height(registry, x, z))
            }
            ModCall::Players => {
                let mut query = self.world.query::<(&Player, &Position, &Look)>();
                let players = query
                    .iter(self.world)
                    .map(|(player, position, look)| PlayerInfo { id: player.client, pos: position.0, dir: look.0 })
                    .collect();
                ModReply::Players(players)
            }
        }
    }
}
