//! A worker that generates and meshes terrain, hosted in a Web Worker.
//!
//! The simulation worker starts a few of these and shares its
//! [jobs](rve_voxel::jobs) among them, so that a world appears as fast as
//! the computer has processors and the simulation's ticks are never held
//! up by terrain. This crate is glue: a job arrives as a buffer, the result
//! leaves as a buffer, and the work is `rve-voxel`'s.
//!
//! The module is small, because it contains none of the simulation.

use js_sys::{Array, Uint8Array};
use rve_voxel::jobs::{Job, Worker};
use wasm_bindgen::prelude::*;
use web_sys::{DedicatedWorkerGlobalScope, MessageEvent};

/// Starts answering jobs. Called once by the worker script.
#[wasm_bindgen]
pub fn start() {
    console_error_panic_hook::set_once();
    let scope: DedicatedWorkerGlobalScope = js_sys::global().unchecked_into();
    let mut worker = Worker::new();
    let out = scope.clone();
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        let Some(job) = Job::decode(&Uint8Array::new(&event.data()).to_vec()) else {
            web_sys::console::warn_1(&"ignored something that is not a job".into());
            return;
        };
        if let Some(done) = worker.run(job) {
            let buffer = Uint8Array::from(done.encode().as_slice()).buffer();
            if let Err(error) = out.post_message_with_transfer(&buffer, &Array::of1(&buffer)) {
                web_sys::console::error_2(&"could not post a result".into(), &error);
            }
        }
    });
    scope.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    on_message.forget();
}
