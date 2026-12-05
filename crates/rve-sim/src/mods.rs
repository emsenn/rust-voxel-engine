//! Hosting mods.
//!
//! A mod is a guest actor. It owns private state the engine cannot see, has
//! a mailbox of [`ModEvent`]s, and affects the world only by sending
//! messages back. The engine schedules it at a fixed point of every tick and
//! supervises it: a mod that crashes is restarted with fresh state, and one
//! that keeps crashing is switched off. Neither takes the simulation down.
//!
//! Before any of a mod's code runs, the host reads its
//! [manifest](crate::manifest): who it is and which [`Permissions`] it asks
//! for. What the host then lets it do is the intersection of what it asked
//! for and what the embedder's [`ModPolicy`] grants.
//!
//! Each event handler is a transaction. What a handler sends is collected
//! and only acted on if the handler returns normally; see
//! [`rve_protocol::modabi`].
//!
//! How a mod's code is actually executed is behind [`ModRuntime`], so the
//! same host logic drives an interpreter in the browser and on a server, or
//! a plain Rust value in tests.

use std::{
    cell::Cell,
    cmp::Reverse,
    collections::{BTreeMap, BinaryHeap, VecDeque},
    ptr::NonNull,
    rc::Rc,
};

use bevy_ecs::prelude::*;
use rustc_hash::FxHashMap;
use rve_protocol::{
    BlockId, BlockPos, Bytes, LogLevel,
    calendar::Date,
    client::{ClientToSim, ModInfo, ModStatus, SimToClient},
    decode, encode,
    manifest::{Manifest, Permissions},
    modabi::{ABI_VERSION, Cause, Climate, ModCall, ModCommand, ModEvent, ModReply, PlayerInfo, StartReason, Topics},
};

use crate::{
    app::{App, Step},
    base::{
        BlockChanged, BlockUsed, Blocks, ChangeCause, Clock, FromClient, ModId, Outbox, PlayerJoined, PlayerLeft,
        Position, Stats,
    },
    bodies::{EntityExpired, Spawns},
    devices::{DeviceBus, DeviceDef},
    machines::{Geology, RAINFALL_MM},
    manifest,
    players::{Look, Player},
    store::Archive,
    terrain::Terrain,
};

/// Restarts allowed before a crashing mod is switched off.
const MAX_RESTARTS: u32 = 3;
/// Ticks of good behaviour after which earlier crashes are forgiven.
const FORGIVE_AFTER: u64 = 20 * 60;
/// Bound on what one event handler may queue, so a runaway mod cannot
/// exhaust the host's memory.
const MAX_SENT_BYTES: usize = 4 << 20;
const MAX_TEXT: usize = 1024;
/// Bytes of keys and values one mod may keep in storage.
const STORAGE_QUOTA: usize = 1 << 20;
const MAX_KEY: usize = 128;
const MAX_TOPIC: usize = 64;
/// Longest full topic name: an id, a colon and a topic.
const MAX_FULL_TOPIC: usize = 32 + 1 + MAX_TOPIC;
const MAX_TIMERS: usize = 4096;
const MAX_WATCHES: usize = 256;
const MAX_LISTENS: usize = 64;
const MAX_METHODS: usize = 64;

/// Decides which of the permissions a mod asks for it gets. A mod never
/// gets a permission its manifest does not ask for, whatever this returns.
pub type ModPolicy = fn(&Manifest) -> Permissions;

/// The default [`ModPolicy`]: a mod gets what it asks for.
pub fn grant_declared(manifest: &Manifest) -> Permissions {
    manifest.permissions
}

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
    /// Prepares a module to receive events. The host has already read and
    /// accepted the module's manifest.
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
    manifest: Manifest,
    granted: Permissions,
    /// Permissions the mod has already been told it lacks.
    refused: Permissions,
    /// Whether the mod has been told it ran into one of the fixed limits.
    limit_reported: bool,
    /// Kept to restart the mod from scratch after a crash.
    wasm: Vec<u8>,
    instance: Option<Box<dyn ModInstance>>,
    topics: Topics,
    watches: Vec<BlockId>,
    listens: Vec<String>,
    /// `(due tick, order set, token)`, soonest first.
    timers: BinaryHeap<Reverse<(u64, u64, u64)>>,
    timers_set: u64,
    mailbox: VecDeque<ModEvent>,
    crashes: u32,
    last_crash: u64,
}

impl Slot {
    fn ident(&self) -> &str {
        &self.manifest.id
    }

    /// Whether the mod has asked for this event.
    fn wants(&self, event: &ModEvent) -> bool {
        let watching = |block: &BlockId| self.watches.contains(block);
        match event {
            ModEvent::Start { .. }
            | ModEvent::Timer { .. }
            | ModEvent::Message { .. }
            | ModEvent::DeviceCall { .. } => true,
            ModEvent::Tick { .. } => self.topics.contains(Topics::TICK),
            ModEvent::BlockChanged { old, new, .. } => {
                self.topics.contains(Topics::BLOCKS) || watching(old) || watching(new)
            }
            ModEvent::BlockUsed { block, .. } => self.topics.contains(Topics::BLOCKS) || watching(block),
            ModEvent::EntityExpired { .. } => self.topics.contains(Topics::ENTITIES),
            ModEvent::PlayerJoined { .. } | ModEvent::PlayerLeft { .. } => self.topics.contains(Topics::PLAYERS),
        }
    }

    /// Forgets everything a fresh instance has to ask for again.
    fn reset(&mut self) {
        self.instance = None;
        self.mailbox.clear();
        self.topics = Topics::NONE;
        self.watches.clear();
        self.listens.clear();
        self.timers.clear();
    }
}

/// What a mod keeps between restarts.
#[derive(Default)]
struct Storage {
    values: BTreeMap<String, Vec<u8>>,
    bytes: usize,
    /// Changed since it was last written to the world's store.
    unsaved: bool,
}

/// Mods' storage is kept in the records `mod/<id>`.
const RECORDS: &str = "mod/";
const RECORD_VERSION: u8 = 1;

impl Storage {
    /// Sets or deletes a key. Fails, changing nothing, if the mod's quota
    /// would be exceeded.
    fn set(&mut self, key: String, value: Option<Vec<u8>>) -> Result<(), String> {
        if key.len() > MAX_KEY {
            return Err(format!("storage keys are at most {MAX_KEY} bytes"));
        }
        let held = self.values.get(&key).map_or(0, |old| key.len() + old.len());
        match value {
            Some(value) => {
                let wanted = key.len() + value.len();
                if self.bytes - held + wanted > STORAGE_QUOTA {
                    return Err(format!("storage is full ({STORAGE_QUOTA} bytes)"));
                }
                self.bytes = self.bytes - held + wanted;
                self.values.insert(key, value);
            }
            None => {
                self.bytes -= held;
                self.values.remove(&key);
            }
        }
        self.unsaved = true;
        Ok(())
    }
}

pub enum ModRequest {
    Load { wasm: Vec<u8> },
    Unload { id: String },
}

/// Mods to load and unload at the start of the next mod phase.
#[derive(Resource, Default)]
pub struct ModRequests(pub Vec<ModRequest>);

/// Blocks mods asked to have set, queued during the mod phase and applied
/// after it, so that every mod saw the same world.
#[derive(Resource, Default)]
pub struct ModCommands(pub Vec<(ModId, BlockPos, BlockId)>);

/// Things that happened which mods may want to hear about.
pub enum WorldEvent {
    BlockChanged(BlockChanged),
    BlockUsed(BlockUsed),
    EntityExpired(EntityExpired),
    PlayerJoined(u32),
    PlayerLeft(u32),
}

#[derive(Resource, Default)]
pub struct ModEvents(pub Vec<WorldEvent>);

/// Adds the mod host to the simulation.
pub fn install(app: &mut App, runtime: Box<dyn ModRuntime>, policy: ModPolicy) {
    app.world.init_resource::<ModRequests>();
    app.world.init_resource::<ModCommands>();
    app.world.init_resource::<ModEvents>();
    app.world.insert_non_send(ModHost::new(runtime, policy));
    app.add_systems(Step::Input, receive);
    app.add_systems(Step::Mods, (collect_events, run_host, save));
    app.add_systems(Step::Commands, apply_commands);
}

fn receive(mut inbox: MessageReader<FromClient>, mut requests: ResMut<ModRequests>) {
    for FromClient { msg, .. } in inbox.read() {
        match msg {
            ClientToSim::LoadMod { wasm } => requests.0.push(ModRequest::Load { wasm: wasm.0.clone() }),
            ClientToSim::UnloadMod { id } => requests.0.push(ModRequest::Unload { id: id.clone() }),
            _ => {}
        }
    }
}

/// Collects what happened since the last mod phase: the tail of the previous
/// tick and the input step of this one.
fn collect_events(
    mut changed: MessageReader<BlockChanged>,
    mut used: MessageReader<BlockUsed>,
    mut expired: MessageReader<EntityExpired>,
    mut joined: MessageReader<PlayerJoined>,
    mut left: MessageReader<PlayerLeft>,
    mut events: ResMut<ModEvents>,
) {
    events.0.extend(left.read().map(|e| WorldEvent::PlayerLeft(e.0)));
    events.0.extend(joined.read().map(|e| WorldEvent::PlayerJoined(e.0)));
    events.0.extend(changed.read().map(|e| WorldEvent::BlockChanged(*e)));
    events.0.extend(used.read().map(|e| WorldEvent::BlockUsed(*e)));
    events.0.extend(expired.read().map(|e| WorldEvent::EntityExpired(*e)));
}

/// The mod phase. The host needs the whole world, because a mod may ask
/// about any of it while it runs.
fn run_host(world: &mut World) {
    let mut host = world.remove_non_send::<ModHost>().expect("installed with this system");
    host.run(world);
    world.insert_non_send(host);
}

fn save(mut host: NonSendMut<ModHost>, mut archive: ResMut<Archive>) {
    if !archive.due() {
        return;
    }
    let ModHost { known, storage, .. } = &mut *host;
    for (id, name) in known.iter().enumerate() {
        if let Some(storage) = storage.get_mut(&ModId(id as u32))
            && std::mem::take(&mut storage.unsaved)
        {
            let values: Vec<(&String, &serde_bytes::Bytes)> =
                storage.values.iter().map(|(key, value)| (key, serde_bytes::Bytes::new(value))).collect();
            archive.put(format!("{RECORDS}{name}"), RECORD_VERSION, &values);
        }
    }
}

fn apply_commands(
    mut queued: ResMut<ModCommands>,
    mut terrain: ResMut<Terrain>,
    mut changed: MessageWriter<BlockChanged>,
    blocks: Res<Blocks>,
) {
    for (module, pos, block) in queued.0.drain(..) {
        if blocks.registry.contains(block)
            && let Some(old) = terrain.set_block(pos, block)
            && old != block
        {
            changed.write(BlockChanged { pos, old, new: block, cause: ChangeCause::Mod(module) });
        }
    }
}

/// Loads, schedules and supervises mods.
pub struct ModHost {
    runtime: Box<dyn ModRuntime>,
    policy: ModPolicy,
    /// Id of every mod seen this session. A [`ModId`] is an index into it,
    /// so it names the same mod across reloads.
    known: Vec<String>,
    mods: Vec<Slot>,
    storage: FxHashMap<ModId, Storage>,
    /// `(publisher, full topic, payload)` published this tick, for delivery
    /// in the next.
    published: Vec<(String, String, Vec<u8>)>,
}

impl ModHost {
    pub fn new(runtime: Box<dyn ModRuntime>, policy: ModPolicy) -> Self {
        Self {
            runtime,
            policy,
            known: Vec::new(),
            mods: Vec::new(),
            storage: FxHashMap::default(),
            published: Vec::new(),
        }
    }

    /// The mod phase of a tick.
    pub fn run(&mut self, world: &mut World) {
        let tick = world.resource::<Clock>().tick;
        for request in std::mem::take(&mut world.resource_mut::<ModRequests>().0) {
            match request {
                ModRequest::Load { wasm } => self.load(world, wasm, tick),
                ModRequest::Unload { id } => self.unload(world, &id),
            }
        }

        // Fill the mailboxes: the tick, due timers, what happened in the
        // world, what mods published last tick, and calls to devices.
        let events = std::mem::take(&mut world.resource_mut::<ModEvents>().0);
        let published = std::mem::take(&mut self.published);
        for slot in self.mods.iter_mut().filter(|slot| slot.instance.is_some()) {
            slot.mailbox.push_back(ModEvent::Tick { tick });
            while let Some(Reverse((due, _, token))) = slot.timers.peek().copied()
                && due <= tick
            {
                slot.timers.pop();
                slot.mailbox.push_back(ModEvent::Timer { token });
            }
            slot.mailbox.extend(events.iter().filter_map(|event| address(event, slot.id)));
            for (from, topic, payload) in &published {
                if slot.listens.contains(topic) {
                    slot.mailbox.push_back(ModEvent::Message {
                        from: from.clone(),
                        topic: topic.clone(),
                        payload: Bytes(payload.clone()),
                    });
                }
            }
        }
        let mut bus = world.resource_mut::<DeviceBus>();
        bus.expire(tick);
        for request in bus.take_requests() {
            let owner = self.mods.iter_mut().find(|slot| slot.id == request.module && slot.instance.is_some());
            match owner {
                Some(slot) => {
                    bus.sent(request.call, request.module, tick);
                    slot.mailbox.push_back(ModEvent::DeviceCall {
                        call: request.call,
                        pos: request.pos,
                        method: request.method,
                        args: request.args,
                    });
                }
                None => bus.fail(request.call, "the device's mod is not running"),
            }
        }

        for index in 0..self.mods.len() {
            self.drain(world, index, tick);
        }
        world.resource_mut::<Stats>().mods = self.mods.iter().filter(|slot| slot.instance.is_some()).count() as u32;
    }

    fn load(&mut self, world: &mut World, wasm: Vec<u8>, tick: u64) {
        let failed = |world: &mut World, id: &str, reason: String| {
            let status = ModStatus::Failed { reason };
            world.resource_mut::<Outbox>().broadcast(SimToClient::ModStatus { id: id.into(), status });
        };
        let manifest = match manifest::read(&wasm) {
            Ok(manifest) => manifest,
            Err(reason) => return failed(world, "?", reason),
        };
        if manifest.api != ABI_VERSION {
            let reason = format!("built for mod interface {}, but this engine speaks {ABI_VERSION}", manifest.api);
            return failed(world, &manifest.id, reason);
        }
        let id = match self.known.iter().position(|known| *known == manifest.id) {
            Some(index) => ModId(index as u32),
            None => {
                self.known.push(manifest.id.clone());
                let id = ModId(self.known.len() as u32 - 1);
                // The first time a mod is seen, it gets back what it stored
                // when the world was last open.
                let key = format!("{RECORDS}{}", manifest.id);
                let saved: Option<Vec<(String, Bytes)>> = world.resource_mut::<Archive>().take(&key, RECORD_VERSION);
                if let Some(saved) = saved {
                    let storage = self.storage.entry(id).or_default();
                    for (key, value) in saved {
                        // What no longer fits (a smaller quota, say) is dropped.
                        let _ = storage.set(key, Some(value.0));
                    }
                    storage.unsaved = false;
                }
                id
            }
        };
        let reason = match self.remove(world, id, "the device's mod was reloaded") {
            true => StartReason::Reloaded,
            false => StartReason::Loaded,
        };
        let instance = match self.runtime.instantiate(&wasm) {
            Ok(instance) => instance,
            Err(error) => return failed(world, &manifest.id, error.0),
        };
        let granted = (self.policy)(&manifest).intersection(manifest.permissions);
        let info = ModInfo {
            id: manifest.id.clone(),
            name: manifest.name.clone(),
            version: manifest.version.clone(),
            description: manifest.description.clone(),
            permissions: granted.names().into_iter().map(String::from).collect(),
        };
        world
            .resource_mut::<Outbox>()
            .broadcast(SimToClient::ModStatus { id: manifest.id.clone(), status: ModStatus::Loaded(info) });
        self.mods.push(Slot {
            id,
            manifest,
            granted,
            refused: Permissions::NONE,
            limit_reported: false,
            wasm,
            instance: Some(instance),
            topics: Topics::NONE,
            watches: Vec::new(),
            listens: Vec::new(),
            timers: BinaryHeap::new(),
            timers_set: 0,
            mailbox: VecDeque::from([ModEvent::Start { abi: ABI_VERSION, tick, reason }]),
            crashes: 0,
            last_crash: 0,
        });
    }

    fn unload(&mut self, world: &mut World, name: &str) {
        let Some(index) = self.mods.iter().position(|slot| slot.ident() == name) else { return };
        let id = self.mods[index].id;
        self.remove(world, id, "the device's mod was unloaded");
        world
            .resource_mut::<Outbox>()
            .broadcast(SimToClient::ModStatus { id: name.into(), status: ModStatus::Unloaded });
    }

    /// Takes a mod out of the host. Its storage, the blocks it registered
    /// and the entities it spawned stay. Returns whether it was running.
    fn remove(&mut self, world: &mut World, id: ModId, why: &str) -> bool {
        let Some(index) = self.mods.iter().position(|slot| slot.id == id) else { return false };
        let slot = self.mods.remove(index);
        world.resource_mut::<DeviceBus>().remove_mod(id, why);
        slot.instance.is_some()
    }

    /// Delivers everything in one mod's mailbox.
    fn drain(&mut self, world: &mut World, index: usize, tick: u64) {
        while let Some(event) = self.mods[index].mailbox.pop_front() {
            let slot = &mut self.mods[index];
            if slot.instance.is_none() {
                slot.mailbox.clear();
                return;
            }
            if !slot.wants(&event) {
                continue;
            }
            let instance = slot.instance.as_mut().expect("checked above");

            let mut host = Host {
                world: &mut *world,
                module: slot.id,
                name: &slot.manifest.id,
                granted: slot.granted,
                storage: self.storage.get(&slot.id),
                refused: Permissions::NONE,
                sent: Vec::new(),
                sent_bytes: 0,
            };
            let mut result = instance.deliver(&encode(&event), &mut host);
            let Host { sent, sent_bytes, refused, .. } = host;
            if result.is_ok() && sent_bytes > MAX_SENT_BYTES {
                result = Err(ModError("sent too much in one handler".into()));
            }
            for permission in refused.names() {
                self.refuse(world, index, Permissions::named(permission).expect("a known name"));
            }
            let commands: Result<Vec<ModCommand>, _> = sent.iter().map(|bytes| decode(bytes)).collect();
            let commands = commands.map_err(|_| ModError("sent a malformed command".into()));
            match (result, commands) {
                (Ok(()), Ok(commands)) => self.apply(world, index, commands, tick),
                (Ok(()), Err(error)) => self.crashed(world, index, error, tick),
                // A handler that fails has no effect: what it queued before
                // failing is discarded, except for its log lines, which are
                // how a panic message gets out.
                (Err(error), commands) => {
                    let source = self.mods[index].ident().to_string();
                    let mut outbox = world.resource_mut::<Outbox>();
                    for command in commands.into_iter().flatten() {
                        if let ModCommand::Log { level, text } = command {
                            outbox.broadcast(SimToClient::Log { source: source.clone(), level, text: truncate(text) });
                        }
                    }
                    self.crashed(world, index, error, tick);
                }
            }
        }
    }

    /// Acts on what a handler sent, now that it has returned normally.
    fn apply(&mut self, world: &mut World, index: usize, commands: Vec<ModCommand>, tick: u64) {
        for command in commands {
            let needs = match &command {
                ModCommand::SetBlock { .. } => Some(Permissions::WORLD),
                ModCommand::Spawn(_) => Some(Permissions::ENTITIES),
                ModCommand::Announce { .. } => Some(Permissions::CHAT),
                ModCommand::StorageSet { .. } => Some(Permissions::STORAGE),
                ModCommand::Publish { .. } => Some(Permissions::MESSAGES),
                ModCommand::DeviceReply { .. } => Some(Permissions::DEVICES),
                ModCommand::Subscribe(topics) if topics.contains(Topics::PLAYERS) => Some(Permissions::PLAYERS),
                _ => None,
            };
            let permitted = needs.is_none_or(|permission| self.mods[index].granted.contains(permission));
            if let Some(permission) = needs
                && !permitted
            {
                self.refuse(world, index, permission);
            }

            let slot = &mut self.mods[index];
            // Set when a request is dropped for exceeding a fixed limit.
            let mut problem = None;
            match command {
                // A subscription that asks for too much still gets the rest.
                ModCommand::Subscribe(topics) if !permitted => slot.topics = topics.without(Topics::PLAYERS),
                _ if !permitted => {}
                ModCommand::Subscribe(topics) => slot.topics = topics,
                ModCommand::Log { level, text } => {
                    let source = slot.ident().to_string();
                    world.resource_mut::<Outbox>().broadcast(SimToClient::Log { source, level, text: truncate(text) });
                }
                ModCommand::Announce { text } => {
                    let source = slot.ident().to_string();
                    world.resource_mut::<Outbox>().broadcast(SimToClient::Announce { source, text: truncate(text) });
                }
                ModCommand::Watch { block } => {
                    if slot.watches.contains(&block) {
                        // Already watched.
                    } else if slot.watches.len() < MAX_WATCHES {
                        slot.watches.push(block);
                    } else {
                        problem = Some(format!("a mod can watch at most {MAX_WATCHES} block types"));
                    }
                }
                ModCommand::Listen { topic } => {
                    if slot.listens.contains(&topic) {
                        // Already listening.
                    } else if slot.listens.len() < MAX_LISTENS && topic.len() <= MAX_FULL_TOPIC {
                        slot.listens.push(topic);
                    } else {
                        problem = Some(format!("a mod can listen to at most {MAX_LISTENS} topics"));
                    }
                }
                ModCommand::SetTimer { delay, token } => {
                    if slot.timers.len() < MAX_TIMERS {
                        slot.timers_set += 1;
                        slot.timers.push(Reverse((tick + u64::from(delay.max(1)), slot.timers_set, token)));
                    } else {
                        problem = Some(format!("a mod can have at most {MAX_TIMERS} timers pending"));
                    }
                }
                ModCommand::StorageSet { key, value } => {
                    let storage = self.storage.entry(slot.id).or_default();
                    problem = storage.set(key, value.map(|bytes| bytes.0)).err();
                }
                ModCommand::Publish { topic, payload } => {
                    if topic.is_empty() || topic.len() > MAX_TOPIC {
                        problem = Some(format!("topic names are 1 to {MAX_TOPIC} bytes"));
                    } else {
                        let full = format!("{}:{topic}", slot.ident());
                        self.published.push((slot.ident().to_string(), full, payload.0));
                    }
                }
                ModCommand::DeviceReply { call, result } => {
                    world.resource_mut::<DeviceBus>().complete(call, slot.id, result.map_err(truncate));
                }
                ModCommand::SetBlock { pos, block } => {
                    world.resource_mut::<ModCommands>().0.push((slot.id, pos, block));
                }
                ModCommand::Spawn(spawn) => {
                    world.resource_mut::<Spawns>().0.push((slot.id, spawn));
                }
            }
            if let Some(problem) = problem
                && !std::mem::replace(&mut slot.limit_reported, true)
            {
                let source = slot.ident().to_string();
                let text = format!("{problem}; from now on, requests over a limit are dropped without notice");
                world.resource_mut::<Outbox>().broadcast(SimToClient::Log { source, level: LogLevel::Error, text });
            }
        }
    }

    /// Tells a mod, once per permission, that it tried something it may not
    /// do.
    fn refuse(&mut self, world: &mut World, index: usize, permission: Permissions) {
        let slot = &mut self.mods[index];
        if slot.refused.contains(permission) {
            return;
        }
        slot.refused |= permission;
        let name = permission_name(permission);
        let text = match slot.manifest.permissions.contains(permission) {
            true => format!("refused: this mod was not granted the \"{name}\" permission"),
            false => format!("refused: this needs the \"{name}\" permission; ask for it in the manifest"),
        };
        let source = slot.ident().to_string();
        world.resource_mut::<Outbox>().broadcast(SimToClient::Log { source, level: LogLevel::Error, text });
    }

    /// The supervisor: restart with fresh state, or give up.
    fn crashed(&mut self, world: &mut World, index: usize, error: ModError, tick: u64) {
        let slot = &mut self.mods[index];
        slot.reset();
        if tick.saturating_sub(slot.last_crash) > FORGIVE_AFTER {
            slot.crashes = 0;
        }
        slot.crashes += 1;
        slot.last_crash = tick;

        let restarted = if slot.crashes > MAX_RESTARTS {
            Err(format!("{error}; crashed too often, switched off"))
        } else {
            match self.runtime.instantiate(&slot.wasm) {
                Ok(instance) => {
                    slot.instance = Some(instance);
                    let reason = StartReason::Restarted;
                    slot.mailbox.push_back(ModEvent::Start { abi: ABI_VERSION, tick, reason });
                    Ok(())
                }
                Err(restart) => Err(format!("{error}; restart failed: {restart}")),
            }
        };
        let mut bus = world.resource_mut::<DeviceBus>();
        let status = match restarted {
            // The mod's devices stay registered; the new instance will
            // register them again and take the calls from then on.
            Ok(()) => {
                bus.fail_calls(slot.id, "the device's mod crashed");
                ModStatus::Restarted { reason: error.0.clone() }
            }
            Err(reason) => {
                bus.remove_mod(slot.id, "the device's mod crashed");
                ModStatus::Failed { reason }
            }
        };
        let mut outbox = world.resource_mut::<Outbox>();
        outbox.broadcast(SimToClient::Log {
            source: slot.ident().to_string(),
            level: LogLevel::Error,
            text: truncate(format!("crashed: {error}")),
        });
        outbox.broadcast(SimToClient::ModStatus { id: slot.ident().to_string(), status });
    }
}

fn permission_name(permission: Permissions) -> &'static str {
    permission.names().first().copied().unwrap_or("?")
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
                ChangeCause::Machine(id) => Cause::Machine(id),
                ChangeCause::Engine => Cause::Engine,
            },
        },
        WorldEvent::BlockUsed(e) => ModEvent::BlockUsed { player: e.player, pos: e.pos, block: e.block },
        WorldEvent::EntityExpired(e) if e.owner == me => ModEvent::EntityExpired { tag: e.tag, pos: e.pos, vel: e.vel },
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
struct Host<'a> {
    world: &'a mut World,
    module: ModId,
    name: &'a str,
    granted: Permissions,
    storage: Option<&'a Storage>,
    /// Permissions that calls in this handler needed and did not have.
    refused: Permissions,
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
            Ok(call) => self.answer(call).unwrap_or_else(ModReply::Error),
            Err(_) => ModReply::Error("malformed call".into()),
        };
        encode(&reply)
    }
}

impl Host<'_> {
    fn require(&mut self, permission: Permissions) -> Result<(), String> {
        if self.granted.contains(permission) {
            return Ok(());
        }
        self.refused |= permission;
        Err(format!("the \"{}\" permission is required", permission_name(permission)))
    }

    fn answer(&mut self, call: ModCall) -> Result<ModReply, String> {
        Ok(match call {
            ModCall::RegisterBlock(def) => {
                self.require(Permissions::BLOCKS)?;
                let block = def.name.strip_prefix(self.name).and_then(|rest| rest.strip_prefix(':'));
                if block.is_none_or(str::is_empty) || def.name.len() > 64 {
                    return Err(format!("this mod's blocks are named \"{}:<block>\"", self.name));
                }
                let mut blocks = self.world.resource_mut::<Blocks>();
                let existing = blocks.registry.id(&def.name);
                if let Some(id) = existing
                    && blocks.registry.get(id) == Some(&def)
                {
                    return Ok(ModReply::Block(id));
                }
                let id = blocks.registry.register(def).ok_or("the block table is full")?;
                blocks.dirty = true;
                blocks.redefined |= existing.is_some();
                ModReply::Block(id)
            }
            ModCall::BlockByName(name) => ModReply::MaybeBlock(self.world.resource::<Blocks>().registry.id(&name)),
            ModCall::BlockInfo(block) => ModReply::Def(self.world.resource::<Blocks>().registry.get(block).cloned()),
            ModCall::GetBlock(pos) => {
                ModReply::Block(self.world.resource::<Terrain>().voxels.block(pos).unwrap_or(BlockId::AIR))
            }
            ModCall::SurfaceHeight { x, z } => {
                let registry = &self.world.resource::<Blocks>().registry;
                ModReply::Height(self.world.resource::<Terrain>().surface_height(registry, x, z))
            }
            ModCall::Climate(pos) => {
                let climate = self.world.resource::<Geology>().0.climate(pos.x, pos.y, pos.z);
                let now = Date(self.world.resource::<Clock>().tick);
                ModReply::Climate(Climate {
                    temperature: climate.temperature + now.temperature_offset(),
                    mean_temperature: climate.temperature,
                    rainfall: climate.rainfall * RAINFALL_MM,
                })
            }
            ModCall::Players => {
                self.require(Permissions::PLAYERS)?;
                let mut query = self.world.query::<(&Player, &Position, &Look)>();
                let players = query
                    .iter(self.world)
                    .map(|(player, position, look)| PlayerInfo { id: player.client, pos: position.0, dir: look.0 })
                    .collect();
                ModReply::Players(players)
            }
            ModCall::StorageGet { key } => {
                self.require(Permissions::STORAGE)?;
                let value = self.storage.and_then(|storage| storage.values.get(&key));
                ModReply::Bytes(value.map(|bytes| Bytes(bytes.clone())))
            }
            ModCall::RegisterDevice { block, kind, doc, methods } => {
                self.require(Permissions::DEVICES)?;
                let registry = &self.world.resource::<Blocks>().registry;
                if !registry.get(block).is_some_and(|def| def.namespace() == self.name) {
                    return Err("a mod can only make its own blocks devices".into());
                }
                if kind.is_empty() || kind.len() > 32 || methods.len() > MAX_METHODS {
                    return Err(format!("a device needs a kind of 1 to 32 bytes and at most {MAX_METHODS} methods"));
                }
                let device =
                    DeviceDef { owner: self.name.into(), kind, doc: truncate(doc), methods, module: self.module };
                self.world.resource_mut::<DeviceBus>().register(block, device);
                ModReply::Ok
            }
        })
    }
}
