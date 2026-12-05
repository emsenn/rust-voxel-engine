//! The authoritative simulation.
//!
//! [`Sim`] is an actor. Inside it is an ECS [`World`](bevy_ecs::world::World)
//! holding all game state; around it is a thin shell that turns actor
//! messages into ECS input and ECS output back into actor messages. The ECS
//! never performs I/O and never holds an address, which keeps the game logic
//! deterministic and testable, and lets the same simulation run in a browser
//! worker or on a server.
//!
//! One tick runs in three phases:
//!
//! 1. **Input** — queued client messages are applied to the world.
//! 2. **Mods** — every mod handles the events addressed to it. Mods may read
//!    the world but can only change it by queueing commands.
//! 3. **Simulate** — mod commands are applied, entities move, chunks stream,
//!    and a snapshot is published for each client.
//!
//! Heavy, stateless work (terrain generation, meshing) is done by separate
//! actors in [`workers`], reached only by message so they can be moved to
//! other threads.

pub mod app;
pub mod base;
pub mod bodies;
pub mod devices;
pub mod loose;
pub mod machines;
pub mod manifest;
pub mod mods;
pub mod players;
mod sim;
pub mod store;
pub mod terrain;
pub mod workers;

pub use base::ClientId;
pub use devices::{DeviceBus, DeviceDef};
pub use machines::Machines;
pub use mods::{HostSlot, ModError, ModHostApi, ModInstance, ModPolicy, ModRuntime, NoMods, grant_declared};
pub use sim::{Sim, SimConfig, SimMsg};

/// Length of one simulation step.
pub const TICK_MILLIS: u32 = 50;
