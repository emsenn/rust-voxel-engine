//! Devices: things in the world that can be called.
//!
//! A mod can declare that every block of one of its types is a *device* with
//! named methods. Whatever in the simulation wants to use such a block (an
//! in-game computer standing next to it, say) does not talk to the mod. It
//! puts a request on the [`DeviceBus`] and later finds the answer there.
//!
//! The bus is plain data in the ECS. The mod host moves requests to the
//! owning mod as [`DeviceCall`](rve_protocol::modabi::ModEvent::DeviceCall)
//! events during the mod phase and moves the mod's replies back, so a
//! request made in one tick is answered in the next at the earliest. A
//! request always completes: if the mod crashes, is unloaded, or stays
//! silent for [`TIMEOUT_TICKS`], it completes with an error.

use bevy_ecs::prelude::*;
use rustc_hash::FxHashMap;
use rve_protocol::{BlockId, BlockPos, Datum, modabi::MethodDoc};

use crate::{app::App, base::ModId};

/// Ticks a mod has to answer a device call.
pub const TIMEOUT_TICKS: u64 = 100;

/// What a mod said about a device type when registering it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceDef {
    /// Id of the mod that implements the device.
    pub owner: String,
    /// What sort of device this is, e.g. `"detonator"`.
    pub kind: String,
    pub doc: String,
    pub methods: Vec<MethodDoc>,
    pub(crate) module: ModId,
}

/// A request waiting for the mod phase.
pub(crate) struct Request {
    pub call: u64,
    pub module: ModId,
    pub pos: BlockPos,
    pub method: String,
    pub args: Vec<Datum>,
}

struct Pending {
    module: ModId,
    deadline: u64,
}

#[derive(Resource, Default)]
pub struct DeviceBus {
    devices: FxHashMap<BlockId, DeviceDef>,
    next_call: u64,
    requests: Vec<Request>,
    pending: FxHashMap<u64, Pending>,
    replies: Vec<(u64, Result<Datum, String>)>,
}

pub fn install(app: &mut App) {
    app.world.init_resource::<DeviceBus>();
}

impl DeviceBus {
    /// The device a block of type `block` is, if a mod registered one.
    pub fn device_at(&self, block: BlockId) -> Option<&DeviceDef> {
        self.devices.get(&block)
    }

    /// Asks the device at `pos` (a block of type `block`) to run a method.
    /// Returns an id under which the answer will appear in
    /// [`take_replies`](Self::take_replies).
    pub fn request(&mut self, pos: BlockPos, block: BlockId, method: &str, args: Vec<Datum>) -> u64 {
        self.next_call += 1;
        let call = self.next_call;
        match self.devices.get(&block) {
            Some(device) => {
                self.requests.push(Request { call, module: device.module, pos, method: method.into(), args });
            }
            None => self.replies.push((call, Err("not a device".into()))),
        }
        call
    }

    /// Answers that have arrived since the last time this was called.
    pub fn take_replies(&mut self) -> Vec<(u64, Result<Datum, String>)> {
        std::mem::take(&mut self.replies)
    }

    /// The answer to one call, if it has arrived. For callers that share
    /// the bus and must leave each other's answers alone.
    pub fn take_reply(&mut self, call: u64) -> Option<Result<Datum, String>> {
        let index = self.replies.iter().position(|(answered, _)| *answered == call)?;
        Some(self.replies.remove(index).1)
    }

    pub(crate) fn register(&mut self, block: BlockId, device: DeviceDef) {
        self.devices.insert(block, device);
    }

    /// Forgets the devices of a mod and fails its unanswered calls.
    pub(crate) fn remove_mod(&mut self, module: ModId, reason: &str) {
        self.devices.retain(|_, device| device.module != module);
        self.fail_calls(module, reason);
    }

    /// Fails every call a mod has not answered, including those it has not
    /// been handed yet.
    pub(crate) fn fail_calls(&mut self, module: ModId, reason: &str) {
        let mut failed: Vec<u64> =
            self.pending.iter().filter(|(_, pending)| pending.module == module).map(|(call, _)| *call).collect();
        self.pending.retain(|_, pending| pending.module != module);
        self.requests.retain(|request| {
            if request.module == module {
                failed.push(request.call);
            }
            request.module != module
        });
        // Hash order must not leak into the simulation.
        failed.sort_unstable();
        self.replies.extend(failed.into_iter().map(|call| (call, Err(reason.to_string()))));
    }

    /// Fails one call that could not be handed to its mod.
    pub(crate) fn fail(&mut self, call: u64, reason: &str) {
        self.replies.push((call, Err(reason.to_string())));
    }

    pub(crate) fn take_requests(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.requests)
    }

    /// Records that a request was handed to its mod at tick `now`.
    pub(crate) fn sent(&mut self, call: u64, module: ModId, now: u64) {
        self.pending.insert(call, Pending { module, deadline: now + TIMEOUT_TICKS });
    }

    /// Records a mod's answer. Answers to calls that are not the mod's, or
    /// that have already completed, are ignored.
    pub(crate) fn complete(&mut self, call: u64, module: ModId, result: Result<Datum, String>) {
        if self.pending.get(&call).is_some_and(|pending| pending.module == module) {
            self.pending.remove(&call);
            self.replies.push((call, result));
        }
    }

    /// Fails the calls whose mod has taken too long.
    pub(crate) fn expire(&mut self, now: u64) {
        let mut late: Vec<u64> =
            self.pending.iter().filter(|(_, pending)| pending.deadline <= now).map(|(call, _)| *call).collect();
        late.sort_unstable();
        for call in late {
            self.pending.remove(&call);
            self.replies.push((call, Err("the device did not answer".into())));
        }
    }
}
