use rustc_hash::FxHashMap;
use rve_protocol::{BlockDef, BlockId};

/// Blocks the engine itself provides. Their ids are fixed because the world
/// generator runs in its own actor, without access to the registry.
pub mod core {
    use rve_protocol::BlockId;

    pub const AIR: BlockId = BlockId(0);
    pub const STONE: BlockId = BlockId(1);
    pub const DIRT: BlockId = BlockId(2);
    pub const GRASS: BlockId = BlockId(3);
    pub const SAND: BlockId = BlockId(4);
    pub const WATER: BlockId = BlockId(5);
    pub const LOG: BlockId = BlockId(6);
    pub const LEAVES: BlockId = BlockId(7);
    pub const SNOW: BlockId = BlockId(8);
}

/// The table of block types, indexed by [`BlockId`].
#[derive(Clone, Debug)]
pub struct BlockRegistry {
    defs: Vec<BlockDef>,
    by_name: FxHashMap<String, BlockId>,
}

impl Default for BlockRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl BlockRegistry {
    /// A registry holding the [`core`] blocks.
    pub fn new() -> Self {
        let defs = vec![
            BlockDef::new("core:air", [0, 0, 0]).non_solid(),
            BlockDef::new("core:stone", [128, 128, 132]),
            BlockDef::new("core:dirt", [121, 85, 58]),
            BlockDef::new("core:grass", [106, 110, 62]).top([96, 160, 68]),
            BlockDef::new("core:sand", [218, 203, 148]),
            BlockDef::new("core:water", [52, 106, 196]).non_solid(),
            BlockDef::new("core:log", [102, 76, 46]).top([156, 126, 80]),
            BlockDef::new("core:leaves", [58, 128, 50]),
            BlockDef::new("core:snow", [236, 240, 244]),
        ];
        Self::from_defs(defs)
    }

    /// Rebuilds a registry from the table sent over the wire.
    pub fn from_defs(defs: Vec<BlockDef>) -> Self {
        let by_name =
            defs.iter().enumerate().map(|(i, d)| (d.name.clone(), BlockId(i as u16))).collect();
        Self { defs, by_name }
    }

    /// Adds a block type, or replaces the definition of an existing name so
    /// that a reloaded mod keeps its ids. Returns `None` when the table is
    /// full.
    pub fn register(&mut self, def: BlockDef) -> Option<BlockId> {
        if let Some(&id) = self.by_name.get(&def.name) {
            // Air must stay air: the engine relies on id 0 being empty.
            if !id.is_air() {
                self.defs[id.0 as usize] = def;
            }
            return Some(id);
        }
        let id = BlockId(u16::try_from(self.defs.len()).ok()?);
        self.by_name.insert(def.name.clone(), id);
        self.defs.push(def);
        Some(id)
    }

    pub fn get(&self, id: BlockId) -> Option<&BlockDef> {
        self.defs.get(id.0 as usize)
    }

    pub fn id(&self, name: &str) -> Option<BlockId> {
        self.by_name.get(name).copied()
    }

    pub fn contains(&self, id: BlockId) -> bool {
        (id.0 as usize) < self.defs.len()
    }

    pub fn is_solid(&self, id: BlockId) -> bool {
        self.get(id).is_some_and(|d| d.solid)
    }

    pub fn defs(&self) -> &[BlockDef] {
        &self.defs
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn core_ids_match_the_table() {
        let reg = BlockRegistry::new();
        assert_eq!(reg.id("core:air"), Some(core::AIR));
        assert_eq!(reg.id("core:stone"), Some(core::STONE));
        assert_eq!(reg.id("core:water"), Some(core::WATER));
        assert_eq!(reg.id("core:snow"), Some(core::SNOW));
        assert!(!reg.is_solid(core::AIR));
        assert!(!reg.is_solid(core::WATER));
        assert!(reg.is_solid(core::LEAVES));
    }

    #[test]
    fn registering_a_known_name_keeps_its_id() {
        let mut reg = BlockRegistry::new();
        let a = reg.register(BlockDef::new("m:lamp", [1, 2, 3])).unwrap();
        let b = reg.register(BlockDef::new("m:lamp", [9, 9, 9]).glow()).unwrap();
        assert_eq!(a, b);
        assert_eq!(reg.get(a).unwrap().color, [9, 9, 9]);
        let wire = BlockRegistry::from_defs(reg.defs().to_vec());
        assert_eq!(wire.id("m:lamp"), Some(a));
    }
}
