//! The SDK for writing mods.
//!
//! A mod is a small WebAssembly module that the engine runs as an actor: it
//! keeps its own state, is told about events, and changes the world by
//! sending commands. This crate hides the binary interface behind a trait.
//!
//! ```ignore
//! use rve_mod::prelude::*;
//!
//! #[derive(Default)]
//! struct Midas {
//!     gold: BlockId,
//! }
//!
//! impl Mod for Midas {
//!     fn init(&mut self, host: &mut Host) {
//!         self.gold = host.register_block(BlockDef::new("midas:gold", [240, 200, 60])).unwrap();
//!         host.subscribe(Topics::BLOCKS);
//!     }
//!
//!     // Everything a player places turns to gold.
//!     fn block_changed(&mut self, host: &mut Host, change: BlockChange) {
//!         if matches!(change.cause, Cause::Player(_)) && !change.new.is_air() {
//!             host.set_block(change.pos, self.gold);
//!         }
//!     }
//! }
//!
//! rve_mod::export!(Midas);
//! ```
//!
//! Build with `crate-type = ["cdylib"]` for `wasm32-unknown-unknown`.
//!
//! # Rules of the road
//!
//! * A mod is created with `Default` when it is loaded, and again from
//!   scratch if it crashes. State does not survive either.
//! * Handlers must return promptly; the simulation waits for them.
//! * Reads ([`Host::block`], [`Host::players`], …) are answered at once and
//!   show the world as it was when the tick's mod phase began. Changes
//!   ([`Host::set_block`], [`Host::spawn`], …) take effect after every mod
//!   has run, so they are not visible to reads in the same handler.
//! * A panic discards the commands the handler had queued and restarts the
//!   mod. The panic message is reported to players.

mod host;
mod rng;

pub use host::Host;
pub use rng::Rng;
pub use rve_protocol::{
    BlockDef, BlockId, BlockPos, LogLevel, Vec3,
    modabi::{Cause, PlayerInfo, SpawnEntity, Topics},
};

pub mod prelude {
    pub use crate::{
        BlockChange, BlockDef, BlockId, BlockPos, Cause, Expired, Host, Mod, PlayerInfo, Rng, SpawnEntity,
        Topics, Vec3,
    };
}

/// A block was replaced.
#[derive(Clone, Copy, Debug)]
pub struct BlockChange {
    pub pos: BlockPos,
    pub old: BlockId,
    pub new: BlockId,
    pub cause: Cause,
}

/// An entity spawned by this mod reached the end of its lifetime.
#[derive(Clone, Copy, Debug)]
pub struct Expired {
    /// The tag given in [`SpawnEntity::tag`].
    pub tag: u32,
    pub pos: Vec3,
    pub vel: Vec3,
}

/// A mod's behaviour. Every handler has an empty default; implement the
/// ones you need and [`subscribe`](Host::subscribe) to the matching topics.
pub trait Mod: Default + 'static {
    /// Called once after the mod is created. Register blocks and subscribe
    /// to topics here.
    fn init(&mut self, _host: &mut Host) {}

    /// Called every simulation step (20 per second). Needs [`Topics::TICK`].
    fn tick(&mut self, _host: &mut Host, _tick: u64) {}

    /// Needs [`Topics::BLOCKS`]. Also reports this mod's own changes; check
    /// [`BlockChange::cause`] before reacting to avoid feedback loops.
    fn block_changed(&mut self, _host: &mut Host, _change: BlockChange) {}

    /// Needs [`Topics::ENTITIES`].
    fn entity_expired(&mut self, _host: &mut Host, _expired: Expired) {}

    /// Needs [`Topics::PLAYERS`].
    fn player_joined(&mut self, _host: &mut Host, _player: u32) {}

    /// Needs [`Topics::PLAYERS`].
    fn player_left(&mut self, _host: &mut Host, _player: u32) {}
}

/// Makes a [`Mod`] the entry point of the WebAssembly module. Use once.
#[macro_export]
macro_rules! export {
    ($module:ty) => {
        #[unsafe(no_mangle)]
        pub extern "C" fn rve_alloc(len: usize) -> *mut u8 {
            $crate::__rt::alloc(len)
        }

        /// # Safety
        /// `ptr` must come from `rve_alloc(len)` and not be used again.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn rve_receive(ptr: *mut u8, len: usize) {
            unsafe { $crate::__rt::receive::<$module>(ptr, len) }
        }
    };
}

/// Support code for [`export!`]. Not part of the public interface.
#[doc(hidden)]
pub mod __rt {
    use std::{any::Any, cell::RefCell};

    use rve_protocol::{decode, modabi::ModEvent};

    use crate::{BlockChange, Expired, Host, Mod};

    thread_local! {
        static STATE: RefCell<Option<Box<dyn Any>>> = const { RefCell::new(None) };
    }

    pub fn alloc(len: usize) -> *mut u8 {
        let mut buffer = Vec::<u8>::with_capacity(len);
        let ptr = buffer.as_mut_ptr();
        std::mem::forget(buffer);
        ptr
    }

    /// # Safety
    /// `ptr` must come from [`alloc`]`(len)`, hold `len` initialised bytes,
    /// and not be used again by the caller.
    pub unsafe fn receive<M: Mod>(ptr: *mut u8, len: usize) {
        let bytes = unsafe { Vec::from_raw_parts(ptr, len, len) };
        // An event this SDK version does not know is not an error: a newer
        // engine may have more to say than an older mod understands.
        let Ok(event) = decode::<ModEvent>(&bytes) else { return };
        drop(bytes);

        let mut host = Host::new();
        if let ModEvent::Init { .. } = event {
            std::panic::set_hook(Box::new(|info| Host::new().error(info.to_string())));
            STATE.with_borrow_mut(|state| *state = Some(Box::new(M::default())));
        }
        STATE.with_borrow_mut(|state| {
            let Some(module) = state.as_mut().and_then(|state| state.downcast_mut::<M>()) else { return };
            match event {
                ModEvent::Init { .. } => module.init(&mut host),
                ModEvent::Tick { tick } => module.tick(&mut host, tick),
                ModEvent::BlockChanged { pos, old, new, cause } => {
                    module.block_changed(&mut host, BlockChange { pos, old, new, cause });
                }
                ModEvent::EntityExpired { tag, pos, vel } => {
                    module.entity_expired(&mut host, Expired { tag, pos, vel });
                }
                ModEvent::PlayerJoined { player } => module.player_joined(&mut host, player),
                ModEvent::PlayerLeft { player } => module.player_left(&mut host, player),
            }
        });
    }
}
