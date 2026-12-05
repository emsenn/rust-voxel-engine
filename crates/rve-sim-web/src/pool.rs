//! A pool of terrain workers.
//!
//! Each is a Web Worker running `rve-jobs-web`. To the simulation the pool
//! is one address that takes jobs.

use std::{cell::RefCell, rc::Rc};

use js_sys::{Array, Uint8Array};
use rve_actor::Addr;
use rve_sim::workers::{Balancer, Done, Job};
use wasm_bindgen::prelude::*;
use web_sys::{ErrorEvent, MessageEvent, Worker, WorkerOptions, WorkerType};

/// The script each worker runs, relative to the simulation worker's own.
const SCRIPT: &str = "./job-worker.js";

/// Starts `count` workers and returns an address that shares jobs among
/// them, sending their results to `reply`. `None` if this browser will not
/// start workers from a worker; the simulation then does the work itself.
pub fn address(count: usize, reply: Addr<Done>) -> Option<Addr<Job>> {
    let balancer = Rc::new(RefCell::new(Balancer::new(count)));
    let mut workers = Vec::with_capacity(count);
    for index in 0..count {
        let options = WorkerOptions::new();
        options.set_type(WorkerType::Module);
        let worker = Worker::new_with_options(SCRIPT, &options).ok()?;

        let (reply, finished) = (reply.clone(), balancer.clone());
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            finished.borrow_mut().finished(index);
            match Done::decode(&Uint8Array::new(&event.data()).to_vec()) {
                Some(done) => reply.send(done),
                None => web_sys::console::warn_1(&"ignored something that is not a result".into()),
            }
        });
        worker.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        on_message.forget();

        let on_error = Closure::<dyn FnMut(ErrorEvent)>::new(move |event: ErrorEvent| {
            let text = format!("terrain worker {index} failed: {}", event.message());
            web_sys::console::error_1(&text.into());
        });
        worker.set_onerror(Some(on_error.as_ref().unchecked_ref()));
        on_error.forget();
        workers.push(worker);
    }

    let post = |worker: &Worker, bytes: &[u8]| {
        let buffer = Uint8Array::from(bytes).buffer();
        if let Err(error) = worker.post_message_with_transfer(&buffer, &Array::of1(&buffer)) {
            web_sys::console::error_2(&"could not post a job".into(), &error);
        }
    };
    Some(Addr::from_fn(move |job: Job| {
        if job.is_setup() {
            let bytes = job.encode();
            for worker in &workers {
                post(worker, &bytes);
            }
        } else {
            let index = balancer.borrow_mut().assign(&job);
            post(&workers[index], &job.encode());
        }
    }))
}
