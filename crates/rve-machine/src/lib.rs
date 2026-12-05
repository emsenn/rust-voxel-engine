//! The in-game computer.
//!
//! A [`Machine`] is a Lisp machine in the old sense: one address space, one
//! language from the kernel to the prompt, and everything above the system
//! calls written in that language and open to change while it runs. It has
//!
//! - a **processor**: an [`rve_lisp::Vm`], given a budget of instructions
//!   each tick;
//! - a **screen**: a [`Terminal`] of coloured text;
//! - a **disk**: a [`FileSystem`], with the operating system in read-only
//!   `/rom`;
//! - a **keyboard**: [`Machine::key`] and friends, delivered to whichever
//!   process holds the focus;
//! - a **bus**: whatever [`Bus`] the world plugs in. Devices are how a
//!   program touches anything outside the machine.
//!
//! The machine does nothing on its own. Its owner calls [`Machine::tick`]
//! with the current time, the devices attached at that moment, and how much
//! work the machine may do. Nothing here knows about voxels: the simulation
//! decides what a machine is attached to.
//!
//! # Design notes
//!
//! Three ideas are taken from Bussard, technomancy's programmable space
//! game. *Userspace first*: the shell, the editor and every command are Lisp
//! files in `/rom` that a player can read, copy and replace. *Manuals in the
//! world*: `/rom/help` documents the machine from the inside, and devices
//! bring their own pages. *Nothing is irreparable*: a machine can always be
//! booted in safe mode, which ignores the player's startup file.

mod datum;
mod fs;
mod rom;
mod sys;
mod term;

use std::collections::BTreeMap;
use std::sync::Arc;

use rve_lisp::{Limits, Pid, Status, Value, Vm};

pub use datum::{from_datum, to_datum};
pub use fs::{FileSystem, Rom, normalize};
pub use rom::standard_rom;
/// What device calls take and return, and what events carry: plain data
/// with no ties to any machine's heap.
pub use rve_protocol::Datum;
pub use term::{COLORS, Cell, Terminal};

/// A device as a program sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    /// What programs call it, e.g. `"turtle"`.
    pub name: String,
    /// What it is, e.g. `"turtle"` or `"tnt:detonator"`.
    pub kind: String,
}

/// A device's manual page.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DeviceDoc {
    pub kind: String,
    pub summary: String,
    /// Method names with a line of help each.
    pub methods: Vec<(String, String)>,
}

/// How a device answers a call.
#[derive(Clone, Debug, PartialEq)]
pub enum Reply {
    /// At once.
    Now(Result<Datum, String>),
    /// With this value, after the action has taken this many ticks.
    After(u32, Datum),
    /// Later, through [`Machine::complete`] with this call number.
    Later(u64),
}

/// The devices attached to a machine at this moment.
pub trait Bus {
    fn devices(&mut self) -> Vec<DeviceInfo>;
    fn describe(&mut self, device: &str) -> Option<DeviceDoc>;
    fn call(&mut self, device: &str, method: &str, args: Vec<Datum>) -> Reply;
}

/// Nothing attached.
pub struct NoBus;

impl Bus for NoBus {
    fn devices(&mut self) -> Vec<DeviceInfo> {
        Vec::new()
    }

    fn describe(&mut self, _: &str) -> Option<DeviceDoc> {
        None
    }

    fn call(&mut self, device: &str, _: &str, _: Vec<Datum>) -> Reply {
        Reply::Now(Err(format!("no device named {device}")))
    }
}

/// How a machine is built.
#[derive(Clone, Debug)]
pub struct Config {
    /// Unique among the machines of a world.
    pub id: u64,
    pub width: u16,
    pub height: u16,
    pub limits: Limits,
    /// Bytes of disk.
    pub disk: usize,
    pub rom: Arc<Rom>,
}

impl Config {
    pub fn new(id: u64, rom: Arc<Rom>) -> Config {
        Config { id, width: 64, height: 24, limits: Limits::default(), disk: 256 << 10, rom }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Power {
    Off,
    On,
    /// Stopped by a fault; only a reboot helps.
    Halted(String),
}

pub(crate) enum Request {
    Reboot,
    Shutdown,
}

/// Kernel state that system calls read and change.
pub(crate) struct Kernel {
    id: u64,
    label: String,
    safe_mode: bool,
    booted_at: u64,
    /// The process that receives the keyboard.
    focus: Option<Pid>,
    /// Whether the focused process handles ctrl-c itself.
    trap_interrupt: bool,
    /// Which processes asked for which kinds of event.
    subscriptions: Vec<(Pid, String)>,
    /// Device calls awaiting an answer, by call number.
    pending: BTreeMap<u64, Pid>,
    request: Option<Request>,
}

struct Event {
    kind: &'static str,
    payload: Vec<Datum>,
}

const KEYBOARD: [&str; 3] = ["key", "char", "paste"];
const MAX_QUEUED_EVENTS: usize = 256;

pub struct Machine {
    config: Config,
    vm: Option<Vm>,
    term: Terminal,
    fs: FileSystem,
    kernel: Kernel,
    events: Vec<Event>,
    power: Power,
}

impl Machine {
    /// A new machine, switched off, with an empty disk.
    pub fn new(config: Config) -> Machine {
        Machine {
            term: Terminal::new(config.width, config.height),
            fs: FileSystem::new(config.rom.clone(), config.disk),
            kernel: Kernel {
                id: config.id,
                label: String::new(),
                safe_mode: false,
                booted_at: 0,
                focus: None,
                trap_interrupt: false,
                subscriptions: Vec::new(),
                pending: BTreeMap::new(),
                request: None,
            },
            vm: None,
            events: Vec::new(),
            power: Power::Off,
            config,
        }
    }

    pub fn id(&self) -> u64 {
        self.config.id
    }

    pub fn label(&self) -> &str {
        &self.kernel.label
    }

    /// Names the machine, as its owner does with the `label` command.
    pub fn set_label(&mut self, label: &str) {
        self.kernel.label = label.chars().take(32).collect();
    }

    pub fn power(&self) -> &Power {
        &self.power
    }

    pub fn terminal(&self) -> &Terminal {
        &self.term
    }

    pub fn disk(&self) -> &FileSystem {
        &self.fs
    }

    pub fn disk_mut(&mut self) -> &mut FileSystem {
        &mut self.fs
    }

    /// Switches the machine on, or restarts it. Memory is cleared; the disk
    /// is kept. In safe mode the user's `/startup.lisp` is not run.
    pub fn boot(&mut self, now: u64, safe_mode: bool) {
        self.term.reset();
        self.events.clear();
        self.kernel.safe_mode = safe_mode;
        self.kernel.booted_at = now;
        self.kernel.focus = None;
        self.kernel.trap_interrupt = false;
        self.kernel.subscriptions.clear();
        self.kernel.pending.clear();
        self.kernel.request = None;

        let mut vm = Vm::new(self.config.limits);
        sys::install(&mut vm);
        vm.seed(self.config.id.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ now);
        vm.set_time(now);
        let Ok(Some(source)) = self.fs.read("/rom/boot.lisp").map(|s| s.map(String::from)) else {
            self.vm = None;
            return self.halt("no /rom/boot.lisp");
        };
        let mut sys = sys::Sys { term: &mut self.term, fs: &mut self.fs, kernel: &mut self.kernel, bus: &mut NoBus };
        let started = vm.boot(&mut sys, &source).and_then(|_| {
            let init = vm.global("init").ok_or("boot.lisp does not define init")?;
            vm.spawn(init, &[]).map_err(|e| vm.describe(&e))
        });
        self.vm = Some(vm);
        match started {
            Ok(_) => self.power = Power::On,
            Err(error) => self.halt(&format!("boot failed: {error}")),
        }
    }

    /// Switches the machine off. Memory is lost; the disk is kept.
    pub fn shutdown(&mut self) {
        self.vm = None;
        self.term.reset();
        self.power = Power::Off;
    }

    fn halt(&mut self, reason: &str) {
        if let Some(vm) = self.vm.as_mut() {
            vm.kill_all();
        }
        self.term.fg = 9;
        self.term.bg = 0;
        self.term.cursor_visible = false;
        self.term.write(&format!("\nSYSTEM HALTED: {reason}\nReboot to continue.\n"));
        self.power = Power::Halted(reason.to_string());
    }

    /// A key that is not text: `"enter"`, `"backspace"`, `"left"`, `"f1"`,
    /// or a chord such as `"ctrl-s"`.
    pub fn key(&mut self, name: &str) {
        self.event("key", vec![Datum::Str(name.into())]);
    }

    /// Typed text.
    pub fn text(&mut self, text: &str) {
        self.event("char", vec![Datum::Str(text.into())]);
    }

    /// Pasted text, delivered in one piece.
    pub fn paste(&mut self, text: &str) {
        self.event("paste", vec![Datum::Str(text.into())]);
    }

    /// Queues an event. Keyboard events go to the focused process; any
    /// other kind goes to the processes that subscribed to it, as the
    /// message `[:kind payload...]`.
    pub fn event(&mut self, kind: &'static str, payload: Vec<Datum>) {
        if self.power == Power::On && self.events.len() < MAX_QUEUED_EVENTS {
            self.events.push(Event { kind, payload });
        }
    }

    /// Answers a device call that was deferred with [`Reply::Later`].
    pub fn complete(&mut self, call: u64, result: Result<Datum, String>) {
        let (Some(pid), Some(vm)) = (self.kernel.pending.remove(&call), self.vm.as_mut()) else {
            return;
        };
        let result = result.and_then(|datum| from_datum(vm, &datum).map_err(|e| vm.describe(&e)));
        vm.unpark(pid, result);
    }

    fn deliver(&mut self) {
        let Some(vm) = self.vm.as_mut() else {
            return;
        };
        for event in self.events.drain(..) {
            let keyboard = KEYBOARD.contains(&event.kind);
            if keyboard && !self.kernel.trap_interrupt && event.payload == [Datum::Str("ctrl-c".into())] {
                // The one key the kernel handles itself: it always gets
                // the user out of a program that will not stop.
                if let Some(pid) = self.kernel.focus.take() {
                    vm.kill(pid);
                }
                continue;
            }
            let mut message = vec![vm.keyword(event.kind)];
            let converted: rve_lisp::Result<()> = event.payload.iter().try_for_each(|datum| {
                message.push(from_datum(vm, datum)?);
                Ok(())
            });
            let Ok(message) = converted.and_then(|_| vm.heap_mut().vector(message)) else {
                continue;
            };
            if keyboard {
                if let Some(pid) = self.kernel.focus {
                    vm.send(pid, message);
                }
            } else {
                for (pid, kind) in &self.kernel.subscriptions {
                    if kind == event.kind {
                        vm.send(*pid, message);
                    }
                }
            }
        }
    }

    /// Runs the machine for one tick: at most `budget` instructions.
    pub fn tick(&mut self, now: u64, bus: &mut dyn Bus, budget: u64) {
        if self.power != Power::On {
            return;
        }
        self.deliver();
        let Some(vm) = self.vm.as_mut() else {
            return;
        };
        vm.set_time(now);
        let mut sys = sys::Sys { term: &mut self.term, fs: &mut self.fs, kernel: &mut self.kernel, bus };
        let status = vm.run(&mut sys, budget);
        for exit in vm.take_exits() {
            self.kernel.subscriptions.retain(|(pid, _)| *pid != exit.pid);
            self.kernel.pending.retain(|_, pid| *pid != exit.pid);
            if self.kernel.focus == Some(exit.pid) {
                self.kernel.focus = None;
                self.kernel.trap_interrupt = false;
            }
            if let Some(error) = exit.error {
                // Whoever has the keyboard decides when to show it, so that
                // a report cannot scribble over an editor. With nobody
                // there, it goes straight to the screen.
                let report = format!("process {} stopped: {error}", exit.pid);
                let noticed = self.kernel.focus.is_some_and(|focus| {
                    let message = vm.heap_mut().string(&report).and_then(|text| {
                        let tag = vm.keyword("notice");
                        vm.heap_mut().vector(vec![tag, text])
                    });
                    message.is_ok_and(|message| vm.send(focus, message))
                });
                if !noticed {
                    let (fg, bg) = (self.term.fg, self.term.bg);
                    self.term.fg = 9;
                    self.term.bg = 0;
                    if self.term.cursor().0 > 0 {
                        self.term.write("\n");
                    }
                    self.term.write(&format!("{report}\n"));
                    self.term.fg = fg;
                    self.term.bg = bg;
                }
            }
        }
        let idle = vm.pids().is_empty();
        match self.kernel.request.take() {
            Some(Request::Reboot) => self.boot(now, false),
            Some(Request::Shutdown) => self.shutdown(),
            None if status == Status::OutOfMemory => self.halt("out of memory"),
            None if idle => self.halt("nothing left to run"),
            None => {}
        }
    }

    /// Evaluates Lisp source directly, outside any process. For tests and
    /// for hosts that preload definitions.
    pub fn eval(&mut self, source: &str) -> Result<String, String> {
        let vm = self.vm.as_mut().ok_or("the machine is off")?;
        let mut sys = sys::Sys { term: &mut self.term, fs: &mut self.fs, kernel: &mut self.kernel, bus: &mut NoBus };
        let value: Value = vm.boot(&mut sys, source)?;
        Ok(vm.repr(value))
    }
}
