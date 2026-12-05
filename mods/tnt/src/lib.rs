//! Two explosives: TNT, which goes off a moment after it is placed, and a
//! charge, which waits to be fired by an in-game computer.
//!
//! Shows the world side of the mod interface: watching one block type,
//! timers, reading blocks, editing many of them at once, and offering a
//! device. A machine standing against a charge sees it on its bus:
//!
//! ```lisp
//! (device/call "north" :fire 40)   ; two seconds to get clear
//! ```

use rve_mod::prelude::*;

const FUSE_TICKS: u32 = 40;
const CHAIN_TICKS: u32 = 4;
const RADIUS: i32 = 4;

#[derive(Default)]
struct Tnt {
    tnt: BlockId,
    charge: BlockId,
    /// Lit charges, each with the token of the timer that sets it off.
    fuses: Vec<(u64, BlockPos)>,
    next_token: u64,
    rng: Rng,
}

impl Mod for Tnt {
    fn start(&mut self, host: &mut Host, _reason: StartReason) {
        let def = BlockDef::new("tnt:tnt", [198, 48, 40]).top([232, 226, 210]);
        self.tnt = host.register_block(def).expect("register tnt");
        // Only changes that involve TNT are of interest, not every block
        // edit in the world.
        host.watch(self.tnt);

        let def = BlockDef::new("tnt:charge", [112, 46, 42]).top([74, 76, 84]);
        self.charge = host.register_block(def).expect("register charge");
        host.register_device(
            self.charge,
            "charge",
            "An explosive charge. It waits for a machine to fire it.",
            &[
                ("fire", "(ticks) Fires after a delay; 20 ticks if none is given."),
                ("armed?", "True if the charge is counting down."),
            ],
        )
        .expect("register the charge as a device");
        host.log("ready: place TNT and stand back, or wire a charge to a computer");
    }

    fn device_call(&mut self, host: &mut Host, request: DeviceRequest) -> Result<Datum, String> {
        match request.method.as_str() {
            "fire" => {
                let delay = match request.args.first() {
                    None | Some(Datum::Nil) => 20,
                    Some(delay) => delay.as_int().ok_or("the delay is a number of ticks")?.clamp(1, 1200),
                };
                self.light(host, request.pos, delay as u32);
                Ok(Datum::Int(delay))
            }
            "armed?" => Ok(Datum::Bool(self.fuses.iter().any(|(_, lit)| *lit == request.pos))),
            other => Err(format!("a charge cannot {other}")),
        }
    }

    fn block_changed(&mut self, host: &mut Host, change: BlockChange) {
        if change.new == self.tnt {
            self.light(host, change.pos, FUSE_TICKS);
        }
    }

    fn timer(&mut self, host: &mut Host, token: u64) {
        let Some(index) = self.fuses.iter().position(|(lit, _)| *lit == token) else { return };
        let (_, pos) = self.fuses.swap_remove(index);
        // Someone may have dug the charge out before it went off.
        if [self.tnt, self.charge].contains(&host.block(pos)) {
            self.explode(host, pos);
        }
    }
}

impl Tnt {
    fn light(&mut self, host: &mut Host, pos: BlockPos, delay: u32) {
        if !self.fuses.iter().any(|(_, lit)| *lit == pos) {
            self.next_token += 1;
            self.fuses.push((self.next_token, pos));
            host.after(delay, self.next_token);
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
                    if block == self.tnt || block == self.charge {
                        // Neighbouring charges go off in a chain rather
                        // than vanishing.
                        self.light(host, pos, CHAIN_TICKS);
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

rve_mod::export! {
    mod: Tnt,
    id: "tnt",
    name: "TNT",
    description: "TNT that explodes two seconds after it is placed, and charges that computers fire.",
    permissions: "blocks world entities devices",
}
