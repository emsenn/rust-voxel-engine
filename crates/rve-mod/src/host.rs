use rve_protocol::{
    BlockDef, BlockId, BlockPos, Bytes, Datum, LogLevel, decode, encode,
    modabi::{Climate, MethodDoc, ModCall, ModCommand, ModReply, PlayerInfo, SpawnEntity, Topics},
};
use serde::{Serialize, de::DeserializeOwned};

/// The engine, as a mod sees it.
///
/// Methods taking `&self` read the world and are answered at once. Methods
/// taking `&mut self` queue something that takes effect after the handler
/// returns; a few (the `register_*` ones) are immediate and say so.
///
/// Anything that needs a permission says which. Without it the request is
/// refused, the refusal is logged once, and reads return their "nothing"
/// value.
pub struct Host {
    _private: (),
}

impl Host {
    pub(crate) fn new() -> Self {
        Self { _private: () }
    }

    // ---------------------------------------------------------------- events

    /// Chooses which broadcast events the mod receives, replacing earlier
    /// choices.
    pub fn subscribe(&mut self, topics: Topics) {
        send(&ModCommand::Subscribe(topics));
    }

    /// Asks for the block events that involve one block type, without
    /// subscribing to every block event in the world.
    pub fn watch(&mut self, block: BlockId) {
        send(&ModCommand::Watch { block });
    }

    /// Calls [`Mod::timer`](crate::Mod::timer) with `token` after `ticks`
    /// simulation steps (at least one). Timers do not survive a restart.
    pub fn after(&mut self, ticks: u32, token: u64) {
        send(&ModCommand::SetTimer { delay: ticks, token });
    }

    // ------------------------------------------------------------------- log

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

    /// Shows a message to every player. Permission: `chat`.
    pub fn announce(&mut self, text: impl Into<String>) {
        send(&ModCommand::Announce { text: text.into() });
    }

    // ----------------------------------------------------------------- world

    /// Replaces a block. Ignored where the world is not loaded.
    /// Permission: `world`.
    pub fn set_block(&mut self, pos: BlockPos, block: BlockId) {
        send(&ModCommand::SetBlock { pos, block });
    }

    /// Permission: `entities`.
    pub fn spawn(&mut self, entity: SpawnEntity) {
        send(&ModCommand::Spawn(entity));
    }

    /// Adds a block type and returns its id. The name must be in the mod's
    /// namespace: `"<id>:<block>"`. Registering a name again updates the
    /// definition and returns the same id, so this is safe to call on every
    /// start. Permission: `blocks`.
    ///
    /// Unlike other changes, this takes effect immediately.
    pub fn register_block(&mut self, def: BlockDef) -> Result<BlockId, String> {
        match call(&ModCall::RegisterBlock(def)) {
            ModReply::Block(id) => Ok(id),
            other => Err(failure(other)),
        }
    }

    /// Looks up a block type by name, e.g. `"core:stone"`.
    pub fn block_id(&self, name: &str) -> Option<BlockId> {
        match call(&ModCall::BlockByName(name.into())) {
            ModReply::MaybeBlock(id) => id,
            _ => None,
        }
    }

    /// The definition of a block type.
    pub fn block_info(&self, block: BlockId) -> Option<BlockDef> {
        match call(&ModCall::BlockInfo(block)) {
            ModReply::Def(def) => def,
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

    /// The climate at a position, at this time of day and year. Climate
    /// is a property of the place, known even where the world is not
    /// loaded. For the date itself, see [`crate::calendar`].
    pub fn climate(&self, pos: BlockPos) -> Climate {
        match call(&ModCall::Climate(pos)) {
            ModReply::Climate(climate) => climate,
            _ => Climate { temperature: 0.0, mean_temperature: 0.0, rainfall: 0.0 },
        }
    }

    /// Permission: `players`.
    pub fn players(&self) -> Vec<PlayerInfo> {
        match call(&ModCall::Players) {
            ModReply::Players(players) => players,
            _ => Vec::new(),
        }
    }

    // --------------------------------------------------------------- storage

    /// Reads a stored value. Shows what earlier handlers stored, not what
    /// this one has queued. Permission: `storage`.
    pub fn storage_get(&self, key: &str) -> Option<Vec<u8>> {
        match call(&ModCall::StorageGet { key: key.into() }) {
            ModReply::Bytes(value) => value.map(|bytes| bytes.0),
            _ => None,
        }
    }

    /// Stores a value that outlives restarts and reloads of the mod.
    /// Permission: `storage`.
    pub fn storage_set(&mut self, key: &str, value: impl Into<Vec<u8>>) {
        send(&ModCommand::StorageSet { key: key.into(), value: Some(Bytes(value.into())) });
    }

    /// Permission: `storage`.
    pub fn storage_delete(&mut self, key: &str) {
        send(&ModCommand::StorageSet { key: key.into(), value: None });
    }

    /// Reads a value stored with [`save`](Self::save). `None` if there is
    /// none or it does not decode as a `T`.
    pub fn load<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        decode(&self.storage_get(key)?).ok()
    }

    /// Stores any serialisable value. See [`storage_set`](Self::storage_set).
    pub fn save<T: Serialize>(&mut self, key: &str, value: &T) {
        self.storage_set(key, encode(value));
    }

    // -------------------------------------------------------------- messages

    /// Publishes a message to other mods on the topic `"<this mod>:<topic>"`.
    /// Listeners receive it in the next tick. Permission: `messages`.
    pub fn publish(&mut self, topic: &str, payload: impl Into<Vec<u8>>) {
        send(&ModCommand::Publish { topic: topic.into(), payload: Bytes(payload.into()) });
    }

    /// Publishes any serialisable value; read it with
    /// [`Message::value`](crate::Message::value).
    pub fn publish_value<T: Serialize>(&mut self, topic: &str, value: &T) {
        self.publish(topic, encode(value));
    }

    /// Asks for the messages published on a topic, given by its full name:
    /// `"<publisher's id>:<topic>"`.
    pub fn listen(&mut self, topic: &str) {
        send(&ModCommand::Listen { topic: topic.into() });
    }

    // --------------------------------------------------------------- devices

    /// Makes every block of one of this mod's types a device that in-game
    /// computers can call. `methods` pairs each method name with a line of
    /// documentation. Calls arrive in
    /// [`Mod::device_call`](crate::Mod::device_call). Permission: `devices`.
    ///
    /// Takes effect immediately. Safe to call on every start.
    pub fn register_device(
        &mut self,
        block: BlockId,
        kind: &str,
        doc: &str,
        methods: &[(&str, &str)],
    ) -> Result<(), String> {
        let methods = methods.iter().map(|(name, doc)| MethodDoc { name: (*name).into(), doc: (*doc).into() });
        let request = ModCall::RegisterDevice { block, kind: kind.into(), doc: doc.into(), methods: methods.collect() };
        match call(&request) {
            ModReply::Ok => Ok(()),
            other => Err(failure(other)),
        }
    }

    pub(crate) fn device_reply(&mut self, call: u64, result: Result<Datum, String>) {
        send(&ModCommand::DeviceReply { call, result });
    }
}

fn failure(reply: ModReply) -> String {
    match reply {
        ModReply::Error(reason) => reason,
        other => format!("unexpected reply: {other:?}"),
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
