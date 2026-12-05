use rve_mod::prelude::*;

#[derive(Default)]
struct Faulty {
    ticks: u32,
}

impl Mod for Faulty {
    fn start(&mut self, host: &mut Host, _reason: StartReason) {
        // Counts how often the mod has been started, across crashes.
        let life = host.load::<u32>("lives").unwrap_or(0) + 1;
        host.save("lives", &life);
        host.subscribe(Topics::TICK);
        host.announce(format!("faulty started, life {life}"));
    }

    fn tick(&mut self, host: &mut Host, _tick: u64) {
        self.ticks += 1;
        if self.ticks == 3 {
            // Neither of these may take effect.
            host.announce("about to fail");
            host.save("lives", &1000u32);
            panic!("third tick is unlucky");
        }
    }
}

rve_mod::export! {
    mod: Faulty,
    id: "faulty",
    description: "Panics on its third tick, to exercise crash reporting and restarts.",
    permissions: "chat storage",
}
