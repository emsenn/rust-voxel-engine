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
    pub const GRAVEL: BlockId = BlockId(9);
    pub const CLAY: BlockId = BlockId(10);
    pub const DRY_GRASS: BlockId = BlockId(11);
    // Rock, from the youngest layer to the oldest.
    pub const LIMESTONE: BlockId = BlockId(12);
    pub const SHALE: BlockId = BlockId(13);
    pub const SLATE: BlockId = BlockId(14);
    pub const MARBLE: BlockId = BlockId(15);
    pub const GRANITE: BlockId = BlockId(16);
    pub const BASALT: BlockId = BlockId(17);
    pub const COAL_ORE: BlockId = BlockId(18);
    pub const COPPER_ORE: BlockId = BlockId(19);
    pub const TIN_ORE: BlockId = BlockId(20);
    pub const IRON_ORE: BlockId = BlockId(21);
    /// In-game computers. The simulation runs a machine for each.
    pub const COMPUTER: BlockId = BlockId(22);
    pub const TURTLE: BlockId = BlockId(23);

    /// The kinds of rock the world is made of.
    pub const ROCKS: [BlockId; 6] = [LIMESTONE, SHALE, SLATE, MARBLE, GRANITE, BASALT];
    pub const ORES: [BlockId; 4] = [COAL_ORE, COPPER_ORE, TIN_ORE, IRON_ORE];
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
        // Hardness is the time a machine takes to dig the block, in ticks.
        let (soft, firm, hard) = (4, 14, 22);
        let defs = vec![
            BlockDef::new("core:air", [0, 0, 0]).non_solid().hardness(0),
            BlockDef::new("core:stone", [128, 128, 132]).hardness(firm),
            BlockDef::new("core:dirt", [121, 85, 58]).hardness(soft),
            BlockDef::new("core:grass", [106, 110, 62]).top([96, 160, 68]).hardness(soft),
            BlockDef::new("core:sand", [218, 203, 148]).hardness(3).falls(),
            BlockDef::new("core:water", [52, 106, 196]).non_solid().hardness(0),
            BlockDef::new("core:log", [102, 76, 46]).top([156, 126, 80]).hardness(8),
            BlockDef::new("core:leaves", [58, 128, 50]).hardness(1),
            BlockDef::new("core:snow", [236, 240, 244]).hardness(2),
            BlockDef::new("core:gravel", [134, 126, 118]).hardness(soft).falls(),
            BlockDef::new("core:clay", [158, 164, 176]).hardness(5),
            BlockDef::new("core:dry_grass", [128, 104, 62]).top([176, 160, 84]).hardness(soft),
            BlockDef::new("core:limestone", [176, 168, 146]).hardness(firm),
            BlockDef::new("core:shale", [92, 88, 92]).hardness(firm),
            BlockDef::new("core:slate", [72, 82, 96]).hardness(18),
            BlockDef::new("core:marble", [214, 212, 206]).hardness(18),
            BlockDef::new("core:granite", [156, 118, 108]).hardness(hard),
            BlockDef::new("core:basalt", [58, 58, 64]).hardness(hard),
            BlockDef::new("core:coal_ore", [38, 36, 38]).hardness(16),
            BlockDef::new("core:copper_ore", [176, 108, 62]).hardness(18),
            BlockDef::new("core:tin_ore", [186, 190, 196]).hardness(18),
            BlockDef::new("core:iron_ore", [148, 84, 64]).hardness(hard),
            BlockDef::new("core:computer", [66, 72, 84]).top([36, 44, 52]).interactive().hardness(6),
            BlockDef::new("core:turtle", [206, 158, 52]).top([142, 104, 34]).interactive().hardness(6),
        ];
        Self::from_defs(defs)
    }

    /// Rebuilds a registry from the table sent over the wire.
    pub fn from_defs(defs: Vec<BlockDef>) -> Self {
        let by_name = defs.iter().enumerate().map(|(i, d)| (d.name.clone(), BlockId(i as u16))).collect();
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
