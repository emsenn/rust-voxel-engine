//! Launch pads that fire rockets which burst into coloured sparks.
//!
//! Shows the entity side of the mod interface: spawning, tagging, and
//! reacting when an entity's lifetime runs out.

use rve_mod::prelude::*;

/// Ticks between launches from one pad.
const INTERVAL: u64 = 50;
/// Tag of a rocket of colour `n` is `ROCKET + n`; sparks carry no tag of note.
const ROCKET: u32 = 100;
const SPARK: u32 = 1;

const COLORS: [(&str, [u8; 3]); 5] = [
    ("fireworks:spark_red", [255, 84, 72]),
    ("fireworks:spark_gold", [255, 208, 64]),
    ("fireworks:spark_green", [96, 240, 120]),
    ("fireworks:spark_blue", [90, 170, 255]),
    ("fireworks:spark_violet", [214, 120, 255]),
];

#[derive(Default)]
struct Fireworks {
    launcher: BlockId,
    sparks: Vec<BlockId>,
    pads: Vec<BlockPos>,
    built_demo: bool,
    rng: Rng,
}

impl Mod for Fireworks {
    fn init(&mut self, host: &mut Host) {
        let launcher = BlockDef::new("fireworks:launcher", [176, 52, 52]).top([240, 196, 80]);
        self.launcher = host.register_block(launcher).expect("register launcher");
        self.sparks = COLORS
            .iter()
            .map(|(name, color)| host.register_block(BlockDef::new(*name, *color).glow()).expect("register spark"))
            .collect();
        host.subscribe(Topics::TICK | Topics::BLOCKS | Topics::ENTITIES);
        host.log("ready: place a launcher to start a show");
    }

    fn tick(&mut self, host: &mut Host, tick: u64) {
        if !self.built_demo {
            self.build_demo(host);
        }
        for (index, pad) in self.pads.iter().enumerate() {
            // Stagger the pads so they do not all fire on the same tick.
            if !(tick + index as u64 * 17).is_multiple_of(INTERVAL) {
                continue;
            }
            let color = self.rng.below(self.sparks.len() as u32);
            let top = pad.offset(0, 1, 0).center();
            host.spawn(SpawnEntity {
                pos: [top[0], top[1] + 0.2, top[2]],
                vel: [self.rng.range(-2.5, 2.5), self.rng.range(26.0, 34.0), self.rng.range(-2.5, 2.5)],
                block: self.sparks[color as usize],
                scale: 0.35,
                gravity: 18.0,
                lifetime: self.rng.range(22.0, 30.0) as u32,
                tag: ROCKET + color,
            });
        }
    }

    fn block_changed(&mut self, _host: &mut Host, change: BlockChange) {
        if change.old == self.launcher {
            self.pads.retain(|pad| *pad != change.pos);
        }
        if change.new == self.launcher && !self.pads.contains(&change.pos) {
            self.pads.push(change.pos);
        }
    }

    fn entity_expired(&mut self, host: &mut Host, expired: Expired) {
        if expired.tag < ROCKET {
            return;
        }
        let block = self.sparks[(expired.tag - ROCKET) as usize % self.sparks.len()];
        for _ in 0..70 {
            let dir = self.rng.direction();
            let speed = self.rng.range(6.0, 13.0);
            host.spawn(SpawnEntity {
                pos: expired.pos,
                vel: [dir[0] * speed, dir[1] * speed + 3.0, dir[2] * speed],
                block,
                scale: self.rng.range(0.12, 0.26),
                gravity: 9.0,
                lifetime: self.rng.range(18.0, 34.0) as u32,
                tag: SPARK,
            });
        }
    }
}

impl Fireworks {
    /// Puts three pads on the ground in front of the first player, once the
    /// terrain there has loaded, so there is something to see right away.
    fn build_demo(&mut self, host: &mut Host) {
        let Some(player) = host.players().into_iter().next() else { return };
        let here = BlockPos::containing(player.pos);
        let spots = [(-7, -22), (0, -26), (7, -22)].map(|(dx, dz)| (here.x + dx, here.z + dz));
        let heights = spots.map(|(x, z)| host.surface_height(x, z));
        if heights.iter().any(Option::is_none) {
            return;
        }
        for ((x, z), height) in spots.into_iter().zip(heights) {
            host.set_block(BlockPos::new(x, height.unwrap() + 1, z), self.launcher);
        }
        self.built_demo = true;
    }
}

rve_mod::export!(Fireworks);
