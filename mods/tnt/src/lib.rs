//! A block that explodes a moment after it is placed.
//!
//! Shows the world side of the mod interface: reacting to block changes,
//! reading blocks, and editing many of them at once.

use rve_mod::prelude::*;

const FUSE_TICKS: u64 = 40;
const CHAIN_TICKS: u64 = 4;
const RADIUS: i32 = 4;

#[derive(Default)]
struct Tnt {
    tnt: BlockId,
    /// Lit charges and the tick each goes off.
    fuses: Vec<(BlockPos, u64)>,
    now: u64,
    rng: Rng,
}

impl Mod for Tnt {
    fn init(&mut self, host: &mut Host) {
        let def = BlockDef::new("tnt:tnt", [198, 48, 40]).top([232, 226, 210]);
        self.tnt = host.register_block(def).expect("register tnt");
        host.subscribe(Topics::TICK | Topics::BLOCKS);
        host.log("ready: place TNT and stand back");
    }

    fn tick(&mut self, host: &mut Host, tick: u64) {
        self.now = tick;
        let (due, waiting) = std::mem::take(&mut self.fuses).into_iter().partition(|(_, at)| *at <= tick);
        self.fuses = waiting;
        for (pos, _) in due {
            // Someone may have dug the charge out before it went off.
            if host.block(pos) == self.tnt {
                self.explode(host, pos);
            }
        }
    }

    fn block_changed(&mut self, _host: &mut Host, change: BlockChange) {
        if change.new == self.tnt {
            self.light(change.pos, FUSE_TICKS);
        }
    }
}

impl Tnt {
    fn light(&mut self, pos: BlockPos, delay: u64) {
        if !self.fuses.iter().any(|(lit, _)| *lit == pos) {
            self.fuses.push((pos, self.now + delay));
        }
    }

    fn explode(&mut self, host: &mut Host, center: BlockPos) {
        host.set_block(center, BlockId::AIR);
        for dy in -RADIUS..=RADIUS {
            for dz in -RADIUS..=RADIUS {
                for dx in -RADIUS..=RADIUS {
                    let distance2 = dx * dx + dy * dy + dz * dz;
                    if distance2 == 0 || distance2 > RADIUS * RADIUS {
                        continue;
                    }
                    let pos = center.offset(dx, dy, dz);
                    let block = host.block(pos);
                    if block.is_air() {
                        continue;
                    }
                    if block == self.tnt {
                        // Neighbouring charges go off in a chain rather
                        // than vanishing.
                        self.light(pos, CHAIN_TICKS);
                        continue;
                    }
                    host.set_block(pos, BlockId::AIR);
                    // Throw some of the rubble outwards.
                    if self.rng.below(6) == 0 {
                        let out = [dx as f32, dy as f32, dz as f32];
                        let speed = self.rng.range(1.5, 4.0);
                        host.spawn(SpawnEntity {
                            pos: pos.center(),
                            vel: [out[0] * speed, out[1] * speed + 7.0, out[2] * speed],
                            block,
                            scale: self.rng.range(0.2, 0.45),
                            gravity: 22.0,
                            lifetime: self.rng.range(30.0, 70.0) as u32,
                            tag: 0,
                        });
                    }
                }
            }
        }
    }
}

rve_mod::export!(Tnt);
