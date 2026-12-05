//! Launch pads that fire rockets which burst into coloured sparks.
//!
//! Shows the entity side of the mod interface (spawning, tagging, and
//! reacting when an entity's lifetime runs out) and the two ways a mod
//! keeps going without polling every tick: timers, and storage that
//! outlives a reload.

use rve_mod::prelude::*;

/// Ticks between launches from one pad.
const INTERVAL: u32 = 50;
/// Ticks between attempts to build the demo pads while terrain loads.
const DEMO_RETRY: u32 = 10;
/// Timer token of the demo builder. Pads use the tokens above it.
const DEMO: u64 = 0;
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
    /// Each pad with the token of the timer that fires it.
    pads: Vec<(u64, BlockPos)>,
    next_token: u64,
    rng: Rng,
}

impl Mod for Fireworks {
    fn start(&mut self, host: &mut Host, _reason: StartReason) {
        let launcher = BlockDef::new("fireworks:launcher", [176, 52, 52]).top([240, 196, 80]);
        self.launcher = host.register_block(launcher).expect("register launcher");
        self.sparks = COLORS
            .iter()
            .map(|(name, color)| host.register_block(BlockDef::new(*name, *color).glow()).expect("register spark"))
            .collect();
        host.watch(self.launcher);
        host.subscribe(Topics::ENTITIES);

        // Pads placed before a reload or a crash are still in the world.
        for pos in host.load::<Vec<BlockPos>>("pads").unwrap_or_default() {
            if host.block(pos) == self.launcher {
                self.add_pad(host, pos);
            }
        }
        if host.load::<bool>("demo_built") != Some(true) {
            host.after(1, DEMO);
        }
        host.log("ready: place a launcher to start a show");
    }

    fn timer(&mut self, host: &mut Host, token: u64) {
        if token == DEMO {
            return self.build_demo(host);
        }
        // A pad that was removed leaves a timer behind; it ends here.
        let Some((_, pad)) = self.pads.iter().find(|(pad, _)| *pad == token) else { return };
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
        host.after(INTERVAL, token);
    }

    fn block_changed(&mut self, host: &mut Host, change: BlockChange) {
        if change.old == self.launcher {
            self.pads.retain(|(_, pad)| *pad != change.pos);
            self.save_pads(host);
        }
        if change.new == self.launcher && !self.pads.iter().any(|(_, pad)| *pad == change.pos) {
            self.add_pad(host, change.pos);
            self.save_pads(host);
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
    fn add_pad(&mut self, host: &mut Host, pos: BlockPos) {
        self.next_token += 1;
        self.pads.push((self.next_token, pos));
        // Stagger the pads so they do not all fire on the same tick.
        host.after(5 + (self.next_token as u32 * 17) % INTERVAL, self.next_token);
    }

    fn save_pads(&self, host: &mut Host) {
        host.save("pads", &self.pads.iter().map(|(_, pad)| *pad).collect::<Vec<_>>());
    }

    /// Puts three pads on the ground in front of the first player, so there
    /// is something to see right away. Tries again later while there is no
    /// player or the terrain there has not loaded.
    fn build_demo(&mut self, host: &mut Host) {
        let Some(player) = host.players().into_iter().next() else { return host.after(DEMO_RETRY, DEMO) };
        let here = BlockPos::containing(player.pos);
        let spots = [(-7, -22), (0, -26), (7, -22)].map(|(dx, dz)| (here.x + dx, here.z + dz));
        let heights = spots.map(|(x, z)| host.surface_height(x, z));
        if heights.iter().any(Option::is_none) {
            return host.after(DEMO_RETRY, DEMO);
        }
        for ((x, z), height) in spots.into_iter().zip(heights) {
            host.set_block(BlockPos::new(x, height.unwrap() + 1, z), self.launcher);
        }
        host.save("demo_built", &true);
    }
}

rve_mod::export! {
    mod: Fireworks,
    id: "fireworks",
    name: "Fireworks",
    description: "Launch pads that fire rockets which burst into coloured sparks.",
    permissions: "blocks world entities players storage",
}
