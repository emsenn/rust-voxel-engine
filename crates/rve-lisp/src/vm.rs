//! The virtual machine: an interpreter loop, processes and their scheduler.
//!
//! # Execution
//!
//! Code runs on a *fiber*: a value stack plus a stack of call frames. The
//! interpreter never recurses on the host stack, so a fiber can stop after
//! any instruction and continue later. That one property gives everything
//! else here:
//!
//! - **metering**: every instruction costs one unit of fuel, and a fiber that
//!   runs out simply waits for the next call to [`Vm::run`];
//! - **blocking without threads**: a native function may answer "wake this
//!   process later" instead of returning a value;
//! - **snapshots**: a suspended fiber is plain data.
//!
//! # Processes
//!
//! A [`Vm`] runs many *processes*, each a fiber with a mailbox. They share
//! the heap but are scheduled cooperatively in slices, so no two ever run at
//! once and none can starve the others. They talk by `send` and `receive`.
//!
//! # Time
//!
//! The machine has no clock of its own. The embedder calls [`Vm::set_time`]
//! with a tick count; `sleep` and `receive` timeouts are measured in it.

use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::bail;
use crate::compile;
use crate::heap::{Capture, Error, Heap, Object, Op, Ref, Result, Symbol, Table, Value};
use crate::natives;
use crate::print;
use crate::read::{self, ReadError};

/// Process identifier. Never reused within one machine.
pub type Pid = u32;

/// A function implemented in Rust.
pub type NativeFn = fn(&mut Cx<'_>, &[Value]) -> Result<Outcome>;

/// What a native function hands to the interpreter.
pub struct Cx<'a> {
    pub vm: &'a mut Vm,
    pub host: &'a mut dyn Host,
    /// The calling process; 0 when evaluating outside any process.
    pub pid: Pid,
}

/// What a native function asks the interpreter to do next.
pub enum Outcome {
    /// Return this value to the caller.
    Value(Value),
    /// Call this function with these arguments and return its result.
    Call(Value, Vec<Value>),
    /// Wait for a message whose tag is one of `tags` (any message if empty).
    /// The call returns the message, or `nil` after `timeout` ticks.
    Receive { tags: Vec<Value>, timeout: Option<u64> },
    /// Return the value after this many ticks.
    Sleep(u64, Value),
    /// Wait until the embedder calls [`Vm::unpark`], which supplies the
    /// return value.
    Park,
    /// Return the value, but let other processes run first.
    Yield(Value),
    /// End the calling process.
    Exit,
}

/// The embedder's side of the machine: everything a program can do to the
/// outside world goes through here.
pub trait Host {
    /// Performs the host function registered with identifier `id`.
    fn call(&mut self, vm: &mut Vm, pid: Pid, id: u32, args: &[Value]) -> Result<Outcome>;
}

/// A host that offers nothing.
pub struct NoHost;

impl Host for NoHost {
    fn call(&mut self, _: &mut Vm, _: Pid, _: u32, _: &[Value]) -> Result<Outcome> {
        bail!("no host is attached")
    }
}

#[derive(Clone, Copy)]
pub(crate) enum NativeKind {
    Core(NativeFn),
    Host(u32),
}

pub(crate) struct NativeDef {
    pub name: String,
    pub min: u8,
    pub max: Option<u8>,
    pub kind: NativeKind,
}

/// Resource limits of one machine.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Limits {
    /// Bytes of live heap data.
    pub memory: usize,
    /// Processes alive at once.
    pub processes: usize,
    /// Messages waiting in one mailbox; further sends are dropped.
    pub mailbox: usize,
    /// Nested calls in one process.
    pub frames: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits { memory: 4 << 20, processes: 64, mailbox: 256, frames: 1000 }
    }
}

/// How [`Vm::run`] ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    /// Every process is waiting for something (or there are none).
    Idle,
    /// The fuel ran out while processes still had work to do.
    Busy,
    /// Live data exceeds the memory limit. The machine cannot continue.
    OutOfMemory,
}

/// A process that ended.
#[derive(Clone, Debug, PartialEq)]
pub struct Exit {
    pub pid: Pid,
    /// The error that killed it, or `None` if it finished or was stopped.
    pub error: Option<String>,
}

/// Instructions a process may run before the next one gets a turn.
const SLICE: i64 = 4000;
/// Fuel for one macro expansion.
pub(crate) const MACRO_FUEL: i64 = 200_000;
/// Fuel for one top-level form evaluated by [`Vm::boot`].
const BOOT_FUEL: i64 = 50_000_000;
const MAX_STACK: usize = 1 << 16;

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
struct Frame {
    closure: Ref,
    proto: Ref,
    pc: u32,
    /// Stack index of slot 0, which holds the callee.
    base: u32,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
struct Handler {
    frame: u32,
    height: u32,
    pc: u32,
}

#[derive(Serialize, Deserialize, Default, Debug)]
pub(crate) struct Fiber {
    stack: Vec<Value>,
    frames: Vec<Frame>,
    handlers: Vec<Handler>,
    /// Set until the first call has been made: the argument count.
    start: Option<u8>,
}

impl Fiber {
    fn starting(function: Value, args: &[Value]) -> Fiber {
        let mut stack = Vec::with_capacity(32);
        stack.push(function);
        stack.extend_from_slice(args);
        Fiber { stack, frames: Vec::new(), handlers: Vec::new(), start: Some(args.len() as u8) }
    }
}

#[derive(Serialize, Deserialize, Debug)]
enum State {
    Runnable,
    Receiving { tags: Vec<Value>, deadline: Option<u64> },
    Sleeping { until: u64, value: Value },
    Parked,
}

#[derive(Serialize, Deserialize)]
struct Proc {
    /// Taken out while the process is running.
    fiber: Option<Fiber>,
    mailbox: VecDeque<Value>,
    state: State,
    monitors: Vec<Pid>,
    /// An error to raise in the process when it next runs.
    pending_error: Option<String>,
}

enum Pause {
    Finished(Value),
    OutOfFuel,
    Blocked,
    Yielded,
}

/// Symbols the compiler needs to recognise.
#[derive(Clone, Copy)]
pub(crate) struct Specials {
    pub quote: Symbol,
    pub quasiquote: Symbol,
    pub unquote: Symbol,
    pub unquote_splicing: Symbol,
    pub if_: Symbol,
    pub do_: Symbol,
    pub def: Symbol,
    pub set: Symbol,
    pub fn_: Symbol,
    pub let_: Symbol,
    pub while_: Symbol,
    pub try_: Symbol,
    pub catch: Symbol,
    pub defmacro: Symbol,
    pub and: Symbol,
    pub or: Symbol,
    pub amp: Symbol,
    pub down: Symbol,
    pub normal: Symbol,
    pub killed: Symbol,
    pub noproc: Symbol,
}

impl Specials {
    fn new(heap: &mut Heap) -> Specials {
        Specials {
            quote: heap.intern("quote"),
            quasiquote: heap.intern("quasiquote"),
            unquote: heap.intern("unquote"),
            unquote_splicing: heap.intern("unquote-splicing"),
            if_: heap.intern("if"),
            do_: heap.intern("do"),
            def: heap.intern("def"),
            set: heap.intern("set!"),
            fn_: heap.intern("fn"),
            let_: heap.intern("let"),
            while_: heap.intern("while"),
            try_: heap.intern("try"),
            catch: heap.intern("catch"),
            defmacro: heap.intern("defmacro"),
            and: heap.intern("and"),
            or: heap.intern("or"),
            amp: heap.intern("&"),
            down: heap.intern("down"),
            normal: heap.intern("normal"),
            killed: heap.intern("killed"),
            noproc: heap.intern("noproc"),
        }
    }
}

/// The part of a machine that a snapshot stores.
#[derive(Serialize, Deserialize)]
struct Image {
    heap: Heap,
    globals: Vec<Option<Value>>,
    macros: BTreeMap<Symbol, Value>,
    procs: BTreeMap<Pid, Proc>,
    queue: VecDeque<Pid>,
    next_pid: Pid,
    now: u64,
    rng: u64,
    gensym: u64,
    pins: Vec<Value>,
    limits: Limits,
    debt: i64,
    /// Checked on restore: indices into the native table must still mean
    /// the same functions.
    native_names: Vec<String>,
}

/// One Lisp machine: a heap, its global definitions and its processes.
pub struct Vm {
    im: Image,
    natives: Vec<NativeDef>,
    native_ids: BTreeMap<String, u16>,
    pub(crate) sp: Specials,
    fuel: i64,
    /// While above zero, no collection runs. Held during compilation, which
    /// keeps forms in Rust data the collector cannot see.
    inhibit_gc: u32,
    exits: Vec<Exit>,
}

impl Vm {
    /// A machine with the core library loaded and no host functions.
    pub fn new(limits: Limits) -> Vm {
        let mut heap = Heap::new(limits.memory);
        let sp = Specials::new(&mut heap);
        let mut vm = Vm {
            im: Image {
                heap,
                globals: Vec::new(),
                macros: BTreeMap::new(),
                procs: BTreeMap::new(),
                queue: VecDeque::new(),
                next_pid: 1,
                now: 0,
                rng: 0x9e37_79b9_7f4a_7c15,
                gensym: 0,
                pins: Vec::new(),
                limits,
                debt: 0,
                native_names: Vec::new(),
            },
            natives: Vec::new(),
            native_ids: BTreeMap::new(),
            sp,
            fuel: 0,
            inhibit_gc: 0,
            exits: Vec::new(),
        };
        natives::install(&mut vm);
        vm.boot(&mut NoHost, natives::PRELUDE).expect("the prelude is valid");
        vm
    }

    // ---- definitions -----------------------------------------------------

    /// Defines a global function implemented in Rust. `max` of `None` means
    /// any number of arguments.
    pub fn define_native(&mut self, name: &str, min: u8, max: Option<u8>, function: NativeFn) {
        self.add_native(name, min, max, NativeKind::Core(function));
    }

    /// Defines a global function that is forwarded to [`Host::call`] with
    /// the given identifier.
    pub fn define_host(&mut self, name: &str, min: u8, max: Option<u8>, id: u32) {
        self.add_native(name, min, max, NativeKind::Host(id));
    }

    fn add_native(&mut self, name: &str, min: u8, max: Option<u8>, kind: NativeKind) {
        let index = self.natives.len() as u16;
        self.natives.push(NativeDef { name: name.into(), min, max, kind });
        self.native_ids.insert(name.into(), index);
        self.im.native_names.push(name.into());
        self.set_global(name, Value::Native(index));
    }

    pub(crate) fn native(&self, name: &str) -> Value {
        Value::Native(self.native_ids[name])
    }

    pub fn heap(&self) -> &Heap {
        &self.im.heap
    }

    pub fn heap_mut(&mut self) -> &mut Heap {
        &mut self.im.heap
    }

    pub fn intern(&mut self, name: &str) -> Symbol {
        self.im.heap.intern(name)
    }

    pub fn keyword(&mut self, name: &str) -> Value {
        Value::Key(self.im.heap.intern(name))
    }

    pub fn global(&mut self, name: &str) -> Option<Value> {
        let symbol = self.im.heap.intern(name);
        self.global_by_symbol(symbol)
    }

    pub(crate) fn global_by_symbol(&self, symbol: Symbol) -> Option<Value> {
        self.im.globals.get(symbol.0 as usize).copied().flatten()
    }

    pub fn set_global(&mut self, name: &str, value: Value) {
        let symbol = self.im.heap.intern(name);
        self.set_global_by_symbol(symbol, value);
    }

    fn set_global_by_symbol(&mut self, symbol: Symbol, value: Value) {
        let index = symbol.0 as usize;
        if self.im.globals.len() <= index {
            self.im.globals.resize(index + 1, None);
        }
        self.im.globals[index] = Some(value);
    }

    /// The names of all global definitions.
    pub fn global_names(&self) -> Vec<String> {
        let heap = &self.im.heap;
        let defined = self.im.globals.iter().enumerate().filter(|(_, value)| value.is_some());
        defined.map(|(index, _)| heap.name(Symbol(index as u32)).to_string()).collect()
    }

    pub(crate) fn macro_for(&self, symbol: Symbol) -> Option<Value> {
        self.im.macros.get(&symbol).copied()
    }

    pub(crate) fn set_macro(&mut self, symbol: Symbol, expander: Value) {
        self.im.macros.insert(symbol, expander);
    }

    /// Keeps a value alive for as long as the machine exists.
    pub fn pin(&mut self, value: Value) {
        self.im.pins.push(value);
    }

    pub(crate) fn next_gensym(&mut self) -> u64 {
        self.im.gensym += 1;
        self.im.gensym
    }

    /// A deterministic pseudo-random number (SplitMix64).
    pub(crate) fn next_random(&mut self) -> u64 {
        self.im.rng = self.im.rng.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.im.rng;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn seed(&mut self, seed: u64) {
        self.im.rng = seed;
    }

    /// Charges extra fuel for work a native function does in one call.
    pub fn charge(&mut self, units: usize) {
        self.fuel -= units as i64;
    }

    pub fn display(&self, value: Value) -> String {
        print::to_string(&self.im.heap, value, false)
    }

    pub fn repr(&self, value: Value) -> String {
        print::to_string(&self.im.heap, value, true)
    }

    /// The message of an error, as text.
    pub fn describe(&self, error: &Error) -> String {
        match error {
            Error::Thrown(value) => self.display(*value),
            Error::Msg(text) => text.clone(),
            Error::OutOfMemory => "out of memory".into(),
        }
    }

    // ---- reading and evaluating -----------------------------------------

    pub fn read_all(&mut self, source: &str) -> std::result::Result<Vec<Value>, ReadError> {
        read::read_all(&mut self.im.heap, source)
    }

    /// Compiles one form into a function of no arguments.
    pub fn compile(&mut self, host: &mut dyn Host, form: Value) -> Result<Value> {
        self.inhibit_gc += 1;
        let result = compile::compile(self, host, form);
        self.inhibit_gc -= 1;
        result
    }

    /// Calls `function` and runs it to completion, outside any process.
    /// The function may not wait for anything.
    pub fn eval_sync(&mut self, host: &mut dyn Host, function: Value, args: &[Value], fuel: i64) -> Result<Value> {
        let mut fiber = Fiber::starting(function, args);
        let saved = self.fuel;
        self.fuel = fuel;
        let result = match self.exec(&mut fiber, host, 0, true) {
            Ok(Pause::Finished(value)) => Ok(value),
            Ok(Pause::OutOfFuel) => Err(Error::msg("evaluation took too long")),
            Ok(Pause::Blocked | Pause::Yielded) => Err(Error::msg("cannot wait here")),
            Err(error) => Err(error),
        };
        let used = fuel - self.fuel;
        self.fuel = saved - used;
        result
    }

    /// Reads and evaluates every form of `source` in order, outside any
    /// process. For libraries and tests; programs should run as processes.
    pub fn boot(&mut self, host: &mut dyn Host, source: &str) -> std::result::Result<Value, String> {
        let forms = self.read_all(source).map_err(|e| e.to_string())?;
        // The forms not yet evaluated must survive collections.
        let pinned = self.im.pins.len();
        self.im.pins.extend_from_slice(&forms);
        let mut last = Ok(Value::Nil);
        for form in forms {
            last = self
                .compile(host, form)
                .and_then(|thunk| self.eval_sync(host, thunk, &[], BOOT_FUEL))
                .map_err(|e| self.describe(&e));
            if last.is_err() {
                break;
            }
        }
        self.im.pins.truncate(pinned);
        last
    }

    // ---- processes -------------------------------------------------------

    /// Starts a process that calls `function` with `args`.
    pub fn spawn(&mut self, function: Value, args: &[Value]) -> Result<Pid> {
        if self.im.procs.len() >= self.im.limits.processes {
            bail!("too many processes");
        }
        if args.len() > 255 {
            bail!("too many arguments");
        }
        let pid = self.im.next_pid;
        self.im.next_pid += 1;
        self.im.procs.insert(
            pid,
            Proc {
                fiber: Some(Fiber::starting(function, args)),
                mailbox: VecDeque::new(),
                state: State::Runnable,
                monitors: Vec::new(),
                pending_error: None,
            },
        );
        self.im.queue.push_back(pid);
        Ok(pid)
    }

    pub fn is_alive(&self, pid: Pid) -> bool {
        self.im.procs.contains_key(&pid)
    }

    pub fn pids(&self) -> Vec<Pid> {
        self.im.procs.keys().copied().collect()
    }

    /// Delivers a message. Returns false if the process is gone or its
    /// mailbox is full.
    pub fn send(&mut self, pid: Pid, message: Value) -> bool {
        let limit = self.im.limits.mailbox;
        let Some(proc) = self.im.procs.get_mut(&pid) else {
            return false;
        };
        if let State::Receiving { tags, .. } = &proc.state
            && matches_tags(&self.im.heap, tags, message)
        {
            self.wake(pid, message);
            return true;
        }
        if proc.mailbox.len() >= limit {
            return false;
        }
        proc.mailbox.push_back(message);
        true
    }

    /// Takes the first waiting message that matches `tags`.
    pub(crate) fn take_message(&mut self, pid: Pid, tags: &[Value]) -> Option<Value> {
        let proc = self.im.procs.get_mut(&pid)?;
        let index = proc.mailbox.iter().position(|m| matches_tags(&self.im.heap, tags, *m))?;
        proc.mailbox.remove(index)
    }

    fn wake(&mut self, pid: Pid, value: Value) {
        if let Some(proc) = self.im.procs.get_mut(&pid) {
            if let Some(fiber) = proc.fiber.as_mut() {
                fiber.stack.push(value);
            }
            proc.state = State::Runnable;
            self.im.queue.push_back(pid);
        }
    }

    /// Completes a call that returned [`Outcome::Park`]: the call returns
    /// the value, or raises the error.
    pub fn unpark(&mut self, pid: Pid, result: std::result::Result<Value, String>) {
        let Some(proc) = self.im.procs.get_mut(&pid) else {
            return;
        };
        if !matches!(proc.state, State::Parked) {
            return;
        }
        match result {
            Ok(value) => self.wake(pid, value),
            Err(message) => {
                proc.pending_error = Some(message);
                self.wake(pid, Value::Nil);
            }
        }
    }

    /// Stops a process. Its monitors are told it was killed.
    pub fn kill(&mut self, pid: Pid) {
        if self.im.procs.contains_key(&pid) {
            let reason = Value::Key(self.sp.killed);
            self.reap(pid, None, reason);
        }
    }

    /// Stops every process.
    pub fn kill_all(&mut self) {
        self.im.procs.clear();
        self.im.queue.clear();
    }

    pub(crate) fn monitor(&mut self, watcher: Pid, target: Pid) {
        match self.im.procs.get_mut(&target) {
            Some(proc) => proc.monitors.push(watcher),
            None => {
                let reason = Value::Key(self.sp.noproc);
                self.notify_down(watcher, target, reason);
            }
        }
    }

    fn notify_down(&mut self, watcher: Pid, pid: Pid, reason: Value) {
        let message = vec![Value::Key(self.sp.down), Value::Int(pid as i64), reason];
        if let Ok(message) = self.im.heap.vector(message) {
            self.send(watcher, message);
        }
    }

    fn reap(&mut self, pid: Pid, error: Option<String>, reason: Value) {
        let Some(proc) = self.im.procs.remove(&pid) else {
            return;
        };
        for watcher in proc.monitors {
            self.notify_down(watcher, pid, reason);
        }
        self.exits.push(Exit { pid, error });
    }

    /// Processes that ended since the last call.
    pub fn take_exits(&mut self) -> Vec<Exit> {
        std::mem::take(&mut self.exits)
    }

    pub fn now(&self) -> u64 {
        self.im.now
    }

    /// Advances the clock and wakes whatever was waiting for it.
    pub fn set_time(&mut self, now: u64) {
        self.im.now = now;
        let mut due = Vec::new();
        for (pid, proc) in &self.im.procs {
            match proc.state {
                State::Sleeping { until, value } if until <= now => due.push((*pid, value)),
                State::Receiving { deadline: Some(deadline), .. } if deadline <= now => due.push((*pid, Value::Nil)),
                _ => {}
            }
        }
        for (pid, value) in due {
            self.wake(pid, value);
        }
    }

    /// Runs processes until they are all waiting or `budget` instructions
    /// have been spent.
    pub fn run(&mut self, host: &mut dyn Host, budget: u64) -> Status {
        let mut remaining = budget as i64 - self.im.debt;
        self.im.debt = 0;
        while remaining > 0 {
            let Some(pid) = self.im.queue.pop_front() else {
                return Status::Idle;
            };
            let Some(proc) = self.im.procs.get_mut(&pid) else {
                continue;
            };
            if !matches!(proc.state, State::Runnable) {
                continue;
            }
            let Some(mut fiber) = proc.fiber.take() else {
                continue;
            };
            let pending = proc.pending_error.take();
            let slice = remaining.min(SLICE);
            self.fuel = slice;
            let result = match pending {
                // The value pushed when the process was woken stands in for
                // the failed call's result; replace it by raising.
                Some(message) => {
                    fiber.stack.pop();
                    match self.unwind(&mut fiber, Error::Msg(message)) {
                        Ok(()) => self.exec(&mut fiber, host, pid, false),
                        Err(error) => Err(error),
                    }
                }
                None => self.exec(&mut fiber, host, pid, false),
            };
            remaining -= slice - self.fuel;
            match result {
                Ok(Pause::OutOfFuel | Pause::Yielded) => {
                    if let Some(proc) = self.im.procs.get_mut(&pid) {
                        proc.fiber = Some(fiber);
                        self.im.queue.push_back(pid);
                    }
                }
                Ok(Pause::Blocked) => {
                    if let Some(proc) = self.im.procs.get_mut(&pid) {
                        proc.fiber = Some(fiber);
                    }
                }
                Ok(Pause::Finished(_)) => {
                    let reason = Value::Key(self.sp.normal);
                    self.reap(pid, None, reason);
                }
                Err(Error::OutOfMemory) => return Status::OutOfMemory,
                Err(error) => {
                    let mut text = self.describe(&error);
                    self.trace(&fiber, &mut text);
                    let reason = self.im.heap.string(&text).unwrap_or(Value::Nil);
                    self.reap(pid, Some(text), reason);
                }
            }
        }
        self.im.debt = -remaining;
        if self.im.queue.is_empty() { Status::Idle } else { Status::Busy }
    }

    /// Appends the names of the functions that were being called.
    fn trace(&self, fiber: &Fiber, text: &mut String) {
        for frame in fiber.frames.iter().rev().take(6) {
            if let Object::Proto(proto) = self.im.heap.get(frame.proto)
                && let Some(name) = proto.name
            {
                text.push_str("\n  in ");
                text.push_str(self.im.heap.name(name));
            }
        }
    }

    // ---- snapshots -------------------------------------------------------

    /// The whole machine as bytes: definitions, data and every process,
    /// including ones stopped in the middle of a computation.
    pub fn snapshot(&self) -> Vec<u8> {
        postcard::to_allocvec(&self.im).expect("a machine image always serialises")
    }

    /// Replaces this machine's state with a snapshot. The machine must have
    /// been set up with the same native functions as the one that made it.
    pub fn restore(&mut self, bytes: &[u8]) -> std::result::Result<(), String> {
        let mut image: Image = postcard::from_bytes(bytes).map_err(|e| format!("corrupt snapshot: {e}"))?;
        if image.native_names != self.im.native_names {
            return Err("the snapshot was made by a machine with different built-in functions".into());
        }
        image.heap.rebuild_index();
        self.im = image;
        self.exits.clear();
        Ok(())
    }

    // ---- collection ------------------------------------------------------

    fn collect(&mut self, current: &Fiber) {
        let mut roots: Vec<Value> = Vec::new();
        roots.extend(self.im.globals.iter().flatten());
        roots.extend(self.im.macros.values());
        roots.extend(&self.im.pins);
        let fibers = self.im.procs.values().filter_map(|p| p.fiber.as_ref()).chain(Some(current));
        for fiber in fibers {
            roots.extend(&fiber.stack);
            for frame in &fiber.frames {
                roots.push(Value::Obj(frame.closure));
                roots.push(Value::Obj(frame.proto));
            }
        }
        for proc in self.im.procs.values() {
            roots.extend(&proc.mailbox);
            match &proc.state {
                State::Receiving { tags, .. } => roots.extend(tags),
                State::Sleeping { value, .. } => roots.push(*value),
                State::Runnable | State::Parked => {}
            }
        }
        self.im.heap.collect(roots);
    }

    // ---- the interpreter -------------------------------------------------

    /// Runs a fiber until it finishes, waits, or runs out of fuel. Errors
    /// are delivered to the nearest `try`; one that nothing catches is
    /// returned.
    fn exec(&mut self, fiber: &mut Fiber, host: &mut dyn Host, pid: Pid, sync: bool) -> Result<Pause> {
        loop {
            match self.steps(fiber, host, pid, sync) {
                Ok(pause) => return Ok(pause),
                Err(error) => self.unwind(fiber, error)?,
            }
        }
    }

    /// Transfers control to the innermost handler, or gives the error back.
    fn unwind(&mut self, fiber: &mut Fiber, error: Error) -> Result<()> {
        if matches!(error, Error::OutOfMemory) {
            return Err(error);
        }
        let Some(handler) = fiber.handlers.pop() else {
            return Err(error);
        };
        let value = match &error {
            Error::Thrown(value) => *value,
            other => self.im.heap.string(&self.describe(other))?,
        };
        fiber.frames.truncate(handler.frame as usize + 1);
        fiber.stack.truncate(handler.height as usize);
        fiber.stack.push(value);
        fiber.frames.last_mut().expect("a handler belongs to a frame").pc = handler.pc;
        Ok(())
    }

    fn steps(&mut self, fiber: &mut Fiber, host: &mut dyn Host, pid: Pid, sync: bool) -> Result<Pause> {
        if let Some(argc) = fiber.start.take()
            && let Some(pause) = self.call(fiber, host, pid, sync, argc as usize, false)?
        {
            return Ok(pause);
        }
        loop {
            let Some(frame) = fiber.frames.last_mut() else {
                return Ok(Pause::Finished(fiber.stack.pop().unwrap_or(Value::Nil)));
            };
            if self.fuel <= 0 {
                return Ok(Pause::OutOfFuel);
            }
            self.fuel -= 1;
            let Object::Proto(proto) = self.im.heap.get(frame.proto) else {
                unreachable!("a frame's code is always a Proto");
            };
            let op = proto.code[frame.pc as usize];
            frame.pc += 1;
            let base = frame.base as usize;
            match op {
                Op::Const(index) => fiber.stack.push(proto.consts[index as usize]),
                Op::Nil => fiber.stack.push(Value::Nil),
                Op::Pop => {
                    fiber.stack.pop();
                }
                Op::GetLocal(slot) => {
                    let value = fiber.stack[base + slot as usize];
                    fiber.stack.push(value);
                }
                Op::SetLocal(slot) => {
                    let value = pop(&mut fiber.stack);
                    fiber.stack[base + slot as usize] = value;
                }
                Op::GetUpval(index) => {
                    let Object::Closure { upvalues, .. } = self.im.heap.get(frame.closure) else {
                        unreachable!("a frame's callee is always a closure");
                    };
                    fiber.stack.push(upvalues[index as usize]);
                }
                Op::MakeBox => {
                    let value = pop(&mut fiber.stack);
                    let cell = self.im.heap.alloc(Object::Cell(value))?;
                    fiber.stack.push(Value::Obj(cell));
                }
                Op::Unbox => {
                    let cell = pop(&mut fiber.stack);
                    fiber.stack.push(self.cell(cell));
                }
                Op::SetBoxLocal(slot) => {
                    let value = pop(&mut fiber.stack);
                    let cell = fiber.stack[base + slot as usize];
                    self.set_cell(cell, value);
                }
                Op::SetBoxUpval(index) => {
                    let value = pop(&mut fiber.stack);
                    let Object::Closure { upvalues, .. } = self.im.heap.get(frame.closure) else {
                        unreachable!("a frame's callee is always a closure");
                    };
                    let cell = upvalues[index as usize];
                    self.set_cell(cell, value);
                }
                Op::GetGlobal(symbol) => match self.global_by_symbol(symbol) {
                    Some(value) => fiber.stack.push(value),
                    None => bail!("undefined: {}", self.im.heap.name(symbol)),
                },
                Op::SetGlobal(symbol) => {
                    let value = pop(&mut fiber.stack);
                    self.set_global_by_symbol(symbol, value);
                }
                Op::Jump(target) => {
                    // A backward jump closes a loop: a good place to collect.
                    if target < frame.pc {
                        frame.pc = target;
                        self.safepoint(fiber)?;
                    } else {
                        frame.pc = target;
                    }
                }
                Op::JumpIfFalse(target) => {
                    if !pop(&mut fiber.stack).truthy() {
                        frame.pc = target;
                    }
                }
                Op::JumpIfFalseKeep(target) => {
                    if fiber.stack.last().copied().unwrap_or_default().truthy() {
                        fiber.stack.pop();
                    } else {
                        frame.pc = target;
                    }
                }
                Op::JumpIfTrueKeep(target) => {
                    if fiber.stack.last().copied().unwrap_or_default().truthy() {
                        frame.pc = target;
                    } else {
                        fiber.stack.pop();
                    }
                }
                Op::Call(argc) => {
                    self.safepoint(fiber)?;
                    if let Some(pause) = self.call(fiber, host, pid, sync, argc as usize, false)? {
                        return Ok(pause);
                    }
                }
                Op::TailCall(argc) => {
                    self.safepoint(fiber)?;
                    if let Some(pause) = self.call(fiber, host, pid, sync, argc as usize, true)? {
                        return Ok(pause);
                    }
                }
                Op::Return => {
                    let value = pop(&mut fiber.stack);
                    fiber.stack.truncate(base);
                    fiber.frames.pop();
                    fiber.stack.push(value);
                }
                Op::Closure(index) => {
                    let Value::Obj(child) = proto.consts[index as usize] else {
                        unreachable!("a closure constant is always code");
                    };
                    let Object::Proto(child_proto) = self.im.heap.get(child) else {
                        unreachable!("a closure constant is always code");
                    };
                    let mut upvalues = Vec::with_capacity(child_proto.captures.len());
                    for capture in &child_proto.captures {
                        upvalues.push(match *capture {
                            Capture::Local(slot) => fiber.stack[base + slot as usize],
                            Capture::Upval(index) => {
                                let Object::Closure { upvalues, .. } = self.im.heap.get(frame.closure) else {
                                    unreachable!("a frame's callee is always a closure");
                                };
                                upvalues[index as usize]
                            }
                        });
                    }
                    let closure = self.im.heap.alloc(Object::Closure { proto: child, upvalues: upvalues.into() })?;
                    fiber.stack.push(Value::Obj(closure));
                }
                Op::MakeVector(count) => {
                    let at = fiber.stack.len() - count as usize;
                    let items = fiber.stack.split_off(at);
                    let vector = self.im.heap.vector(items)?;
                    fiber.stack.push(vector);
                }
                Op::MakeTable(pairs) => {
                    let at = fiber.stack.len() - 2 * pairs as usize;
                    let items = fiber.stack.split_off(at);
                    let table = self.im.heap.table(Table::new())?;
                    for pair in items.chunks(2) {
                        self.im.heap.table_put(table, pair[0], pair[1]);
                    }
                    fiber.stack.push(table);
                }
                Op::PushHandler(target) => {
                    let handler =
                        Handler { frame: fiber.frames.len() as u32 - 1, height: fiber.stack.len() as u32, pc: target };
                    fiber.handlers.push(handler);
                }
                Op::PopHandler => {
                    fiber.handlers.pop();
                }
            }
        }
    }

    fn safepoint(&mut self, fiber: &Fiber) -> Result<()> {
        if self.im.heap.needs_gc() && self.inhibit_gc == 0 {
            self.collect(fiber);
            if self.im.heap.over_limit() {
                return Err(Error::OutOfMemory);
            }
        }
        Ok(())
    }

    fn cell(&self, cell: Value) -> Value {
        match cell {
            Value::Obj(r) => match self.im.heap.get(r) {
                Object::Cell(value) => *value,
                _ => unreachable!("boxed variables always hold a cell"),
            },
            _ => unreachable!("boxed variables always hold a cell"),
        }
    }

    fn set_cell(&mut self, cell: Value, value: Value) {
        if let Value::Obj(r) = cell
            && let Object::Cell(slot) = self.im.heap.get_mut(r)
        {
            *slot = value;
        }
    }

    /// Calls the function below the top `argc` values of the stack. For a
    /// closure this pushes a frame (or reuses the current one for a tail
    /// call); a native function runs at once. Returns a pause if the fiber
    /// has to stop.
    fn call(
        &mut self,
        fiber: &mut Fiber,
        host: &mut dyn Host,
        pid: Pid,
        sync: bool,
        mut argc: usize,
        tail: bool,
    ) -> Result<Option<Pause>> {
        loop {
            let at = fiber.stack.len() - argc - 1;
            match fiber.stack[at] {
                Value::Native(index) => {
                    let def = &self.natives[index as usize];
                    if argc < def.min as usize || def.max.is_some_and(|max| argc > max as usize) {
                        bail!("{}: wrong number of arguments ({argc})", def.name);
                    }
                    let kind = def.kind;
                    let outcome = {
                        let args = &fiber.stack[at + 1..];
                        match kind {
                            NativeKind::Core(function) => function(&mut Cx { vm: self, host, pid }, args),
                            NativeKind::Host(id) => host.call(self, pid, id, args),
                        }
                    };
                    let outcome = match outcome {
                        Ok(outcome) => outcome,
                        Err(Error::Msg(text)) => bail!("{}: {text}", self.natives[index as usize].name),
                        Err(other) => return Err(other),
                    };
                    fiber.stack.truncate(at);
                    let state = match outcome {
                        Outcome::Value(value) => {
                            fiber.stack.push(value);
                            return Ok(None);
                        }
                        Outcome::Call(function, args) => {
                            if args.len() > 255 {
                                bail!("too many arguments");
                            }
                            argc = args.len();
                            fiber.stack.push(function);
                            fiber.stack.extend(args);
                            continue;
                        }
                        Outcome::Yield(value) => {
                            fiber.stack.push(value);
                            return Ok(Some(Pause::Yielded));
                        }
                        Outcome::Exit => {
                            fiber.frames.clear();
                            fiber.stack.clear();
                            return Ok(Some(Pause::Finished(Value::Nil)));
                        }
                        Outcome::Receive { tags, timeout } => {
                            State::Receiving { tags, deadline: timeout.map(|t| self.im.now + t) }
                        }
                        Outcome::Sleep(ticks, value) => State::Sleeping { until: self.im.now + ticks, value },
                        Outcome::Park => State::Parked,
                    };
                    if sync {
                        bail!("cannot wait here");
                    }
                    match self.im.procs.get_mut(&pid) {
                        Some(proc) => proc.state = state,
                        // The process stopped itself.
                        None => return Ok(Some(Pause::Finished(Value::Nil))),
                    }
                    return Ok(Some(Pause::Blocked));
                }
                Value::Obj(closure) => {
                    let Object::Closure { proto, .. } = self.im.heap.get(closure) else {
                        bail!("not a function: {}", self.repr(fiber.stack[at]));
                    };
                    let proto_ref = *proto;
                    let Object::Proto(proto) = self.im.heap.get(proto_ref) else {
                        unreachable!("a closure's code is always a Proto");
                    };
                    let (arity, variadic, nlocals) = (proto.arity as usize, proto.variadic, proto.nlocals as usize);
                    if argc < arity || (!variadic && argc > arity) {
                        let name = proto.name.map(|n| self.im.heap.name(n)).unwrap_or("fn");
                        let plural = if arity == 1 { "" } else { "s" };
                        let least = if variadic { "at least " } else { "" };
                        bail!("{name}: expected {least}{arity} argument{plural}, got {argc}");
                    }
                    if variadic {
                        let rest = fiber.stack.split_off(at + 1 + arity);
                        let list = self.im.heap.list(&rest)?;
                        fiber.stack.push(list);
                    }
                    let base = match fiber.frames.last_mut() {
                        Some(frame) if tail => {
                            let base = frame.base as usize;
                            fiber.stack.drain(base..at);
                            *frame = Frame { closure, proto: proto_ref, pc: 0, base: base as u32 };
                            base
                        }
                        _ => {
                            if fiber.frames.len() >= self.im.limits.frames || fiber.stack.len() >= MAX_STACK {
                                bail!("stack overflow");
                            }
                            fiber.frames.push(Frame { closure, proto: proto_ref, pc: 0, base: at as u32 });
                            at
                        }
                    };
                    fiber.stack.resize(base + nlocals, Value::Nil);
                    return Ok(None);
                }
                // A keyword looks itself up: (:name table) or (:name table default).
                Value::Key(_) if argc == 1 || argc == 2 => {
                    let key = fiber.stack[at];
                    let found = match self.im.heap.as_table(fiber.stack[at + 1]) {
                        Some(table) => self.im.heap.table_get(table, key),
                        None => None,
                    };
                    let value = found.unwrap_or(if argc == 2 { fiber.stack[at + 2] } else { Value::Nil });
                    fiber.stack.truncate(at);
                    fiber.stack.push(value);
                    return Ok(None);
                }
                other => bail!("not a function: {}", self.repr(other)),
            }
        }
    }
}

fn pop(stack: &mut Vec<Value>) -> Value {
    stack.pop().expect("the compiler keeps the stack balanced")
}

/// The tag of a message is its first element if it is a vector or list, and
/// the message itself otherwise.
fn matches_tags(heap: &Heap, tags: &[Value], message: Value) -> bool {
    if tags.is_empty() {
        return true;
    }
    let tag = match heap.as_vector(message) {
        Some(items) => items.first().copied().unwrap_or(Value::Nil),
        None => heap.as_pair(message).map(|(head, _)| head).unwrap_or(message),
    };
    tags.contains(&tag)
}
