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
//!     fn start(&mut self, host: &mut Host, _reason: StartReason) {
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
//! rve_mod::export! {
//!     mod: Midas,
//!     id: "midas",
//!     name: "Midas",
//!     description: "Everything a player places turns to gold.",
//!     permissions: "blocks world",
//! }
//! ```
//!
//! Build with `crate-type = ["cdylib"]` for `wasm32-unknown-unknown`.
//!
//! # Rules of the road
//!
//! * A mod is created with `Default` when it is loaded, and again from
//!   scratch if it is reloaded or crashes. Only what it put in
//!   [storage](Host::save) survives.
//! * Handlers must return promptly; the simulation waits for them, and stops
//!   a handler that runs too long.
//! * Every handler is a transaction. Changes ([`Host::set_block`],
//!   [`Host::spawn`], [`Host::save`], …) are queued and take effect only if
//!   the handler returns. A panic discards them and restarts the mod; the
//!   panic message is reported to players.
//! * Reads ([`Host::block`], [`Host::players`], …) are answered at once and
//!   show the world as it was when the tick's mod phase began, so a handler
//!   does not see its own queued changes.
//! * The mod can only do what its manifest asks permission for.
//!
//! The full reference is `docs/mod-api.md` in the engine's repository.

mod host;
mod rng;

pub use host::Host;
pub use rng::Rng;
pub use rve_protocol::{
    BlockDef, BlockId, BlockPos, Datum, LogLevel, Vec3, calendar,
    modabi::{Cause, Climate, PlayerInfo, SpawnEntity, StartReason, Topics},
};
/// Re-exported so that mods can derive `Serialize` and `Deserialize` for the
/// types they keep in [storage](Host::save) without choosing a version
/// themselves: `#[serde(crate = "rve_mod::serde")]`.
pub use serde;

pub mod prelude {
    pub use crate::{
        BlockChange, BlockDef, BlockId, BlockPos, BlockUse, Cause, Climate, Datum, DeviceRequest, Expired, Host,
        Message, Mod, PlayerInfo, Rng, SpawnEntity, StartReason, Topics, Vec3,
    };
}

// `export!` writes this number into the manifest as text.
const _: () = assert!(rve_protocol::modabi::ABI_VERSION == 2);

/// A block was replaced.
#[derive(Clone, Copy, Debug)]
pub struct BlockChange {
    pub pos: BlockPos,
    pub old: BlockId,
    pub new: BlockId,
    pub cause: Cause,
}

/// A player used an interactive block.
#[derive(Clone, Copy, Debug)]
pub struct BlockUse {
    pub player: u32,
    pub pos: BlockPos,
    pub block: BlockId,
}

/// An entity spawned by this mod reached the end of its lifetime.
#[derive(Clone, Copy, Debug)]
pub struct Expired {
    /// The tag given in [`SpawnEntity::tag`].
    pub tag: u32,
    pub pos: Vec3,
    pub vel: Vec3,
}

/// Something published by a mod on a topic this mod listens to.
#[derive(Clone, Debug)]
pub struct Message {
    /// Id of the mod that published it.
    pub from: String,
    /// Full topic name, `"<from>:<topic>"`.
    pub topic: String,
    pub payload: Vec<u8>,
}

impl Message {
    /// Decodes a payload published with [`Host::publish_value`].
    pub fn value<T: serde::de::DeserializeOwned>(&self) -> Option<T> {
        rve_protocol::decode(&self.payload).ok()
    }
}

/// A call to a method of one of this mod's devices.
#[derive(Clone, Debug)]
pub struct DeviceRequest {
    /// The device block that was called.
    pub pos: BlockPos,
    pub method: String,
    pub args: Vec<Datum>,
}

/// A mod's behaviour. Every handler has an empty default; implement the
/// ones you need and ask for the matching events in [`start`](Mod::start).
pub trait Mod: Default + 'static {
    /// Called once after the mod is created. Register blocks, subscribe and
    /// read storage here.
    fn start(&mut self, _host: &mut Host, _reason: StartReason) {}

    /// Called every simulation step (20 per second). Needs [`Topics::TICK`].
    fn tick(&mut self, _host: &mut Host, _tick: u64) {}

    /// A timer set with [`Host::after`] is due.
    fn timer(&mut self, _host: &mut Host, _token: u64) {}

    /// Needs [`Topics::BLOCKS`], or a [`Host::watch`] on the old or the new
    /// block. Also reports this mod's own changes; check
    /// [`BlockChange::cause`] before reacting to avoid feedback loops.
    fn block_changed(&mut self, _host: &mut Host, _change: BlockChange) {}

    /// Needs [`Topics::BLOCKS`], or a [`Host::watch`] on the block.
    fn block_used(&mut self, _host: &mut Host, _used: BlockUse) {}

    /// Needs [`Topics::ENTITIES`].
    fn entity_expired(&mut self, _host: &mut Host, _expired: Expired) {}

    /// Needs [`Topics::PLAYERS`].
    fn player_joined(&mut self, _host: &mut Host, _player: u32) {}

    /// Needs [`Topics::PLAYERS`].
    fn player_left(&mut self, _host: &mut Host, _player: u32) {}

    /// Needs a [`Host::listen`] on the topic.
    fn message(&mut self, _host: &mut Host, _message: Message) {}

    /// Something called a device registered with [`Host::register_device`].
    /// What is returned is the result of the call.
    fn device_call(&mut self, _host: &mut Host, request: DeviceRequest) -> Result<Datum, String> {
        Err(format!("no method \"{}\"", request.method))
    }
}

/// Makes a [`Mod`] the entry point of the WebAssembly module, and embeds its
/// manifest. Use once.
///
/// ```ignore
/// rve_mod::export! {
///     mod: Tnt,
///     id: "tnt",
///     name: "TNT",
///     description: "A block that explodes two seconds after it is placed.",
///     permissions: "blocks world entities",
/// }
/// ```
///
/// `mod` and `id` are required and come first. The remaining lines are
/// manifest keys with string values, in any order; see
/// [`rve_protocol::manifest`] for the list. `version` defaults to the
/// crate's version.
#[macro_export]
macro_rules! export {
    (mod: $module:ty, id: $id:literal $(, $key:ident : $value:literal)* $(,)?) => {
        // On other targets the crate is only being type-checked.
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            const MANIFEST: &str = concat!(
                "id = ", $id, "\n",
                "version = ", env!("CARGO_PKG_VERSION"), "\n",
                "api = 2\n",
                $(stringify!($key), " = ", $value, "\n",)*
            );
            #[used]
            #[unsafe(link_section = "rve.manifest")]
            static SECTION: [u8; MANIFEST.len()] = $crate::__rt::bytes(MANIFEST);
        };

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

    use crate::{BlockChange, BlockUse, DeviceRequest, Expired, Host, Message, Mod};

    thread_local! {
        static STATE: RefCell<Option<Box<dyn Any>>> = const { RefCell::new(None) };
    }

    /// Copies a string into an array, at compile time.
    pub const fn bytes<const N: usize>(text: &str) -> [u8; N] {
        let text = text.as_bytes();
        assert!(text.len() == N);
        let mut out = [0; N];
        let mut i = 0;
        while i < N {
            out[i] = text[i];
            i += 1;
        }
        out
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
        if let ModEvent::Start { .. } = event {
            std::panic::set_hook(Box::new(|info| Host::new().error(info.to_string())));
            STATE.with_borrow_mut(|state| *state = Some(Box::new(M::default())));
        }
        STATE.with_borrow_mut(|state| {
            let Some(module) = state.as_mut().and_then(|state| state.downcast_mut::<M>()) else { return };
            match event {
                ModEvent::Start { reason, .. } => module.start(&mut host, reason),
                ModEvent::Tick { tick } => module.tick(&mut host, tick),
                ModEvent::Timer { token } => module.timer(&mut host, token),
                ModEvent::BlockChanged { pos, old, new, cause } => {
                    module.block_changed(&mut host, BlockChange { pos, old, new, cause });
                }
                ModEvent::BlockUsed { player, pos, block } => {
                    module.block_used(&mut host, BlockUse { player, pos, block });
                }
                ModEvent::EntityExpired { tag, pos, vel } => {
                    module.entity_expired(&mut host, Expired { tag, pos, vel });
                }
                ModEvent::PlayerJoined { player } => module.player_joined(&mut host, player),
                ModEvent::PlayerLeft { player } => module.player_left(&mut host, player),
                ModEvent::Message { from, topic, payload } => {
                    module.message(&mut host, Message { from, topic, payload: payload.0 });
                }
                ModEvent::DeviceCall { call, pos, method, args } => {
                    let result = module.device_call(&mut host, DeviceRequest { pos, method, args });
                    host.device_reply(call, result);
                }
            }
        });
    }
}
