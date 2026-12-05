use rve_protocol::{
    BlockDef, BlockId, BlockPos, LogLevel, decode, encode,
    modabi::{ModCall, ModCommand, ModReply, PlayerInfo, SpawnEntity, Topics},
};

/// The engine, as a mod sees it.
///
/// Methods taking `&self` read the world; methods taking `&mut self` queue a
/// change that is applied after all mods have handled the current tick.
pub struct Host {
    _private: (),
}

impl Host {
    pub(crate) fn new() -> Self {
        Self { _private: () }
    }

    /// Chooses which events the mod receives, replacing earlier choices.
    pub fn subscribe(&mut self, topics: Topics) {
        send(&ModCommand::Subscribe(topics));
    }

    /// Writes a line to the players' log.
    pub fn log(&mut self, text: impl Into<String>) {
        send(&ModCommand::Log { level: LogLevel::Info, text: text.into() });
    }

    pub fn warn(&mut self, text: impl Into<String>) {
        send(&ModCommand::Log { level: LogLevel::Warn, text: text.into() });
    }

    pub fn error(&mut self, text: impl Into<String>) {
        send(&ModCommand::Log { level: LogLevel::Error, text: text.into() });
    }

    /// Shows a message to every player.
    pub fn announce(&mut self, text: impl Into<String>) {
        send(&ModCommand::Announce { text: text.into() });
    }

    /// Replaces a block. Ignored where the world is not loaded.
    pub fn set_block(&mut self, pos: BlockPos, block: BlockId) {
        send(&ModCommand::SetBlock { pos, block });
    }

    pub fn spawn(&mut self, entity: SpawnEntity) {
        send(&ModCommand::Spawn(entity));
    }

    /// Adds a block type and returns its id. The name must be namespaced,
    /// `"mymod:block"`. Registering a name again updates the definition and
    /// returns the same id, so this is safe to call on every `init`.
    ///
    /// Unlike other changes, this takes effect immediately.
    pub fn register_block(&mut self, def: BlockDef) -> Result<BlockId, String> {
        match call(&ModCall::RegisterBlock(def)) {
            ModReply::Block(id) => Ok(id),
            ModReply::Error(reason) => Err(reason),
            other => Err(format!("unexpected reply: {other:?}")),
        }
    }

    /// Looks up a block type by name, e.g. `"core:stone"`.
    pub fn block_id(&self, name: &str) -> Option<BlockId> {
        match call(&ModCall::BlockByName(name.into())) {
            ModReply::MaybeBlock(id) => id,
            _ => None,
        }
    }

    /// The block at a position; air where the world is not loaded.
    pub fn block(&self, pos: BlockPos) -> BlockId {
        match call(&ModCall::GetBlock(pos)) {
            ModReply::Block(id) => id,
            _ => BlockId::AIR,
        }
    }

    /// Height of the highest solid block in a column, if it is loaded.
    pub fn surface_height(&self, x: i32, z: i32) -> Option<i32> {
        match call(&ModCall::SurfaceHeight { x, z }) {
            ModReply::Height(height) => height,
            _ => None,
        }
    }

    pub fn players(&self) -> Vec<PlayerInfo> {
        match call(&ModCall::Players) {
            ModReply::Players(players) => players,
            _ => Vec::new(),
        }
    }
}

fn send(command: &ModCommand) {
    let bytes = encode(command);
    unsafe { raw::send(bytes.as_ptr(), bytes.len()) }
}

fn call(request: &ModCall) -> ModReply {
    let bytes = encode(request);
    let reply = unsafe {
        let len = raw::call(bytes.as_ptr(), bytes.len());
        let mut reply = Vec::<u8>::with_capacity(len);
        raw::reply(reply.as_mut_ptr());
        reply.set_len(len);
        reply
    };
    decode(&reply).unwrap_or_else(|_| ModReply::Error("unreadable reply".into()))
}

#[cfg(target_arch = "wasm32")]
mod raw {
    #[link(wasm_import_module = "rve")]
    unsafe extern "C" {
        pub fn send(ptr: *const u8, len: usize);
        pub fn call(ptr: *const u8, len: usize) -> usize;
        pub fn reply(out: *mut u8);
    }
}

/// Mods only run inside the engine. These stand-ins let a mod's crate be
/// type-checked and its pure logic unit-tested on the development machine.
#[cfg(not(target_arch = "wasm32"))]
mod raw {
    pub unsafe fn send(_ptr: *const u8, _len: usize) {
        unavailable()
    }

    pub unsafe fn call(_ptr: *const u8, _len: usize) -> usize {
        unavailable()
    }

    pub unsafe fn reply(_out: *mut u8) {
        unavailable()
    }

    fn unavailable() -> ! {
        panic!("the engine is only reachable from a mod built for wasm32-unknown-unknown")
    }
}
