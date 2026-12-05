//! Where the simulation's heavy work is done.
//!
//! The simulation hands [`Job`]s to an address and receives [`Done`]s. By
//! default the address is a [`LocalWorker`]: an actor in the simulation's
//! own isolate, which works whenever the simulation does not. An embedder
//! with processors to spare gives the simulation another address with
//! [`Sim::with_jobs`](crate::Sim::with_jobs), behind which the same jobs
//! are encoded and sent to a pool of workers.

use rve_actor::{Actor, Addr, Context};
pub use rve_voxel::jobs::{Balancer, Done, Job, Worker};

/// Does jobs in the isolate it is spawned in.
pub struct LocalWorker {
    worker: Worker,
    reply: Addr<Done>,
}

impl LocalWorker {
    pub fn new(reply: Addr<Done>) -> Self {
        Self { worker: Worker::new(), reply }
    }
}

impl Actor for LocalWorker {
    type Msg = Job;

    fn handle(&mut self, job: Job, _cx: &mut Context<'_, Job>) {
        if let Some(done) = self.worker.run(job) {
            self.reply.send(done);
        }
    }
}
