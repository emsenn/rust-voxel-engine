//! The simulation, hosted in a dedicated Web Worker.
//!
//! This crate is glue: it builds the actor system, connects it to the page
//! through `postMessage`, to the world's store and to a pool of terrain
//! workers, and drives it from a timer. All behaviour lives in `rve-sim`.
//!
//! Mods run in the same metered interpreter here as on a server
//! (`rve-mod-wasmi`), not on the browser's own WebAssembly engine. That
//! costs speed, and buys two things the browser's engine cannot give: a mod
//! that loops forever is stopped instead of freezing the worker, and a mod
//! behaves identically wherever the simulation runs.

use js_sys::{Array, Uint8Array};
use rve_actor::{Addr, System};
use rve_mod_wasmi::{Limits, WasmiRuntime};
use rve_protocol::{
    client::{ClientToSim, SimToClient},
    decode, encode,
};
use rve_sim::{Sim, SimConfig, SimMsg, TICK_MILLIS};
use wasm_bindgen::prelude::*;
use web_sys::{DedicatedWorkerGlobalScope, MessageEvent};

mod pool;
mod store;

use store::JsStore;

/// The page is the only client of an in-browser simulation.
const LOCAL_CLIENT: u32 = 1;
/// How long the actors may run before control returns to the worker's event
/// loop, so that incoming messages are picked up promptly.
const SLICE_MILLIS: f64 = 10.0;
const PUMP_INTERVAL_MILLIS: i32 = 2;
/// More terrain workers than this only compete with each other for the
/// simulation's attention.
const MAX_WORKERS: usize = 8;
/// The interpreter itself runs as WebAssembly here, so a handler gets a
/// smaller budget than natively to bound how long a runaway mod can hold up
/// a tick. Ordinary handlers use a small fraction of it.
const MOD_LIMITS: Limits = Limits { fuel_per_event: 20_000_000, memory_bytes: 64 << 20 };

/// Starts the simulation. Called once by the worker script. `store` is
/// where the world is kept between visits, if anywhere. `workers` is how
/// many terrain workers to start; with none, or where they cannot be
/// started, the simulation generates and meshes terrain between its ticks.
#[wasm_bindgen]
pub fn start(seed: u32, store: Option<JsStore>, workers: usize) -> Result<(), JsValue> {
    console_error_panic_hook::set_once();
    let scope: DedicatedWorkerGlobalScope = js_sys::global().unchecked_into();
    let performance = scope.performance().ok_or("no performance clock")?;

    let mut system = System::new();
    let clock = performance.clone();
    let config = SimConfig { seed, ..SimConfig::default() };
    let runtime = WasmiRuntime::new(MOD_LIMITS);
    let sim = system.spawn_with(|me: Addr<SimMsg>| {
        let mut sim = Sim::new(config, Box::new(runtime)).with_clock(move || clock.now());
        let workers = workers.min(MAX_WORKERS);
        if workers > 0 {
            match pool::address(workers, me.contramap(SimMsg::Done)) {
                Some(jobs) => sim = sim.with_jobs(jobs, workers),
                None => web_sys::console::warn_1(&"no terrain workers: terrain is made between ticks".into()),
            }
        }
        match store {
            Some(store) => sim.with_store(store::address(store, me.contramap(SimMsg::Store))),
            None => sim,
        }
    });

    // Simulation → page. The address looks like any other to the simulation;
    // behind it, messages are encoded and their buffer is transferred, not
    // copied, to the main thread.
    let page = scope.clone();
    let client = Addr::from_fn(move |msg: SimToClient| {
        let buffer = Uint8Array::from(encode(&msg).as_slice()).buffer();
        if let Err(error) = page.post_message_with_transfer(&buffer, &Array::of1(&buffer)) {
            web_sys::console::error_2(&"could not post to the page".into(), &error);
        }
    });
    sim.send(SimMsg::Connect { client: LOCAL_CLIENT, addr: client });

    // Page → simulation.
    let inbound = sim.clone();
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        // Text is the page talking to this host rather than a client
        // talking to the simulation.
        if let Some(command) = event.data().as_string() {
            if command == "save" {
                inbound.send(SimMsg::Save);
            }
            return;
        }
        match decode::<ClientToSim>(&Uint8Array::new(&event.data()).to_vec()) {
            Ok(msg) => inbound.send(SimMsg::FromClient { client: LOCAL_CLIENT, msg }),
            Err(error) => web_sys::console::warn_1(&format!("ignored a message from the page: {error}").into()),
        }
    });
    scope.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    on_message.forget();

    // The driver: send a tick when one is due, then run the actors for a
    // bounded slice.
    let tick = f64::from(TICK_MILLIS);
    let mut next_tick = performance.now();
    let pump = Closure::<dyn FnMut()>::new(move || {
        let now = performance.now();
        if now >= next_tick {
            sim.send(SimMsg::Tick);
            next_tick += tick;
            // After a long stall (a background tab, a debugger), skip the
            // missed ticks instead of replaying them in a burst.
            if next_tick < now - 5.0 * tick {
                next_tick = now + tick;
            }
        }
        let deadline = now + SLICE_MILLIS;
        system.pump_while(|| performance.now() < deadline);
    });
    scope
        .set_interval_with_callback_and_timeout_and_arguments_0(pump.as_ref().unchecked_ref(), PUMP_INTERVAL_MILLIS)?;
    pump.forget();
    Ok(())
}
