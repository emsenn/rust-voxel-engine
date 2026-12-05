//! How the simulation is put together.
//!
//! The simulation is a set of **subsystems** (terrain, players, bodies,
//! machines, mods and so on). Each lives in its own module and has an
//! `install` function that adds its resources, messages and systems to an
//! [`App`]. Nothing outside a subsystem needs to know what it registered.
//!
//! A tick is a fixed list of [`Step`]s. A system belongs to one step, and
//! within a step systems run in the order they were added. That makes the
//! order of everything that happens in a tick a matter of reading two
//! lists (the steps, and the `install` calls in [`Sim::new`](crate::Sim)),
//! which is what keeps the simulation deterministic.

use bevy_ecs::{
    message::{Message, Messages},
    schedule::{IntoScheduleConfigs, Schedule, SystemSet},
    system::ScheduleSystem,
    world::World,
};
use rve_protocol::client::STEPS;

/// The parts of a tick, in the order they run.
///
/// The names shown to clients are [`rve_protocol::client::STEPS`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Step {
    /// What clients sent since the last tick is applied.
    Input,
    /// Mods handle their events. They read the world and queue commands.
    Mods,
    /// The commands mods queued are carried out.
    Commands,
    /// In-game computers run.
    Machines,
    /// Rules about blocks, such as loose blocks falling.
    Blocks,
    /// Entities move and expire.
    Bodies,
    /// Chunks are loaded, sent for meshing, saved and forgotten.
    Terrain,
    /// Each client is told what it can now see.
    Publish,
}

impl Step {
    pub const ALL: [Step; STEPS.len()] = [
        Step::Input,
        Step::Mods,
        Step::Commands,
        Step::Machines,
        Step::Blocks,
        Step::Bodies,
        Step::Terrain,
        Step::Publish,
    ];
}

/// Position of a group of systems within its step.
#[derive(SystemSet, Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Order(u32);

/// The ECS world and the schedule that advances it.
pub struct App {
    pub world: World,
    steps: [(Schedule, u32); STEPS.len()],
    /// One per message type: retires the messages every reader has seen.
    rotate: Vec<fn(&mut World)>,
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl App {
    pub fn new() -> Self {
        Self { world: World::new(), steps: std::array::from_fn(|_| (Schedule::default(), 0)), rotate: Vec::new() }
    }

    /// Registers a type of message systems send each other. A message can
    /// be read until the end of the tick after the one it was written in,
    /// which is as long as any reader waits.
    pub fn add_message<M: Message>(&mut self) -> &mut Self {
        if !self.world.contains_resource::<Messages<M>>() {
            self.world.init_resource::<Messages<M>>();
            self.rotate.push(|world| world.resource_mut::<Messages<M>>().update());
        }
        self
    }

    /// Adds systems to a step. They run in the order given, after every
    /// system added to the step before them.
    pub fn add_systems<M>(&mut self, step: Step, systems: impl IntoScheduleConfigs<ScheduleSystem, M>) -> &mut Self {
        let (schedule, count) = &mut self.steps[step as usize];
        let order = Order(*count);
        if *count > 0 {
            schedule.configure_sets(order.after(Order(*count - 1)));
        }
        schedule.add_systems(systems.chain().in_set(order));
        *count += 1;
        self
    }

    /// Runs one tick. Returns how long each step took in microseconds, or
    /// zeros without a clock (`now`, in milliseconds).
    pub fn tick(&mut self, now: Option<&dyn Fn() -> f64>) -> [u32; STEPS.len()] {
        for rotate in &self.rotate {
            rotate(&mut self.world);
        }
        let mut micros = [0; STEPS.len()];
        let mut before = now.map(|now| now());
        for (index, (schedule, _)) in self.steps.iter_mut().enumerate() {
            schedule.run(&mut self.world);
            if let (Some(now), Some(before)) = (now, before.as_mut()) {
                let after = now();
                micros[index] = ((after - *before) * 1000.0) as u32;
                *before = after;
            }
        }
        micros
    }
}

#[cfg(test)]
mod tests {
    use bevy_ecs::prelude::*;

    use super::*;

    #[derive(Resource, Default)]
    struct Trace(Vec<&'static str>);

    #[derive(Message)]
    struct Ping(u32);

    #[derive(Resource, Default)]
    struct Heard(Vec<u32>);

    #[test]
    fn systems_run_by_step_then_in_the_order_added() {
        let mut app = App::new();
        app.world.init_resource::<Trace>();
        let say = |word: &'static str| move |mut trace: ResMut<Trace>| trace.0.push(word);
        app.add_systems(Step::Publish, say("last"));
        app.add_systems(Step::Bodies, (say("c"), say("d")));
        app.add_systems(Step::Input, say("first"));
        app.add_systems(Step::Bodies, say("e"));
        app.add_systems(Step::Bodies, say("f"));
        app.tick(None);
        assert_eq!(app.world.resource::<Trace>().0, ["first", "c", "d", "e", "f", "last"]);
    }

    #[test]
    fn a_message_reaches_readers_before_and_after_its_writer_exactly_once() {
        let mut app = App::new();
        app.add_message::<Ping>().add_message::<Ping>();
        app.world.init_resource::<Heard>();
        let listen = |mut pings: MessageReader<Ping>, mut heard: ResMut<Heard>| {
            heard.0.extend(pings.read().map(|ping| ping.0));
        };
        app.add_systems(Step::Input, listen);
        app.add_systems(Step::Blocks, |mut pings: MessageWriter<Ping>, mut next: Local<u32>| {
            *next += 1;
            pings.write(Ping(*next));
        });
        app.add_systems(Step::Publish, listen);
        for _ in 0..3 {
            app.tick(None);
        }
        // Each of the two readers hears each message once: the later one in
        // the same tick, the earlier one in the next.
        assert_eq!(app.world.resource::<Heard>().0, [1, 1, 2, 2, 3]);
    }

    #[test]
    fn steps_are_timed_when_there_is_a_clock() {
        let mut app = App::new();
        let time = std::cell::Cell::new(0.0);
        let clock = || {
            time.set(time.get() + 0.5);
            time.get()
        };
        assert_eq!(app.tick(Some(&clock)), [500; STEPS.len()]);
        assert_eq!(app.tick(None), [0; STEPS.len()]);
    }
}
