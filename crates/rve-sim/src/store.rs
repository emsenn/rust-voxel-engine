//! Keeping a world between sessions.
//!
//! The simulation does not know where a world is kept. It talks to a
//! **store**: something that holds named records of bytes and answers three
//! messages. In a browser the store is IndexedDB; in tests it is a map in
//! memory; on a server it would be files or a database. Nothing else about
//! the simulation changes.
//!
//! Inside the simulation, subsystems meet the store through the
//! [`Archive`]. Each subsystem owns the records under its own prefix
//! (`player/`, `machine/`, `chunk/` and so on) and their format, which
//! starts with a version byte so that it can change without the rest
//! noticing:
//!
//! - **Restoring.** Before the first tick the simulation reads every record
//!   except those under a prefix a subsystem declared *lazy*. A subsystem
//!   [takes](Archive::take) its records when it first runs. Lazy records
//!   (chunks) are [requested](Archive::request) when needed and arrive as
//!   [`Loaded`] messages.
//! - **Saving.** Every few seconds a tick is [due](Archive::due). On such a
//!   tick each subsystem [puts](Archive::put) what has changed since it last
//!   did. Everything put in one tick is written together or not at all, so
//!   a save is always a consistent moment of the world.

use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use bevy_ecs::prelude::*;
use rve_actor::{Actor, Addr, Context};
use serde::{Serialize, de::DeserializeOwned};

use crate::app::App;

/// Ticks between saves: five seconds.
pub const AUTOSAVE_TICKS: u64 = 100;

/// What the simulation asks of a store.
pub enum StoreMsg {
    /// Which records exist? Answered with [`StoreReply::Keys`].
    List,
    /// Answered with [`StoreReply::Loaded`]. A load sees every write sent
    /// before it.
    Load { key: String },
    /// Replaces (`Some`) and removes (`None`) records. All of it happens or
    /// none of it does.
    Write { records: Vec<(String, Option<Vec<u8>>)> },
}

pub enum StoreReply {
    Keys(Vec<String>),
    Loaded {
        key: String,
        value: Option<Vec<u8>>,
    },
    /// Something could not be read or written. The simulation carries on
    /// and tells the players.
    Failed {
        reason: String,
    },
}

/// A lazily loaded record has arrived. `value` is `None` if the store does
/// not have it after all.
#[derive(Message)]
pub struct Loaded {
    pub key: String,
    pub value: Option<Vec<u8>>,
}

/// The simulation's side of the store. See the [module](self).
#[derive(Resource, Default)]
pub struct Archive {
    enabled: bool,
    due: bool,
    lazy: Vec<&'static str>,
    /// Records read before the first tick and not yet taken.
    records: BTreeMap<String, Vec<u8>>,
    /// Keys of lazy records the store holds, until their owner takes them.
    listed: Vec<String>,
    writes: Vec<(String, Option<Vec<u8>>)>,
    requests: Vec<String>,
}

impl Archive {
    /// Whether there is a store at all. Without one, nothing is ever due
    /// and nothing put is kept.
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    /// Whether this is a tick on which changes are written out.
    pub fn due(&self) -> bool {
        self.due
    }

    /// Declares that records under `prefix` are loaded on request rather
    /// than before the first tick.
    pub fn lazy(&mut self, prefix: &'static str) {
        self.lazy.push(prefix);
    }

    /// Takes a record read at start, if there is one and it has the
    /// expected version.
    pub fn take<T: DeserializeOwned>(&mut self, key: &str, version: u8) -> Option<T> {
        decode(&self.records.remove(key)?, version)
    }

    /// Takes every record read at start whose key begins with `prefix`, as
    /// `(rest of the key, value)`. Records of another version are dropped.
    pub fn take_all<T: DeserializeOwned>(&mut self, prefix: &str, version: u8) -> Vec<(String, T)> {
        let keys: Vec<String> = self.records.range(prefix.to_string()..).map(|(key, _)| key.clone()).collect();
        keys.into_iter()
            .take_while(|key| key.starts_with(prefix))
            .filter_map(|key| {
                let value = decode(&self.records.remove(&key)?, version)?;
                Some((key[prefix.len()..].to_string(), value))
            })
            .collect()
    }

    /// Takes the keys of the lazy records under `prefix` that the store
    /// held at start, without the prefix.
    pub fn take_listed(&mut self, prefix: &str) -> Vec<String> {
        let (mine, rest) = std::mem::take(&mut self.listed).into_iter().partition(|key| key.starts_with(prefix));
        self.listed = rest;
        mine.into_iter().map(|key: String| key[prefix.len()..].to_string()).collect()
    }

    /// Asks for a lazy record. It arrives as a [`Loaded`] message.
    pub fn request(&mut self, key: String) {
        if self.enabled {
            self.requests.push(key);
        }
    }

    /// Writes a record with this tick's save.
    pub fn put<T: Serialize>(&mut self, key: String, version: u8, value: &T) {
        if self.enabled {
            self.writes.push((key, Some(encode(version, value))));
        }
    }

    /// Removes a record with this tick's save.
    pub fn delete(&mut self, key: String) {
        if self.enabled {
            self.writes.push((key, None));
        }
    }

    pub(crate) fn enable(&mut self) {
        self.enabled = true;
    }

    pub(crate) fn set_due(&mut self, due: bool) {
        self.due = due && self.enabled;
    }

    /// Sorts the keys the store listed into those to read now, which are
    /// returned, and the lazy ones.
    pub(crate) fn sort_keys(&mut self, keys: Vec<String>) -> Vec<String> {
        let lazy = &self.lazy;
        let (later, now) = keys.into_iter().partition(|key| lazy.iter().any(|prefix| key.starts_with(prefix)));
        self.listed = later;
        now
    }

    pub(crate) fn restore(&mut self, key: String, value: Vec<u8>) {
        self.records.insert(key, value);
    }

    pub(crate) fn drain(&mut self) -> (Vec<(String, Option<Vec<u8>>)>, Vec<String>) {
        (std::mem::take(&mut self.writes), std::mem::take(&mut self.requests))
    }
}

/// A record as stored: a version byte, then the value.
pub fn encode<T: Serialize>(version: u8, value: &T) -> Vec<u8> {
    let mut bytes = vec![version];
    bytes.extend(rve_protocol::encode(value));
    bytes
}

/// Reads a record written by [`encode`]. `None` if it is of another
/// version or damaged: a record nobody can read is treated as absent.
pub fn decode<T: DeserializeOwned>(bytes: &[u8], version: u8) -> Option<T> {
    let (first, rest) = bytes.split_first()?;
    (*first == version).then(|| rve_protocol::decode(rest).ok())?
}

pub fn install(app: &mut App) {
    app.world.init_resource::<Archive>();
    app.add_message::<Loaded>();
}

/// The contents of a [`MemoryStore`]. Clones share the same records, so a
/// test can open a second simulation on what the first one saved.
#[derive(Clone, Default)]
pub struct Shelf(Rc<RefCell<BTreeMap<String, Vec<u8>>>>);

impl Shelf {
    pub fn keys(&self) -> Vec<String> {
        self.0.borrow().keys().cloned().collect()
    }

    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.0.borrow().get(key).cloned()
    }

    pub fn set(&self, key: &str, value: Vec<u8>) {
        self.0.borrow_mut().insert(key.to_string(), value);
    }

    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }
}

/// A store that keeps its records in memory.
pub struct MemoryStore {
    pub shelf: Shelf,
    pub reply: Addr<StoreReply>,
}

impl Actor for MemoryStore {
    type Msg = StoreMsg;

    fn handle(&mut self, msg: StoreMsg, _cx: &mut Context<'_, StoreMsg>) {
        match msg {
            StoreMsg::List => self.reply.send(StoreReply::Keys(self.shelf.keys())),
            StoreMsg::Load { key } => {
                let value = self.shelf.get(&key);
                self.reply.send(StoreReply::Loaded { key, value });
            }
            StoreMsg::Write { records } => {
                let mut shelf = self.shelf.0.borrow_mut();
                for (key, value) in records {
                    match value {
                        Some(value) => shelf.insert(key, value),
                        None => shelf.remove(&key),
                    };
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_carry_a_version() {
        let bytes = encode(3, &(7u32, String::from("seven")));
        assert_eq!(decode::<(u32, String)>(&bytes, 3), Some((7, "seven".into())));
        assert_eq!(decode::<(u32, String)>(&bytes, 4), None);
        assert_eq!(decode::<(u32, String)>(&[], 3), None);
        assert_eq!(decode::<(u32, String)>(&[3, 0xff], 3), None);
    }

    #[test]
    fn subsystems_take_what_is_theirs() {
        let mut archive = Archive::default();
        archive.lazy("chunk/");
        let keys = ["chunk/0/0/0", "machine/2", "machine/10", "mod/tnt", "chunk/1/0/0"].map(String::from).to_vec();
        assert_eq!(archive.sort_keys(keys), ["machine/2", "machine/10", "mod/tnt"]);
        archive.restore("machine/2".into(), encode(1, &2u8));
        archive.restore("machine/10".into(), encode(1, &10u8));
        archive.restore("machine/old".into(), encode(0, &0u8));
        archive.restore("mod/tnt".into(), encode(1, &99u8));

        assert_eq!(archive.take_listed("chunk/"), ["0/0/0", "1/0/0"]);
        assert!(archive.take_listed("chunk/").is_empty());
        assert_eq!(archive.take_all::<u8>("machine/", 1), [("10".to_string(), 10), ("2".to_string(), 2)]);
        assert!(archive.take_all::<u8>("machine/", 1).is_empty());
        assert_eq!(archive.take::<u8>("mod/tnt", 1), Some(99));
        assert_eq!(archive.take::<u8>("mod/tnt", 1), None);
    }

    #[test]
    fn without_a_store_nothing_is_kept() {
        let mut archive = Archive::default();
        archive.set_due(true);
        assert!(!archive.due());
        archive.put("a".into(), 1, &1u8);
        archive.request("b".into());
        assert_eq!(archive.drain(), (vec![], vec![]));

        archive.enable();
        archive.put("a".into(), 1, &1u8);
        archive.delete("c".into());
        archive.request("b".into());
        assert_eq!(archive.drain(), (vec![("a".into(), Some(vec![1, 1])), ("c".into(), None)], vec!["b".to_string()]));
    }
}
