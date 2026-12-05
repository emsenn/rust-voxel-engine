//! What a mod says about itself before any of its code runs.
//!
//! A mod carries a manifest in a WebAssembly custom section named
//! [`SECTION`]. The engine reads it without instantiating the module, so it
//! knows who the mod is and what it asks for before it executes anything.
//!
//! The manifest is UTF-8 text, one `key = value` per line:
//!
//! ```text
//! id = tnt
//! version = 0.1.0
//! api = 2
//! name = TNT
//! description = A block that explodes two seconds after it is placed.
//! permissions = blocks world entities
//! ```
//!
//! | key | required | meaning |
//! |---|---|---|
//! | `id` | yes | The mod's identity and namespace: `[a-z][a-z0-9_]*`, at most 32 characters. Blocks it registers are named `<id>:…`, topics it publishes `<id>:…`. |
//! | `version` | yes | Free text; shown to players. |
//! | `api` | yes | Version of the binary interface the mod was built for ([`ABI_VERSION`](crate::modabi::ABI_VERSION)). |
//! | `name` | no | Display name. Defaults to the id. |
//! | `description` | no | One line. |
//! | `authors` | no | Free text. |
//! | `permissions` | no | Space-separated names from [`Permissions`]. |
//!
//! Blank lines and lines starting with `#` are ignored, as are keys the
//! engine does not know, so manifests can grow. When a key is given more
//! than once, the last one wins.

use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};
use serde::{Deserialize, Serialize};

/// Name of the custom section that holds the manifest.
pub const SECTION: &str = "rve.manifest";

const MAX_ID: usize = 32;
const MAX_VALUE: usize = 512;

/// The things a mod may be allowed to do beyond reading the world and
/// writing to the log.
///
/// A mod declares the permissions it wants in its manifest; the host decides
/// which of them to grant. Anything attempted without its permission is
/// refused and reported once.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub struct Permissions(pub u32);

impl Permissions {
    pub const NONE: Permissions = Permissions(0);
    /// Register block types.
    pub const BLOCKS: Permissions = Permissions(1);
    /// Change blocks in the world.
    pub const WORLD: Permissions = Permissions(1 << 1);
    /// Spawn entities.
    pub const ENTITIES: Permissions = Permissions(1 << 2);
    /// Show messages to players.
    pub const CHAT: Permissions = Permissions(1 << 3);
    /// List players and hear when they join and leave.
    pub const PLAYERS: Permissions = Permissions(1 << 4);
    /// Keep data between restarts.
    pub const STORAGE: Permissions = Permissions(1 << 5);
    /// Publish messages to other mods.
    pub const MESSAGES: Permissions = Permissions(1 << 6);
    /// Offer devices to in-game computers.
    pub const DEVICES: Permissions = Permissions(1 << 7);
    pub const ALL: Permissions = Permissions((1 << 8) - 1);

    const NAMES: [(&'static str, Permissions); 8] = [
        ("blocks", Self::BLOCKS),
        ("world", Self::WORLD),
        ("entities", Self::ENTITIES),
        ("chat", Self::CHAT),
        ("players", Self::PLAYERS),
        ("storage", Self::STORAGE),
        ("messages", Self::MESSAGES),
        ("devices", Self::DEVICES),
    ];

    pub fn contains(self, other: Permissions) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn intersection(self, other: Permissions) -> Permissions {
        Permissions(self.0 & other.0)
    }

    /// The permission with this manifest name.
    pub fn named(name: &str) -> Option<Permissions> {
        Self::NAMES.iter().find(|(n, _)| *n == name).map(|(_, p)| *p)
    }

    /// Manifest names of the permissions in the set.
    pub fn names(self) -> Vec<&'static str> {
        Self::NAMES.iter().filter(|(_, p)| self.contains(*p)).map(|(n, _)| *n).collect()
    }

    /// Parses a space-separated list of names.
    pub fn parse(list: &str) -> Result<Permissions, String> {
        list.split_whitespace().try_fold(Permissions::NONE, |set, name| {
            Self::named(name).map(|p| set | p).ok_or_else(|| format!("unknown permission \"{name}\""))
        })
    }
}

impl core::ops::BitOr for Permissions {
    type Output = Permissions;
    fn bitor(self, rhs: Permissions) -> Permissions {
        Permissions(self.0 | rhs.0)
    }
}

impl core::ops::BitOrAssign for Permissions {
    fn bitor_assign(&mut self, rhs: Permissions) {
        self.0 |= rhs.0;
    }
}

/// A parsed manifest. See the [module documentation](self) for the format.
#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub id: String,
    pub version: String,
    /// The interface version the mod was built for.
    pub api: u32,
    pub name: String,
    pub description: String,
    pub authors: String,
    /// What the mod asks for.
    pub permissions: Permissions,
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Manifest, String> {
        let (mut id, mut version, mut api) = (None, None, None);
        let (mut name, mut description, mut authors) = (None, String::new(), String::new());
        let mut permissions = Permissions::NONE;
        for (number, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(format!("line {}: expected `key = value`", number + 1));
            };
            let (key, value) = (key.trim(), value.trim());
            if value.len() > MAX_VALUE {
                return Err(format!("`{key}` is longer than {MAX_VALUE} bytes"));
            }
            match key {
                "id" => id = Some(value.to_string()),
                "version" => version = Some(value.to_string()),
                "api" => api = Some(value.parse::<u32>().map_err(|_| "`api` must be a number".to_string())?),
                "name" => name = Some(value.to_string()),
                "description" => description = value.to_string(),
                "authors" => authors = value.to_string(),
                "permissions" => permissions = Permissions::parse(value)?,
                _ => {}
            }
        }
        let id = id.ok_or("`id` is missing")?;
        if !is_valid_id(&id) {
            return Err(format!("`id` must match [a-z][a-z0-9_]* and be at most {MAX_ID} characters"));
        }
        if id == "core" {
            return Err("the id \"core\" belongs to the engine".into());
        }
        let version = version.filter(|v| !v.is_empty()).ok_or("`version` is missing")?;
        let api = api.ok_or("`api` is missing")?;
        let name = name.filter(|n| !n.is_empty()).unwrap_or_else(|| id.clone());
        Ok(Manifest { id, version, api, name, description, authors, permissions })
    }
}

/// Whether `id` can name a mod.
pub fn is_valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    id.len() <= MAX_ID
        && bytes.next().is_some_and(|b| b.is_ascii_lowercase())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_full_manifest() {
        let manifest = Manifest::parse(
            "# a comment\n\nid = tnt\nversion=0.1.0\napi = 2\nname = TNT\ndescription = Goes bang = loudly.\n\
             permissions = blocks  world entities\nfuture_key = whatever\n",
        )
        .unwrap();
        assert_eq!(manifest.id, "tnt");
        assert_eq!(manifest.version, "0.1.0");
        assert_eq!(manifest.api, 2);
        assert_eq!(manifest.name, "TNT");
        assert_eq!(manifest.description, "Goes bang = loudly.");
        assert_eq!(manifest.permissions, Permissions::BLOCKS | Permissions::WORLD | Permissions::ENTITIES);
        assert_eq!(manifest.permissions.names(), ["blocks", "world", "entities"]);
    }

    #[test]
    fn defaults_and_last_key_wins() {
        let manifest = Manifest::parse("id = a\nversion = 1\nversion = 2\napi = 2").unwrap();
        assert_eq!((manifest.name.as_str(), manifest.version.as_str()), ("a", "2"));
        assert_eq!(manifest.permissions, Permissions::NONE);
    }

    #[test]
    fn rejects_what_it_should() {
        for (text, why) in [
            ("version = 1\napi = 2", "`id` is missing"),
            ("id = a\napi = 2", "`version` is missing"),
            ("id = a\nversion = 1", "`api` is missing"),
            ("id = a\nversion = 1\napi = two", "number"),
            ("id = Tnt\nversion = 1\napi = 2", "must match"),
            ("id = 9lives\nversion = 1\napi = 2", "must match"),
            ("id = core\nversion = 1\napi = 2", "belongs to the engine"),
            ("id = a\nversion = 1\napi = 2\npermissions = world root", "unknown permission \"root\""),
            ("id = a\nversion = 1\napi = 2\njust some words", "line 4"),
        ] {
            let error = Manifest::parse(text).unwrap_err();
            assert!(error.contains(why), "{text:?} gave {error:?}");
        }
        assert!(!is_valid_id(&"a".repeat(33)));
        assert!(is_valid_id(&"a".repeat(32)));
    }
}
