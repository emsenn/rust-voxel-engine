//! Machines: in-game computers, as things in the world.
//!
//! [`rve_machine`] knows what a computer *is*: a processor, a screen, a disk
//! and a bus. This module decides where one stands and what it is plugged
//! into. A machine exists wherever a `core:computer` or `core:turtle` block
//! does. It is created when the block appears, whoever put it there, and
//! destroyed with it. A player who uses the block gets its terminal.
//!
//! Every machine finds these devices on its bus:
//!
//! - `env` — where it is, the time and the weather;
//! - `radio` — messages to and from machines within [`RADIO_RANGE`];
//! - `turtle` — on a turtle only: moving, digging and placing;
//! - `top`, `bottom`, `north`, `south`, `east`, `west` — the block on that
//!   side, when a mod has made it a [device](crate::devices).
//!
//! Machines are part of the simulation and as deterministic as the rest of
//! it. They run in id order, each for a bounded number of instructions per
//! tick; what a turtle does to the world happens at a known tick; a radio
//! message sent in one tick is heard in the next.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    hash::{Hash, Hasher},
    sync::Arc,
};

use bevy_ecs::prelude::*;
use rustc_hash::FxHashMap;
use rve_machine::{Bus, Config, DeviceDoc, DeviceInfo, FileSystem, Machine, Power, Reply, Rom, standard_rom};
use rve_protocol::{
    BlockId, BlockPos, Datum, LogLevel,
    calendar::Date,
    client::{ClientToSim, MachineInput, MachinePower, Screen, SimToClient},
};
use rve_voxel::{BlockRegistry, CHUNK_SIZE, ChunkPos, core, local_index, worldgen::Generator};
use serde::{Deserialize, Serialize};

use crate::{
    app::{App, Step},
    base::{BlockChanged, BlockUsed, Blocks, ChangeCause, ClientId, ClientLeft, Clock, FromClient, Outbox, Stats},
    devices::DeviceBus,
    store::Archive,
    terrain::{Anchor, Anchors, ChunkRestored, Terrain},
};

/// How far a radio message carries, in blocks.
pub const RADIO_RANGE: f64 = 96.0;
/// Machines a world will run. Machine blocks beyond this stay inert.
const MAX_MACHINES: usize = 256;
/// Instructions one machine may run in a tick.
const BUDGET: u64 = 40_000;
/// Instructions all machines together may run in a tick. When many are
/// busy at once, each gets an equal share.
const TOTAL_BUDGET: u64 = 400_000;
/// Millimetres of rain a year in the wettest places. The generator works
/// with rainfall as a fraction of this.
pub(crate) const RAINFALL_MM: f32 = 2000.0;
const MAX_VIEWERS: usize = 8;
const MAX_QUEUED_ACTIONS: usize = 16;
const MAX_CHANNELS: usize = 16;
const MAX_TRANSMISSIONS_PER_TICK: usize = 8;
const MAX_ITEMS: u32 = 4096;
const MAX_KEY_LEN: usize = 32;
const MAX_TEXT_LEN: usize = 256;
const MAX_PASTE_LEN: usize = 32 << 10;
const MOVE_TICKS: u64 = 8;
const TURN_TICKS: u64 = 4;
const PLACE_TICKS: u64 = 4;
const SCAN_TICKS: u64 = 40;
const SCAN_RADIUS: i32 = 4;
/// Marks the numbers of calls a machine's own devices answer, to keep them
/// apart from the numbers the [`DeviceBus`] hands out.
const LOCAL_CALL: u64 = 1 << 63;

const SIDES: [(&str, [i32; 3]); 6] = [
    ("top", [0, 1, 0]),
    ("bottom", [0, -1, 0]),
    ("north", [0, 0, -1]),
    ("south", [0, 0, 1]),
    ("east", [1, 0, 0]),
    ("west", [-1, 0, 0]),
];
/// Unit vectors of the four ways a turtle can face, clockwise from north.
const FACINGS: [(&str, [i32; 3]); 4] =
    [("north", [0, 0, -1]), ("east", [1, 0, 0]), ("south", [0, 0, 1]), ("west", [-1, 0, 0])];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Computer,
    Turtle,
}

impl Kind {
    fn of(block: BlockId) -> Option<Kind> {
        match block {
            core::COMPUTER => Some(Kind::Computer),
            core::TURTLE => Some(Kind::Turtle),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Computer => "computer",
            Kind::Turtle => "turtle",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Way {
    Forward,
    Back,
    Up,
    Down,
}

impl Way {
    fn parse(arg: Option<&Datum>) -> Result<Way, String> {
        match arg {
            None | Some(Datum::Nil) => Ok(Way::Forward),
            Some(Datum::Key(name) | Datum::Str(name)) => match name.as_str() {
                "forward" => Ok(Way::Forward),
                "back" => Ok(Way::Back),
                "up" => Ok(Way::Up),
                "down" => Ok(Way::Down),
                other => Err(format!("{other} is not a direction: use :forward, :back, :up or :down")),
            },
            Some(_) => Err("a direction is one of :forward, :back, :up and :down".into()),
        }
    }
}

/// Something a turtle does that takes time.
#[derive(Clone, PartialEq, Debug)]
enum Action {
    Move(Way),
    /// Quarter turns clockwise.
    Turn(u8),
    Dig(Way),
    Place(Way, BlockId),
    Scan,
}

struct Job {
    call: u64,
    action: Action,
}

struct Transmission {
    sender: u64,
    from: BlockPos,
    channel: i64,
    message: Datum,
}

/// A machine's place in the world: everything about it that is not the
/// computer itself.
struct Body {
    id: u64,
    kind: Kind,
    pos: BlockPos,
    /// Index into [`FACINGS`].
    facing: u8,
    inventory: BTreeMap<BlockId, u32>,
    /// What the turtle has been told to do, in order. The first entry is
    /// under way and is carried out at tick `ready`.
    queue: VecDeque<Job>,
    ready: u64,
    next_call: u64,
    channels: BTreeSet<i64>,
    sent_this_tick: usize,
    viewers: Vec<ClientId>,
    /// What the viewers were last sent.
    shown: Option<(u64, MachinePower, String)>,
    /// Fingerprint of what the world's store holds of this machine.
    saved: Option<(u64, u64)>,
}

impl Body {
    fn new(id: u64, kind: Kind, pos: BlockPos) -> Body {
        Body {
            id,
            kind,
            pos,
            facing: 0,
            inventory: BTreeMap::new(),
            queue: VecDeque::new(),
            ready: 0,
            next_call: 0,
            channels: BTreeSet::new(),
            sent_this_tick: 0,
            viewers: Vec::new(),
            shown: None,
            saved: None,
        }
    }

    fn step(&self, way: Way) -> BlockPos {
        let [x, y, z] = match way {
            Way::Forward => FACINGS[self.facing as usize].1,
            Way::Back => FACINGS[(self.facing as usize + 2) % 4].1,
            Way::Up => [0, 1, 0],
            Way::Down => [0, -1, 0],
        };
        self.pos.offset(x, y, z)
    }

    fn items(&self) -> u32 {
        self.inventory.values().sum()
    }
}

struct Unit {
    machine: Machine,
    body: Body,
}

/// Every machine in the world.
#[derive(Resource)]
pub struct Machines {
    units: BTreeMap<u64, Unit>,
    by_pos: FxHashMap<BlockPos, u64>,
    next_id: u64,
    rom: Arc<Rom>,
    /// Terminal input waiting for the next tick.
    input: Vec<(ClientId, u64, MachineInput)>,
    /// Which machine is waiting for which [`DeviceBus`] call.
    device_calls: BTreeMap<u64, u64>,
    /// Radio messages sent this tick, heard in the next.
    airwaves: Vec<Transmission>,
    /// Machines destroyed since the last save, whose records are to go.
    destroyed: Vec<u64>,
    /// The `next_id` the store holds.
    saved_next_id: u64,
}

/// What the world's store keeps of a machine, in the record
/// `machine/<id>`: its disk and its body. Memory is not kept; a machine
/// that was on starts again from its disk, as after a power cut.
#[derive(Serialize, Deserialize)]
struct MachineRecord {
    turtle: bool,
    pos: BlockPos,
    facing: u8,
    /// By block name, which unlike a block id means the same in every
    /// session.
    inventory: Vec<(String, u32)>,
    label: String,
    on: bool,
    disk: FileSystem,
}

const RECORDS: &str = "machine/";
const RECORD_VERSION: u8 = 1;
/// The record holding the id the next machine gets.
const NEXT_ID_KEY: &str = "machines";

/// Libraries and manual pages for the devices this module provides. A
/// machine loads `/rom/lib/<kind>.lisp` for each kind of device it finds.
const ROM_FILES: [(&str, &str); 6] = [
    ("lib/env.lisp", include_str!("../rom/lib/env.lisp")),
    ("lib/radio.lisp", include_str!("../rom/lib/radio.lisp")),
    ("lib/turtle.lisp", include_str!("../rom/lib/turtle.lisp")),
    ("help/env.txt", include_str!("../rom/help/env.txt")),
    ("help/radio.txt", include_str!("../rom/help/radio.txt")),
    ("help/turtle.txt", include_str!("../rom/help/turtle.txt")),
];

/// The ROM of the machines of a world: the standard system plus what goes
/// with the devices found there.
pub fn world_rom() -> Rom {
    let mut rom = standard_rom();
    for (path, content) in ROM_FILES {
        rom.add(path, content);
    }
    rom
}

impl Default for Machines {
    fn default() -> Self {
        Self::new(world_rom())
    }
}

impl Machines {
    /// `rom` is the read-only `/rom` of every machine: its operating system
    /// and manual.
    pub fn new(rom: Rom) -> Self {
        Self {
            units: BTreeMap::new(),
            by_pos: FxHashMap::default(),
            next_id: 1,
            rom: Arc::new(rom),
            input: Vec::new(),
            device_calls: BTreeMap::new(),
            airwaves: Vec::new(),
            destroyed: Vec::new(),
            saved_next_id: 1,
        }
    }

    pub fn len(&self) -> usize {
        self.units.len()
    }

    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }

    /// The machine whose block is at `pos`.
    pub fn at(&self, pos: BlockPos) -> Option<&Machine> {
        self.by_pos.get(&pos).and_then(|id| self.units.get(id)).map(|unit| &unit.machine)
    }

    pub fn get(&self, id: u64) -> Option<&Machine> {
        self.units.get(&id).map(|unit| &unit.machine)
    }

    /// For embedders and tests: direct access to a machine, e.g. to put
    /// files on its disk.
    pub fn get_mut(&mut self, id: u64) -> Option<&mut Machine> {
        self.units.get_mut(&id).map(|unit| &mut unit.machine)
    }

    /// Where a machine stands.
    pub fn position(&self, id: u64) -> Option<BlockPos> {
        self.units.get(&id).map(|unit| unit.body.pos)
    }

    fn queue_input(&mut self, client: ClientId, machine: u64, input: MachineInput) {
        self.input.push((client, machine, input));
    }

    /// Forgets a client that has gone.
    fn disconnect(&mut self, client: ClientId) {
        for unit in self.units.values_mut() {
            unit.body.viewers.retain(|viewer| *viewer != client);
        }
    }

    fn create(&mut self, pos: BlockPos, kind: Kind, now: u64) {
        let id = self.next_id;
        self.next_id += 1;
        let mut machine = Machine::new(Config::new(id, self.rom.clone()));
        machine.boot(now, false);
        self.insert(machine, Body::new(id, kind, pos));
    }

    fn insert(&mut self, machine: Machine, body: Body) {
        self.by_pos.insert(body.pos, body.id);
        self.units.insert(body.id, Unit { machine, body });
    }

    fn destroy(&mut self, id: u64, outbox: &mut Outbox) {
        let Some(unit) = self.units.remove(&id) else { return };
        self.destroyed.push(id);
        if self.by_pos.get(&unit.body.pos) == Some(&id) {
            self.by_pos.remove(&unit.body.pos);
        }
        self.device_calls.retain(|_, machine| *machine != id);
        for viewer in unit.body.viewers {
            outbox.clients.push((Some(viewer), SimToClient::TerminalClosed { machine: id }));
        }
    }

    /// Makes the index agree with the block that is now at `pos`.
    fn reconcile(&mut self, pos: BlockPos, block: BlockId, now: u64, outbox: &mut Outbox) {
        let wanted = Kind::of(block);
        if let Some(&id) = self.by_pos.get(&pos) {
            if self.units.get(&id).map(|unit| unit.body.kind) == wanted {
                return;
            }
            self.destroy(id, outbox);
        }
        if let Some(kind) = wanted {
            if self.units.len() >= MAX_MACHINES {
                outbox.broadcast(SimToClient::Log {
                    source: "machines".into(),
                    level: LogLevel::Warn,
                    text: format!("this world already runs {MAX_MACHINES} machines; the new one stays dark"),
                });
                return;
            }
            self.create(pos, kind, now);
        }
    }

    fn open(&mut self, client: ClientId, id: u64, now: u64, outbox: &mut Outbox) {
        // A player looks at one terminal at a time.
        for (other, unit) in &mut self.units {
            if *other != id && unit.body.viewers.contains(&client) {
                unit.body.viewers.retain(|viewer| *viewer != client);
                outbox.clients.push((Some(client), SimToClient::TerminalClosed { machine: *other }));
            }
        }
        let Some(unit) = self.units.get_mut(&id) else { return };
        if unit.body.viewers.len() >= MAX_VIEWERS && !unit.body.viewers.contains(&client) {
            return;
        }
        unit.body.viewers.retain(|viewer| *viewer != client);
        unit.body.viewers.push(client);
        // Have the screen sent again, to the newcomer too.
        unit.body.shown = None;
        if *unit.machine.power() == Power::Off {
            unit.machine.boot(now, false);
        }
    }

    fn apply_input(&mut self, client: ClientId, id: u64, input: MachineInput, now: u64, outbox: &mut Outbox) {
        let Some(unit) = self.units.get_mut(&id) else { return };
        if !unit.body.viewers.contains(&client) {
            return;
        }
        match input {
            MachineInput::Key(name) if name.len() <= MAX_KEY_LEN => unit.machine.key(&name),
            MachineInput::Text(text) if text.len() <= MAX_TEXT_LEN => unit.machine.text(&text),
            MachineInput::Paste(text) if text.len() <= MAX_PASTE_LEN => unit.machine.paste(&text),
            MachineInput::Key(_) | MachineInput::Text(_) | MachineInput::Paste(_) => {}
            MachineInput::Boot { safe_mode } => {
                unit.body.queue.clear();
                unit.machine.boot(now, safe_mode);
            }
            MachineInput::Shutdown => {
                unit.body.queue.clear();
                unit.machine.shutdown();
            }
            MachineInput::Close => {
                unit.body.viewers.retain(|viewer| *viewer != client);
                outbox.clients.push((Some(client), SimToClient::TerminalClosed { machine: id }));
            }
        }
    }
}

// ------------------------------------------------------------------- systems

/// Adds machines to the simulation. `geology` answers what the sensors ask.
pub fn install(app: &mut App, geology: Generator) {
    app.world.init_resource::<Machines>();
    app.world.insert_resource(Geology(geology));
    app.add_systems(Step::Input, receive);
    app.add_systems(Step::Machines, (restore, adopt, sync, run, anchor, save));
}

/// Brings back the machines the world's store holds. Does something on
/// the first tick only.
fn restore(
    mut archive: ResMut<Archive>,
    mut machines: ResMut<Machines>,
    mut blocks: ResMut<Blocks>,
    clock: Res<Clock>,
) {
    if let Some(next_id) = archive.take::<u64>(NEXT_ID_KEY, RECORD_VERSION) {
        machines.next_id = machines.next_id.max(next_id);
        machines.saved_next_id = next_id;
    }
    for (id, record) in archive.take_all::<MachineRecord>(RECORDS, RECORD_VERSION) {
        let Ok(id) = id.parse::<u64>() else { continue };
        if machines.units.len() >= MAX_MACHINES || machines.units.contains_key(&id) {
            continue;
        }
        let mut machine = Machine::new(Config::new(id, machines.rom.clone()));
        machine.disk_mut().adopt(record.disk);
        machine.set_label(&record.label);
        if record.on {
            machine.boot(clock.tick, false);
        }
        let kind = if record.turtle { Kind::Turtle } else { Kind::Computer };
        let mut body = Body::new(id, kind, record.pos);
        body.facing = record.facing % FACINGS.len() as u8;
        for (name, count) in record.inventory {
            if let Some(block) = blocks.named(&name) {
                *body.inventory.entry(block).or_default() += count;
            }
        }
        body.saved = Some(fingerprint(&machine, &body));
        machines.next_id = machines.next_id.max(id + 1);
        machines.insert(machine, body);
    }
}

/// Makes the machines and the blocks of a chunk that came back from the
/// store agree. They were saved together and normally do; if a save was
/// damaged, the blocks win: a machine without its block is removed, and a
/// machine block without a machine gets a new, empty one.
fn adopt(
    mut restored: MessageReader<ChunkRestored>,
    mut machines: ResMut<Machines>,
    mut outbox: ResMut<Outbox>,
    terrain: Res<Terrain>,
    clock: Res<Clock>,
) {
    for &ChunkRestored(chunk) in restored.read() {
        let inside: Vec<BlockPos> = machines
            .units
            .values()
            .map(|unit| unit.body.pos)
            .filter(|pos| ChunkPos::containing(*pos) == chunk)
            .collect();
        for pos in inside {
            let block = terrain.voxels.block(pos).unwrap_or(BlockId::AIR);
            machines.reconcile(pos, block, clock.tick, &mut outbox);
        }
        let Some(blocks) = terrain.voxels.chunk(chunk) else { continue };
        if !blocks.kinds().any(|block| Kind::of(block).is_some()) {
            continue;
        }
        let origin = chunk.origin();
        for (x, y, z) in
            (0..CHUNK_SIZE).flat_map(|z| (0..CHUNK_SIZE).flat_map(move |y| (0..CHUNK_SIZE).map(move |x| (x, y, z))))
        {
            let block = blocks.get(local_index(x as usize, y as usize, z as usize));
            if Kind::of(block).is_some() {
                machines.reconcile(origin.offset(x, y, z), block, clock.tick, &mut outbox);
            }
        }
    }
}

/// What decides whether a machine's record is out of date: the revision
/// of its disk, and a hash of the rest of the record.
fn fingerprint(machine: &Machine, body: &Body) -> (u64, u64) {
    let mut hasher = rustc_hash::FxHasher::default();
    (body.pos, body.facing, &body.inventory, machine.label(), *machine.power() == Power::On).hash(&mut hasher);
    (machine.disk().revision(), hasher.finish())
}

/// Writes the machines that changed to the world's store.
fn save(mut archive: ResMut<Archive>, mut machines: ResMut<Machines>, blocks: Res<Blocks>) {
    if !archive.due() {
        return;
    }
    let machines = &mut *machines;
    for id in machines.destroyed.drain(..) {
        archive.delete(format!("{RECORDS}{id}"));
    }
    if machines.saved_next_id != machines.next_id {
        machines.saved_next_id = machines.next_id;
        archive.put(NEXT_ID_KEY.into(), RECORD_VERSION, &machines.next_id);
    }
    for (id, Unit { machine, body }) in &mut machines.units {
        let now = fingerprint(machine, body);
        if body.saved == Some(now) {
            continue;
        }
        body.saved = Some(now);
        let name = |block: &BlockId| blocks.registry.get(*block).map(|def| def.name.clone());
        let record = MachineRecord {
            turtle: body.kind == Kind::Turtle,
            pos: body.pos,
            facing: body.facing,
            inventory: body.inventory.iter().filter_map(|(block, count)| Some((name(block)?, *count))).collect(),
            label: machine.label().to_string(),
            on: *machine.power() == Power::On,
            disk: machine.disk().clone(),
        };
        archive.put(format!("{RECORDS}{id}"), RECORD_VERSION, &record);
    }
}

/// Keeps the world loaded around each machine, so that it can go on
/// working when no player is near.
fn anchor(machines: Res<Machines>, mut anchors: ResMut<Anchors>) {
    anchors.0.extend(machines.units.values().map(|unit| Anchor::unseen(ChunkPos::containing(unit.body.pos))));
}

fn receive(mut inbox: MessageReader<FromClient>, mut gone: MessageReader<ClientLeft>, mut machines: ResMut<Machines>) {
    for &ClientLeft(client) in gone.read() {
        machines.disconnect(client);
    }
    for FromClient { client, msg } in inbox.read() {
        if let ClientToSim::Machine { machine, input } = msg {
            machines.queue_input(*client, *machine, input.clone());
        }
    }
}

/// Keeps the set of machines in step with the blocks of the world, and
/// applies what players did at terminals.
fn sync(
    mut machines: ResMut<Machines>,
    mut changed: MessageReader<BlockChanged>,
    mut used: MessageReader<BlockUsed>,
    mut outbox: ResMut<Outbox>,
    terrain: Res<Terrain>,
    clock: Res<Clock>,
) {
    let now = clock.tick;
    for change in changed.read() {
        // Only what is there now matters: a turtle that moved has already
        // updated the index, and a block may have changed twice.
        if Kind::of(change.old).is_some() || Kind::of(change.new).is_some() {
            let block = terrain.voxels.block(change.pos).unwrap_or(BlockId::AIR);
            machines.reconcile(change.pos, block, now, &mut outbox);
        }
    }
    for event in used.read() {
        if let Some(&id) = machines.by_pos.get(&event.pos) {
            machines.open(event.player, id, now, &mut outbox);
        }
    }
    for (client, id, input) in std::mem::take(&mut machines.input) {
        machines.apply_input(client, id, input, now, &mut outbox);
    }
}

/// Runs every machine for one tick.
fn run(
    mut machines: ResMut<Machines>,
    mut terrain: ResMut<Terrain>,
    mut devices: ResMut<DeviceBus>,
    mut changed: MessageWriter<BlockChanged>,
    mut outbox: ResMut<Outbox>,
    mut stats: ResMut<Stats>,
    blocks: Res<Blocks>,
    geology: Res<Geology>,
    clock: Res<Clock>,
) {
    let now = clock.tick;
    let Machines { units, by_pos, device_calls, airwaves, .. } = &mut *machines;
    stats.machines = units.len() as u32;

    let waiting: Vec<u64> = device_calls.keys().copied().collect();
    for call in waiting {
        if let Some(result) = devices.take_reply(call) {
            let id = device_calls.remove(&call).expect("listed above");
            if let Some(unit) = units.get_mut(&id) {
                unit.machine.complete(call, result);
            }
        }
    }

    for transmission in airwaves.drain(..) {
        for unit in units.values_mut() {
            let body = &unit.body;
            if body.id == transmission.sender || !body.channels.contains(&transmission.channel) {
                continue;
            }
            let distance = distance(body.pos, transmission.from);
            if distance <= RADIO_RANGE {
                unit.machine.event(
                    "radio",
                    vec![
                        Datum::Int(transmission.channel),
                        Datum::Int(transmission.sender as i64),
                        Datum::Float(distance),
                        transmission.message.clone(),
                    ],
                );
            }
        }
    }

    let running = units.values().filter(|unit| *unit.machine.power() == Power::On).count() as u64;
    let budget = BUDGET.min(TOTAL_BUDGET / running.max(1));
    let registry = &blocks.registry;
    for unit in units.values_mut() {
        let Unit { machine, body } = unit;
        if body.queue.front().is_some() && now >= body.ready {
            let job = body.queue.pop_front().expect("checked above");
            let result = perform(body, &job.action, &mut terrain, registry, by_pos, &mut changed);
            machine.complete(job.call, result);
            if let Some(next) = body.queue.front() {
                body.ready = now + duration(body, &next.action, &terrain, registry);
            }
        }
        body.sent_this_tick = 0;
        let mut bus = WorldBus {
            body,
            terrain: &terrain,
            registry,
            devices: &mut devices,
            device_calls,
            airwaves,
            generator: &geology.0,
            now,
        };
        machine.tick(now, &mut bus, budget);
        if *machine.power() != Power::On {
            body.queue.clear();
        }

        if !body.viewers.is_empty() {
            let power = match machine.power() {
                Power::Off => MachinePower::Off,
                Power::On => MachinePower::On,
                Power::Halted(_) => MachinePower::Halted,
            };
            let state = (machine.terminal().revision(), power, machine.label().to_string());
            if body.shown.as_ref() != Some(&state) {
                let screen = screen(machine, power, body.kind);
                for viewer in &body.viewers {
                    outbox
                        .clients
                        .push((Some(*viewer), SimToClient::Terminal { machine: body.id, screen: screen.clone() }));
                }
                body.shown = Some(state);
            }
        }
    }
}

fn screen(machine: &Machine, power: MachinePower, kind: Kind) -> Screen {
    let terminal = machine.terminal();
    let (width, height) = terminal.size();
    let cells = terminal.cells();
    Screen {
        width,
        height,
        text: cells.iter().map(|cell| cell.ch).collect(),
        colors: rve_protocol::Bytes(cells.iter().map(|cell| (cell.fg & 15) | (cell.bg & 15) << 4).collect()),
        cursor: (terminal.cursor_visible && power == MachinePower::On).then(|| terminal.cursor()),
        power,
        label: machine.label().to_string(),
        kind: kind.name().to_string(),
    }
}

fn distance(a: BlockPos, b: BlockPos) -> f64 {
    let (dx, dy, dz) = (f64::from(a.x - b.x), f64::from(a.y - b.y), f64::from(a.z - b.z));
    (dx * dx + dy * dy + dz * dz).sqrt()
}

// --------------------------------------------------------------- the turtle

/// How many ticks an action takes, judged when it begins.
fn duration(body: &Body, action: &Action, terrain: &Terrain, registry: &BlockRegistry) -> u64 {
    match action {
        Action::Move(_) => MOVE_TICKS,
        Action::Turn(_) => TURN_TICKS,
        Action::Place(..) => PLACE_TICKS,
        Action::Scan => SCAN_TICKS,
        Action::Dig(way) => {
            let block = terrain.voxels.block(body.step(*way)).unwrap_or(BlockId::AIR);
            u64::from(registry.get(block).map_or(0, |def| def.hardness)).max(2)
        }
    }
}

/// Carries out an action whose time has come.
fn perform(
    body: &mut Body,
    action: &Action,
    terrain: &mut Terrain,
    registry: &BlockRegistry,
    by_pos: &mut FxHashMap<BlockPos, u64>,
    changed: &mut MessageWriter<BlockChanged>,
) -> Result<Datum, String> {
    let cause = ChangeCause::Machine(body.id);
    let mut set = |terrain: &mut Terrain, pos: BlockPos, block: BlockId| {
        if let Some(old) = terrain.set_block(pos, block)
            && old != block
        {
            changed.write(BlockChanged { pos, old, new: block, cause });
        }
    };
    match *action {
        Action::Turn(quarters) => {
            body.facing = (body.facing + quarters) % 4;
            Ok(Datum::key(FACINGS[body.facing as usize].0))
        }
        Action::Move(way) => {
            let target = body.step(way);
            // The turtle's own block may be gone: dug by another turtle
            // this very tick, before the index caught up.
            let here = terrain.voxels.block(body.pos);
            let free = terrain.voxels.block(target).is_some_and(|block| !registry.is_solid(block));
            if here != Some(core::TURTLE) || !free || by_pos.contains_key(&target) {
                return Ok(Datum::Bool(false));
            }
            set(terrain, body.pos, BlockId::AIR);
            set(terrain, target, core::TURTLE);
            by_pos.remove(&body.pos);
            by_pos.insert(target, body.id);
            body.pos = target;
            Ok(Datum::Bool(true))
        }
        Action::Dig(way) => {
            let target = body.step(way);
            let block = terrain.voxels.block(target).unwrap_or(BlockId::AIR);
            if !registry.is_solid(block) {
                return Ok(Datum::Nil);
            }
            if body.items() >= MAX_ITEMS {
                return Err("the inventory is full".into());
            }
            set(terrain, target, BlockId::AIR);
            *body.inventory.entry(block).or_default() += 1;
            Ok(registry.get(block).map_or(Datum::Nil, |def| Datum::Str(def.name.clone())))
        }
        Action::Place(way, block) => {
            let target = body.step(way);
            let Some(count) = body.inventory.get_mut(&block) else {
                return Err("there is none of that in the inventory".into());
            };
            let free = terrain.voxels.block(target).is_some_and(|there| !registry.is_solid(there));
            if !free || by_pos.contains_key(&target) {
                return Ok(Datum::Bool(false));
            }
            *count -= 1;
            body.inventory.retain(|_, count| *count > 0);
            set(terrain, target, block);
            Ok(Datum::Bool(true))
        }
        Action::Scan => {
            let mut found: BTreeMap<BlockId, i64> = BTreeMap::new();
            for dy in -SCAN_RADIUS..=SCAN_RADIUS {
                for dz in -SCAN_RADIUS..=SCAN_RADIUS {
                    for dx in -SCAN_RADIUS..=SCAN_RADIUS {
                        match terrain.voxels.block(body.pos.offset(dx, dy, dz)) {
                            Some(block) if !block.is_air() => *found.entry(block).or_default() += 1,
                            _ => {}
                        }
                    }
                }
            }
            // The turtle does not count itself.
            if let Some(count) = found.get_mut(&core::TURTLE) {
                *count -= 1;
            }
            found.retain(|_, count| *count > 0);
            let mut entries: Vec<(String, i64)> = found
                .into_iter()
                .filter_map(|(block, count)| registry.get(block).map(|def| (def.name.clone(), count)))
                .collect();
            entries.sort();
            Ok(Datum::Map(entries.into_iter().map(|(name, count)| (Datum::Str(name), Datum::Int(count))).collect()))
        }
    }
}

// ------------------------------------------------------------------ the bus

/// The generator that made the world, kept for what it knows about any
/// place: its climate.
#[derive(Resource)]
pub struct Geology(pub Generator);

/// What one machine is plugged into during one tick.
struct WorldBus<'a> {
    body: &'a mut Body,
    terrain: &'a Terrain,
    registry: &'a BlockRegistry,
    devices: &'a mut DeviceBus,
    device_calls: &'a mut BTreeMap<u64, u64>,
    airwaves: &'a mut Vec<Transmission>,
    generator: &'a Generator,
    now: u64,
}

fn methods(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(name, help)| (name.to_string(), help.to_string())).collect()
}

/// A sensor reading, to the precision the instrument has: `steps` to the
/// unit.
fn reading(value: f32, steps: f64) -> Datum {
    Datum::Float((f64::from(value) * steps).round() / steps)
}

fn position(pos: BlockPos) -> Datum {
    Datum::List(vec![pos.x.into(), pos.y.into(), pos.z.into()])
}

impl WorldBus<'_> {
    /// The block beside the machine on a named side, if it is a device.
    fn neighbour(&self, side: &str) -> Option<(BlockPos, BlockId)> {
        let (_, [x, y, z]) = SIDES.iter().find(|(name, _)| *name == side)?;
        let pos = self.body.pos.offset(*x, *y, *z);
        let block = self.terrain.voxels.block(pos)?;
        self.devices.device_at(block).map(|_| (pos, block))
    }

    fn env(&mut self, method: &str) -> Result<Datum, String> {
        let pos = self.body.pos;
        let date = Date(self.now);
        let climate = self.generator.climate(pos.x, pos.y, pos.z);
        Ok(match method {
            "position" => position(pos),
            "temperature" => reading(climate.temperature + date.temperature_offset(), 10.0),
            "rainfall" => reading(climate.rainfall * RAINFALL_MM, 1.0),
            "light" => reading(date.daylight(), 100.0),
            "time" => Datum::Map(vec![
                (Datum::key("year"), Datum::Int(date.year() as i64)),
                (Datum::key("day"), Datum::Int(date.day_of_year() as i64)),
                (Datum::key("hour"), reading(date.hour(), 100.0)),
                (Datum::key("season"), Datum::key(date.season().name())),
            ]),
            _ => return Err(format!("env has no method {method}")),
        })
    }

    fn radio(&mut self, method: &str, args: Vec<Datum>) -> Result<Datum, String> {
        let channel = || args.first().and_then(Datum::as_int).ok_or("a channel is a whole number".to_string());
        Ok(match method {
            "open" => {
                let channel = channel()?;
                if self.body.channels.len() >= MAX_CHANNELS && !self.body.channels.contains(&channel) {
                    return Err(format!("the radio listens to at most {MAX_CHANNELS} channels"));
                }
                self.body.channels.insert(channel);
                Datum::Bool(true)
            }
            "close" => Datum::Bool(self.body.channels.remove(&channel()?)),
            "channels" => Datum::List(self.body.channels.iter().map(|channel| Datum::Int(*channel)).collect()),
            "send" => {
                let channel = channel()?;
                if self.body.sent_this_tick >= MAX_TRANSMISSIONS_PER_TICK {
                    return Err("the radio cannot send that fast".into());
                }
                self.body.sent_this_tick += 1;
                let message = args.into_iter().nth(1).unwrap_or_default();
                self.airwaves.push(Transmission { sender: self.body.id, from: self.body.pos, channel, message });
                Datum::Bool(true)
            }
            _ => return Err(format!("the radio has no method {method}")),
        })
    }

    fn turtle(&mut self, method: &str, args: Vec<Datum>) -> Reply {
        let way = |index: usize| Way::parse(args.get(index));
        let action = match method {
            "forward" => Ok(Action::Move(Way::Forward)),
            "back" => Ok(Action::Move(Way::Back)),
            "up" => Ok(Action::Move(Way::Up)),
            "down" => Ok(Action::Move(Way::Down)),
            "turn-right" => Ok(Action::Turn(1)),
            "turn-left" => Ok(Action::Turn(3)),
            "dig" => way(0).map(Action::Dig),
            "scan" => Ok(Action::Scan),
            "place" => (|| {
                let name = args.first().and_then(Datum::as_str).ok_or("place takes the name of a block")?;
                let block = self.registry.id(name).ok_or_else(|| format!("there is no block called {name}"))?;
                Ok(Action::Place(way(1)?, block))
            })(),
            "inspect" => {
                return Reply::Now(way(0).map(|way| {
                    let block = self.terrain.voxels.block(self.body.step(way)).unwrap_or(BlockId::AIR);
                    match self.registry.get(block) {
                        Some(def) if !block.is_air() => Datum::Str(def.name.clone()),
                        _ => Datum::Nil,
                    }
                }));
            }
            "inventory" => {
                let mut entries: Vec<(String, u32)> = self
                    .body
                    .inventory
                    .iter()
                    .filter_map(|(block, count)| self.registry.get(*block).map(|def| (def.name.clone(), *count)))
                    .collect();
                entries.sort();
                return Reply::Now(Ok(Datum::Map(
                    entries.into_iter().map(|(name, count)| (Datum::Str(name), Datum::Int(count.into()))).collect(),
                )));
            }
            "facing" => return Reply::Now(Ok(Datum::key(FACINGS[self.body.facing as usize].0))),
            _ => Err(format!("the turtle has no method {method}")),
        };
        let action: Action = match action {
            Ok(action) => action,
            Err(message) => return Reply::Now(Err(message)),
        };
        if self.body.queue.len() >= MAX_QUEUED_ACTIONS {
            return Reply::Now(Err("the turtle has too much to do already".into()));
        }
        if self.body.queue.is_empty() {
            self.body.ready = self.now + duration(self.body, &action, self.terrain, self.registry);
        }
        self.body.next_call += 1;
        let call = LOCAL_CALL | self.body.next_call;
        self.body.queue.push_back(Job { call, action });
        Reply::Later(call)
    }
}

impl Bus for WorldBus<'_> {
    fn devices(&mut self) -> Vec<DeviceInfo> {
        let mut found = vec![
            DeviceInfo { name: "env".into(), kind: "env".into() },
            DeviceInfo { name: "radio".into(), kind: "radio".into() },
        ];
        if self.body.kind == Kind::Turtle {
            found.push(DeviceInfo { name: "turtle".into(), kind: "turtle".into() });
        }
        for (side, _) in SIDES {
            if let Some((_, block)) = self.neighbour(side)
                && let Some(device) = self.devices.device_at(block)
            {
                found.push(DeviceInfo { name: side.into(), kind: format!("{}:{}", device.owner, device.kind) });
            }
        }
        found
    }

    fn describe(&mut self, device: &str) -> Option<DeviceDoc> {
        match device {
            "env" => Some(DeviceDoc {
                kind: "env".into(),
                summary: "Senses the machine's surroundings.".into(),
                methods: methods(&[
                    ("position", "Where the machine is, as [x y z]."),
                    ("temperature", "Degrees Celsius here and now."),
                    ("rainfall", "Millimetres of rain this place gets in a year."),
                    ("light", "Daylight, from 0.0 at night to 1.0."),
                    ("time", "The date: {:year :day :hour :season}."),
                ]),
            }),
            "radio" => Some(DeviceDoc {
                kind: "radio".into(),
                summary: format!("Talks to machines within {RADIO_RANGE} blocks. See: help radio"),
                methods: methods(&[
                    ("open", "(channel) Start hearing a channel."),
                    ("close", "(channel) Stop hearing a channel."),
                    ("channels", "The channels being heard."),
                    ("send", "(channel message) Send data to everyone hearing the channel."),
                ]),
            }),
            "turtle" if self.body.kind == Kind::Turtle => Some(DeviceDoc {
                kind: "turtle".into(),
                summary: "Moves this machine and works the blocks around it. See: help turtle".into(),
                methods: methods(&[
                    ("forward", "Move one block. True if it moved. Also: back, up, down."),
                    ("turn-left", "Turn a quarter. Returns the new facing. Also: turn-right."),
                    ("dig", "(way) Dig the block that way. Its name, or nil for nothing."),
                    ("place", "(name way) Place a block from the inventory. True if placed."),
                    ("inspect", "(way) The name of the block that way, or nil."),
                    ("scan", "Count the blocks within a few metres, by name."),
                    ("inventory", "What the turtle carries: names to counts."),
                    ("facing", "Which way the turtle faces, e.g. :north."),
                ]),
            }),
            side => {
                let (_, block) = self.neighbour(side)?;
                let device = self.devices.device_at(block)?;
                Some(DeviceDoc {
                    kind: format!("{}:{}", device.owner, device.kind),
                    summary: device.doc.clone(),
                    methods: device.methods.iter().map(|method| (method.name.clone(), method.doc.clone())).collect(),
                })
            }
        }
    }

    fn call(&mut self, device: &str, method: &str, args: Vec<Datum>) -> Reply {
        match device {
            "env" => Reply::Now(self.env(method)),
            "radio" => Reply::Now(self.radio(method, args)),
            "turtle" if self.body.kind == Kind::Turtle => self.turtle(method, args),
            side => match self.neighbour(side) {
                Some((pos, block)) => {
                    let call = self.devices.request(pos, block, method, args);
                    self.device_calls.insert(call, self.body.id);
                    Reply::Later(call)
                }
                None => Reply::Now(Err(format!("no device named {device}"))),
            },
        }
    }
}
