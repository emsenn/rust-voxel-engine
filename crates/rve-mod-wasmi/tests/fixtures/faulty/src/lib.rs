use rve_mod::prelude::*;

#[derive(Default)]
struct Faulty {
    ticks: u32,
}

impl Mod for Faulty {
    fn init(&mut self, host: &mut Host) {
        host.subscribe(Topics::TICK);
        host.announce("faulty started");
    }

    fn tick(&mut self, host: &mut Host, _tick: u64) {
        self.ticks += 1;
        if self.ticks == 3 {
            host.announce("about to fail");
            panic!("third tick is unlucky");
        }
    }
}

rve_mod::export!(Faulty);
