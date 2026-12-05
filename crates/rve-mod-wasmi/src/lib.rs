//! The mod runtime: executes mods in the `wasmi` interpreter.
//!
//! This is the one runtime the engine ships. The simulation uses it in the
//! browser worker, in tests, and (in time) on a dedicated server, so a mod
//! runs the same way everywhere.
//!
//! An interpreter can meter execution, which a browser's own WebAssembly
//! engine cannot do from the thread that is running it. Every event handler
//! gets a budget of fuel and the instance a bound on its memory; a handler
//! that exceeds either is stopped and reported as a crash, and the mod host
//! takes it from there.

use rve_protocol::modabi::IMPORT_MODULE;
use rve_sim::{HostSlot, ModError, ModHostApi, ModInstance, ModRuntime};
use wasmi::{
    Caller, Config, Engine, Extern, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc,
};

/// Limits applied to every mod.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Interpreter fuel per event handler; roughly, instructions executed.
    pub fuel_per_event: u64,
    /// Largest linear memory a mod may grow to, in bytes.
    pub memory_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { fuel_per_event: 50_000_000, memory_bytes: 64 << 20 }
    }
}

pub struct WasmiRuntime {
    engine: Engine,
    limits: Limits,
}

impl Default for WasmiRuntime {
    fn default() -> Self {
        Self::new(Limits::default())
    }
}

impl WasmiRuntime {
    pub fn new(limits: Limits) -> Self {
        let mut config = Config::default();
        config.consume_fuel(true);
        Self { engine: Engine::new(&config), limits }
    }
}

struct State {
    host: HostSlot,
    /// Reply of the last `call`, waiting to be collected with `reply`.
    reply: Vec<u8>,
    limits: StoreLimits,
}

fn fail(error: impl std::fmt::Display) -> ModError {
    ModError(error.to_string())
}

fn memory(caller: &Caller<'_, State>) -> Result<Memory, wasmi::Error> {
    match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => Ok(memory),
        _ => Err(wasmi::Error::new("the mod does not export its memory")),
    }
}

fn read(caller: &Caller<'_, State>, ptr: u32, len: u32) -> Result<Vec<u8>, wasmi::Error> {
    let data = memory(caller)?.data(caller);
    let range = ptr as usize..(ptr as usize).saturating_add(len as usize);
    data.get(range).map(<[u8]>::to_vec).ok_or_else(|| wasmi::Error::new("pointer outside the mod's memory"))
}

impl ModRuntime for WasmiRuntime {
    fn instantiate(&mut self, wasm: &[u8]) -> Result<Box<dyn ModInstance>, ModError> {
        let module = Module::new(&self.engine, wasm).map_err(fail)?;
        let limits = StoreLimitsBuilder::new().memory_size(self.limits.memory_bytes).build();
        let mut store = Store::new(&self.engine, State { host: HostSlot::new(), reply: Vec::new(), limits });
        store.limiter(|state| &mut state.limits);

        let mut linker = Linker::<State>::new(&self.engine);
        linker
            .func_wrap(IMPORT_MODULE, "send", |caller: Caller<'_, State>, ptr: u32, len: u32| {
                let bytes = read(&caller, ptr, len)?;
                caller.data().host.with(|host| host.send(&bytes));
                Ok::<(), wasmi::Error>(())
            })
            .and_then(|linker| {
                linker.func_wrap(IMPORT_MODULE, "call", |mut caller: Caller<'_, State>, ptr: u32, len: u32| {
                    let bytes = read(&caller, ptr, len)?;
                    let reply = caller.data().host.with(|host| host.call(&bytes)).unwrap_or_default();
                    let len = reply.len() as u32;
                    caller.data_mut().reply = reply;
                    Ok::<u32, wasmi::Error>(len)
                })
            })
            .and_then(|linker| {
                linker.func_wrap(IMPORT_MODULE, "reply", |mut caller: Caller<'_, State>, out: u32| {
                    let reply = std::mem::take(&mut caller.data_mut().reply);
                    memory(&caller)?
                        .write(&mut caller, out as usize, &reply)
                        .map_err(|_| wasmi::Error::new("pointer outside the mod's memory"))
                })
            })
            .map_err(fail)?;

        store.set_fuel(self.limits.fuel_per_event).map_err(fail)?;
        let instance = linker.instantiate_and_start(&mut store, &module).map_err(fail)?;
        let memory = instance.get_memory(&store, "memory").ok_or_else(|| fail("the mod does not export `memory`"))?;
        let alloc = instance.get_typed_func::<u32, u32>(&store, "rve_alloc").map_err(fail)?;
        let receive = instance.get_typed_func::<(u32, u32), ()>(&store, "rve_receive").map_err(fail)?;
        Ok(Box::new(WasmiMod { store, memory, alloc, receive, fuel_per_event: self.limits.fuel_per_event }))
    }
}

struct WasmiMod {
    store: Store<State>,
    memory: Memory,
    alloc: TypedFunc<u32, u32>,
    receive: TypedFunc<(u32, u32), ()>,
    fuel_per_event: u64,
}

impl ModInstance for WasmiMod {
    fn deliver(&mut self, event: &[u8], host: &mut dyn ModHostApi) -> Result<(), ModError> {
        self.store.set_fuel(self.fuel_per_event).map_err(fail)?;
        let slot = self.store.data().host.clone();
        slot.enter(host, || {
            let len = event.len() as u32;
            let ptr = self.alloc.call(&mut self.store, len).map_err(fail)?;
            self.memory.write(&mut self.store, ptr as usize, event).map_err(fail)?;
            self.receive.call(&mut self.store, (ptr, len)).map_err(fail)
        })
    }
}
