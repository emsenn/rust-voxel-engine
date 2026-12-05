//! The machine's system calls: what Lisp programs can ask of the hardware.
//!
//! Every function here is registered as a global when a machine boots. They
//! are the *only* way a program reaches anything outside its own heap.

use rve_lisp::{Error, Host, Outcome, Pid, Result, Table, Value, Vm, bail};

use crate::datum::{from_datum, to_datum};
use crate::fs::FileSystem;
use crate::term::{COLORS, Terminal};
use crate::{Bus, Kernel, Reply, Request};

macro_rules! calls {
    ($($id:ident = $name:literal, $min:literal, $max:expr;)*) => {
        #[derive(Clone, Copy)]
        enum Call { $($id),* }
        const CALLS: &[(Call, &str, u8, Option<u8>)] = &[$((Call::$id, $name, $min, $max)),*];
    };
}

calls! {
    TermWrite = "term/write", 0, None;
    TermClear = "term/clear", 0, Some(0);
    TermClearLine = "term/clear-line", 0, Some(0);
    TermMove = "term/move", 2, Some(2);
    TermPos = "term/pos", 0, Some(0);
    TermSize = "term/size", 0, Some(0);
    TermColor = "term/color", 0, Some(2);
    TermCursor = "term/cursor", 1, Some(1);
    TermScroll = "term/scroll", 1, Some(1);
    FsRead = "fs/read", 1, Some(1);
    FsWrite = "fs/write", 2, Some(2);
    FsList = "fs/list", 1, Some(1);
    FsExists = "fs/exists?", 1, Some(1);
    FsIsDir = "fs/dir?", 1, Some(1);
    FsDelete = "fs/delete", 1, Some(1);
    FsMkdir = "fs/mkdir", 1, Some(1);
    FsFree = "fs/free", 0, Some(0);
    FsNormalize = "fs/normalize", 1, Some(1);
    Subscribe = "subscribe", 1, Some(1);
    Unsubscribe = "unsubscribe", 1, Some(1);
    SetFocus = "focus!", 1, Some(1);
    Focus = "focus", 0, Some(0);
    TrapInterrupt = "trap-interrupt!", 1, Some(1);
    Devices = "devices", 0, Some(0);
    DeviceInvoke = "device/call", 2, None;
    DeviceDoc = "device/doc", 1, Some(1);
    MachineId = "machine/id", 0, Some(0);
    MachineLabel = "machine/label", 0, Some(1);
    MachineUptime = "machine/uptime", 0, Some(0);
    MachineSafeMode = "machine/safe-mode?", 0, Some(0);
    MachineReboot = "machine/reboot", 0, Some(0);
    MachineShutdown = "machine/shutdown", 0, Some(0);
}

pub(crate) fn install(vm: &mut Vm) {
    for (id, (_, name, min, max)) in CALLS.iter().enumerate() {
        vm.define_host(name, *min, *max, id as u32);
    }
}

/// The hardware a running machine can reach, borrowed for one tick.
pub(crate) struct Sys<'a> {
    pub term: &'a mut Terminal,
    pub fs: &'a mut FileSystem,
    pub kernel: &'a mut Kernel,
    pub bus: &'a mut dyn Bus,
}

fn text(vm: &Vm, value: Value) -> Result<String> {
    match vm.heap().as_str(value) {
        Some(s) => Ok(s.to_string()),
        None => bail!("expected a string, got {}", vm.heap().type_name(value)),
    }
}

fn integer(vm: &Vm, value: Value) -> Result<i64> {
    match value {
        Value::Int(n) => Ok(n),
        Value::Float(f) => Ok(f as i64),
        other => bail!("expected a number, got {}", vm.heap().type_name(other)),
    }
}

/// A name given as a keyword, symbol or string.
fn word(vm: &Vm, value: Value) -> Result<String> {
    match value {
        Value::Key(s) | Value::Sym(s) => Ok(vm.heap().name(s).to_string()),
        other => text(vm, other),
    }
}

fn color(vm: &Vm, value: Value) -> Result<Option<u8>> {
    match value {
        Value::Nil => Ok(None),
        Value::Int(n) if (0..16).contains(&n) => Ok(Some(n as u8)),
        Value::Key(s) => match COLORS.iter().position(|name| *name == vm.heap().name(s)) {
            Some(index) => Ok(Some(index as u8)),
            None => bail!("unknown colour :{}", vm.heap().name(s)),
        },
        other => bail!("expected a colour, got {}", vm.repr(other)),
    }
}

fn pair(vm: &mut Vm, a: i64, b: i64) -> Result<Outcome> {
    Ok(Outcome::Value(vm.heap_mut().vector(vec![Value::Int(a), Value::Int(b)])?))
}

fn done(value: Value) -> Result<Outcome> {
    Ok(Outcome::Value(value))
}

fn fs<T>(result: std::result::Result<T, String>) -> Result<T> {
    result.map_err(Error::Msg)
}

impl Host for Sys<'_> {
    fn call(&mut self, vm: &mut Vm, pid: Pid, id: u32, args: &[Value]) -> Result<Outcome> {
        match CALLS[id as usize].0 {
            Call::TermWrite => {
                let mut out = String::new();
                for arg in args {
                    if !arg.is_nil() {
                        out.push_str(&vm.display(*arg));
                    }
                }
                vm.charge(out.len() / 4);
                self.term.write(&out);
                done(Value::Nil)
            }
            Call::TermClear => {
                self.term.clear();
                done(Value::Nil)
            }
            Call::TermClearLine => {
                self.term.clear_line();
                done(Value::Nil)
            }
            Call::TermMove => {
                self.term.move_to(integer(vm, args[0])?, integer(vm, args[1])?);
                done(Value::Nil)
            }
            Call::TermPos => {
                let (x, y) = self.term.cursor();
                pair(vm, x as i64, y as i64)
            }
            Call::TermSize => {
                let (width, height) = self.term.size();
                pair(vm, width as i64, height as i64)
            }
            Call::TermColor => {
                // With no arguments: the current [foreground background].
                let Some(fg) = args.first() else {
                    return pair(vm, self.term.fg as i64, self.term.bg as i64);
                };
                if let Some(fg) = color(vm, *fg)? {
                    self.term.fg = fg;
                }
                if let Some(bg) = args.get(1).map(|bg| color(vm, *bg)).transpose()?.flatten() {
                    self.term.bg = bg;
                }
                done(Value::Nil)
            }
            Call::TermCursor => {
                self.term.cursor_visible = args[0].truthy();
                self.term.touch();
                done(Value::Nil)
            }
            Call::TermScroll => {
                self.term.scroll(integer(vm, args[0])?.clamp(0, u16::MAX as i64) as u16);
                done(Value::Nil)
            }
            Call::FsRead => {
                let path = text(vm, args[0])?;
                match fs(self.fs.read(&path))? {
                    Some(content) => {
                        vm.charge(content.len() / 8);
                        done(vm.heap_mut().string(content)?)
                    }
                    None => done(Value::Nil),
                }
            }
            Call::FsWrite => {
                let (path, content) = (text(vm, args[0])?, vm.display(args[1]));
                vm.charge(content.len() / 8);
                fs(self.fs.write(&path, &content))?;
                done(Value::Nil)
            }
            Call::FsList => {
                let names = fs(self.fs.list(&text(vm, args[0])?))?;
                vm.charge(names.len() * 2);
                let mut values = Vec::with_capacity(names.len());
                for name in names {
                    values.push(vm.heap_mut().string(&name)?);
                }
                done(vm.heap_mut().vector(values)?)
            }
            Call::FsExists => done(Value::Bool(fs(self.fs.exists(&text(vm, args[0])?))?)),
            Call::FsIsDir => done(Value::Bool(fs(self.fs.is_dir(&text(vm, args[0])?))?)),
            Call::FsDelete => done(Value::Bool(fs(self.fs.delete(&text(vm, args[0])?))?)),
            Call::FsMkdir => {
                fs(self.fs.mkdir(&text(vm, args[0])?))?;
                done(Value::Nil)
            }
            Call::FsFree => done(Value::Int(self.fs.free() as i64)),
            Call::FsNormalize => {
                let path = fs(crate::fs::normalize(&text(vm, args[0])?))?;
                done(vm.heap_mut().string(&path)?)
            }
            Call::Subscribe => {
                let kind = word(vm, args[0])?;
                if !self.kernel.subscriptions.iter().any(|(p, k)| *p == pid && *k == kind) {
                    self.kernel.subscriptions.push((pid, kind));
                }
                done(Value::Nil)
            }
            Call::Unsubscribe => {
                let kind = word(vm, args[0])?;
                self.kernel.subscriptions.retain(|(p, k)| !(*p == pid && *k == kind));
                done(Value::Nil)
            }
            Call::SetFocus => {
                let target = integer(vm, args[0])?;
                if !vm.is_alive(target as Pid) {
                    bail!("no such process: {target}");
                }
                self.kernel.focus = Some(target as Pid);
                self.kernel.trap_interrupt = false;
                done(Value::Nil)
            }
            Call::Focus => done(self.kernel.focus.map(|pid| Value::Int(pid as i64)).unwrap_or(Value::Nil)),
            Call::TrapInterrupt => {
                if self.kernel.focus != Some(pid) {
                    bail!("only the process with the keyboard may do this");
                }
                self.kernel.trap_interrupt = args[0].truthy();
                done(Value::Nil)
            }
            Call::Devices => {
                let table = vm.heap_mut().table(Table::new())?;
                for device in self.bus.devices() {
                    let (name, kind) = (vm.heap_mut().string(&device.name)?, vm.heap_mut().string(&device.kind)?);
                    vm.heap_mut().table_put(table, name, kind);
                }
                done(table)
            }
            Call::DeviceInvoke => {
                let (device, method) = (word(vm, args[0])?, word(vm, args[1])?);
                let mut data = Vec::with_capacity(args.len() - 2);
                for arg in &args[2..] {
                    data.push(to_datum(vm, *arg).map_err(Error::Msg)?);
                }
                match self.bus.call(&device, &method, data) {
                    Reply::Now(Ok(datum)) => done(from_datum(vm, &datum)?),
                    Reply::Now(Err(message)) => Err(Error::Msg(message)),
                    Reply::After(ticks, datum) => {
                        let value = from_datum(vm, &datum)?;
                        Ok(if ticks == 0 { Outcome::Value(value) } else { Outcome::Sleep(ticks as u64, value) })
                    }
                    Reply::Later(call) => {
                        self.kernel.pending.insert(call, pid);
                        Ok(Outcome::Park)
                    }
                }
            }
            Call::DeviceDoc => match self.bus.describe(&word(vm, args[0])?) {
                None => done(Value::Nil),
                Some(doc) => {
                    let mut methods = Vec::with_capacity(doc.methods.len());
                    for (name, help) in &doc.methods {
                        let entry = vec![vm.heap_mut().string(name)?, vm.heap_mut().string(help)?];
                        methods.push(vm.heap_mut().vector(entry)?);
                    }
                    let table = vm.heap_mut().table(Table::new())?;
                    let entries = [
                        ("kind", vm.heap_mut().string(&doc.kind)?),
                        ("summary", vm.heap_mut().string(&doc.summary)?),
                        ("methods", vm.heap_mut().vector(methods)?),
                    ];
                    for (key, value) in entries {
                        let key = vm.keyword(key);
                        vm.heap_mut().table_put(table, key, value);
                    }
                    done(table)
                }
            },
            Call::MachineId => done(Value::Int(self.kernel.id as i64)),
            Call::MachineLabel => {
                if let Some(label) = args.first() {
                    let mut label = vm.display(*label);
                    label.truncate(label.char_indices().nth(32).map(|(at, _)| at).unwrap_or(label.len()));
                    self.kernel.label = label;
                }
                done(vm.heap_mut().string(&self.kernel.label)?)
            }
            Call::MachineUptime => done(Value::Int((vm.now() - self.kernel.booted_at) as i64)),
            Call::MachineSafeMode => done(Value::Bool(self.kernel.safe_mode)),
            Call::MachineReboot => {
                self.kernel.request = Some(Request::Reboot);
                Ok(Outcome::Exit)
            }
            Call::MachineShutdown => {
                self.kernel.request = Some(Request::Shutdown);
                Ok(Outcome::Exit)
            }
        }
    }
}
