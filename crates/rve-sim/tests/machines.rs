//! In-game computers, driven the way a player drives them: by placing a
//! block, using it, and typing at its terminal.

mod common;

use common::*;
use rve_protocol::{
    BlockDef, BlockId, BlockPos, Datum,
    client::{Action, ClientToSim, MachineInput, MachinePower, Screen, SimToClient},
    modabi::{MethodDoc, ModCall, ModCommand, ModEvent, ModReply},
};
use rve_sim::NoMods;
use rve_voxel::core;

/// A player standing over a spot of ground.
struct Player {
    harness: Harness,
    eye: [f32; 3],
    /// The top of the ground below the player.
    ground: BlockPos,
}

impl Player {
    fn new(runtime: impl rve_sim::ModRuntime + 'static) -> Player {
        let mut harness = Harness::new(runtime);
        let msgs = harness.settle();
        let (mut eye, target) = harness.look_down(spawn_point(&msgs));
        // Close enough to reach a few blocks into the ground.
        eye[1] = target.pos.y as f32 + 6.5;
        Player { harness, eye, ground: target.pos }
    }

    /// Clicks straight down from `dx` blocks east of where the player
    /// stands.
    fn click(&mut self, dx: f32, action: Action, sneak: bool) -> Vec<SimToClient> {
        let origin = [self.eye[0] + dx, self.eye[1], self.eye[2]];
        self.harness.send(ClientToSim::Interact { origin, dir: DOWN, action, sneak });
        self.harness.ticks(2)
    }

    fn place(&mut self, block: BlockId) {
        self.click(0.0, Action::Place(block), true);
    }

    /// What the player sees looking straight down.
    fn below(&mut self) -> (BlockPos, BlockId) {
        self.harness.send(ClientToSim::Pose { pos: self.eye, dir: DOWN });
        let target = last_snapshot(&self.harness.ticks(1)).target.expect("something below");
        (target.pos, target.block)
    }

    /// Uses whatever is below the player, `dx` blocks east, and returns the
    /// terminal that opens once the machine shows a prompt.
    fn open(&mut self, dx: f32) -> Terminal {
        let msgs = self.click(dx, Action::Place(core::DIRT), false);
        let machine = terminals(&msgs).last().expect("using a machine opens its terminal").0;
        let mut terminal = Terminal { machine, screen: terminals(&msgs).last().unwrap().1.clone() };
        terminal.wait(self, |screen| last_row(screen) == PROMPT);
        terminal
    }
}

/// What the shell shows when it is ready, in the root directory.
const PROMPT: &str = "/>";

struct Terminal {
    machine: u64,
    screen: Screen,
}

impl Terminal {
    fn send(&self, player: &Player, input: MachineInput) {
        player.harness.send(ClientToSim::Machine { machine: self.machine, input });
    }

    /// Ticks until the screen satisfies `done`.
    fn wait(&mut self, player: &mut Player, done: impl Fn(&Screen) -> bool) {
        for _ in 0..400 {
            if done(&self.screen) {
                return;
            }
            let msgs = player.harness.ticks(1);
            if let Some((_, screen)) = terminals(&msgs).last() {
                self.screen = (*screen).clone();
            }
        }
        panic!("the screen never got there:\n{}", rows(&self.screen).join("\n"));
    }

    /// Types a line at the prompt of a cleared screen and returns what it
    /// printed: the rows between the line and the next prompt.
    fn enter(&mut self, player: &mut Player, line: &str) -> String {
        self.type_line(player, "clear");
        self.wait(player, |screen| rows(screen) == [PROMPT]);
        self.type_line(player, line);
        self.wait(player, |screen| rows(screen).len() > 1 && last_row(screen) == PROMPT);
        let rows = rows(&self.screen);
        let echoed = (PROMPT.len() + 1 + line.len()).div_ceil(usize::from(self.screen.width));
        rows[echoed..rows.len() - 1].join("\n")
    }

    fn type_line(&self, player: &Player, line: &str) {
        self.send(player, MachineInput::Text(line.into()));
        self.send(player, MachineInput::Key("enter".into()));
    }
}

fn terminals(msgs: &[SimToClient]) -> Vec<(u64, &Screen)> {
    msgs.iter()
        .filter_map(|m| match m {
            SimToClient::Terminal { machine, screen } => Some((*machine, screen)),
            _ => None,
        })
        .collect()
}

fn closed(msgs: &[SimToClient]) -> Vec<u64> {
    msgs.iter()
        .filter_map(|m| match m {
            SimToClient::TerminalClosed { machine } => Some(*machine),
            _ => None,
        })
        .collect()
}

/// The rows of a screen down to the last one with anything on it.
fn rows(screen: &Screen) -> Vec<String> {
    let chars: Vec<char> = screen.text.chars().collect();
    assert_eq!(chars.len(), usize::from(screen.width) * usize::from(screen.height));
    assert_eq!(screen.colors.0.len(), chars.len());
    let mut rows: Vec<String> = chars
        .chunks(usize::from(screen.width))
        .map(|row| row.iter().collect::<String>().trim_end().to_string())
        .collect();
    while rows.last().is_some_and(|row| row.is_empty()) {
        rows.pop();
    }
    rows
}

fn last_row(screen: &Screen) -> String {
    rows(screen).last().cloned().unwrap_or_default()
}

#[test]
fn a_computer_is_a_block_with_a_lisp_machine_inside() {
    let mut player = Player::new(NoMods);
    player.place(core::COMPUTER);
    let here = player.ground.offset(0, 1, 0);
    assert_eq!(player.below(), (here, core::COMPUTER));
    assert_eq!(last_snapshot(&player.harness.ticks(1)).stats.machines, 1);

    let mut terminal = player.open(0.0);
    assert_eq!(terminal.screen.power, MachinePower::On);
    assert_eq!(terminal.screen.kind, "computer");
    assert_eq!(terminal.screen.cursor, Some((3, rows(&terminal.screen).len() as u16 - 1)));
    assert!(rows(&terminal.screen)[0].starts_with("Lodestone LM-1"));

    assert_eq!(terminal.enter(&mut player, "(reduce + 0 (map (fn [x] (* x x)) [1 2 3]))"), "14");
    assert_eq!(terminal.enter(&mut player, "(env/position)"), format!("[{} {} {}]", here.x, here.y, here.z));
    assert_eq!(terminal.enter(&mut player, "(:season (env/time))"), ":spring");
    let devices = terminal.enter(&mut player, "lsdev");
    assert!(devices.contains("env") && devices.contains("radio") && !devices.contains("turtle"), "{devices}");
    assert!(terminal.enter(&mut player, "help env").starts_with("ENV"));

    // Files survive a restart; a restart in safe mode skips the startup file.
    terminal.enter(&mut player, "(fs/write \"/startup.lisp\" \"(print :started)\")");
    terminal.send(&player, MachineInput::Boot { safe_mode: false });
    terminal.wait(&mut player, |screen| rows(screen).contains(&":started".to_string()) && last_row(screen) == PROMPT);
    terminal.send(&player, MachineInput::Boot { safe_mode: true });
    terminal.wait(&mut player, |screen| rows(screen).iter().any(|row| row.starts_with("Safe mode")));
    assert!(!rows(&terminal.screen).contains(&":started".to_string()));

    terminal.send(&player, MachineInput::Shutdown);
    terminal.wait(&mut player, |screen| screen.power == MachinePower::Off);
    assert_eq!(terminal.screen.cursor, None);

    // Closing the terminal stops the screen updates and the input.
    terminal.send(&player, MachineInput::Close);
    assert_eq!(closed(&player.harness.ticks(1)), [terminal.machine]);
    terminal.send(&player, MachineInput::Boot { safe_mode: false });
    assert!(terminals(&player.harness.ticks(5)).is_empty());

    // Using a machine that is off switches it on. Breaking it ends it.
    let terminal = player.open(0.0);
    let msgs = player.click(0.0, Action::Break, false);
    assert_eq!(closed(&msgs), [terminal.machine]);
    assert_eq!(last_snapshot(&player.harness.ticks(1)).stats.machines, 0);
    assert_eq!(player.below().0, player.ground);
}

#[test]
fn a_turtle_moves_digs_and_builds() {
    let mut player = Player::new(NoMods);
    let (_, soil) = player.below();
    player.place(core::TURTLE);
    let start = player.ground.offset(0, 1, 0);
    let mut terminal = player.open(0.0);
    assert_eq!(terminal.screen.kind, "turtle");
    assert!(terminal.enter(&mut player, "lsdev").contains("turtle"));

    // Digging takes as long as the block is hard, and fills the inventory.
    let registry = rve_voxel::BlockRegistry::new();
    let name = registry.get(soil).unwrap().name.clone();
    let hardness = registry.get(soil).unwrap().hardness;
    let took = terminal.enter(&mut player, "(let [t (now)] [(turtle/dig :down) (- (now) t)])");
    assert_eq!(took, format!("[\"{name}\" {hardness}]"));
    assert_eq!(terminal.enter(&mut player, "(turtle/inventory)"), format!("{{\"{name}\" 1}}"));
    assert_eq!(terminal.enter(&mut player, "(turtle/inspect :down)"), "");

    // It moves as a block: the world changes, and the terminal follows.
    assert_eq!(terminal.enter(&mut player, "(turtle/down)"), "true");
    assert_eq!(player.below(), (player.ground, core::TURTLE));
    assert_eq!(
        terminal.enter(&mut player, "(turtle/position)"),
        format!("[{} {} {}]", player.ground.x, player.ground.y, player.ground.z)
    );
    // Solid ground stops it.
    assert_eq!(terminal.enter(&mut player, "(turtle/down)"), "false");

    assert_eq!(terminal.enter(&mut player, &format!("(turtle/place \"{name}\" :up)")), "true");
    assert_eq!(player.below(), (start, soil));
    assert_eq!(terminal.enter(&mut player, "(turtle/inventory)"), "{}");
    let refused = terminal.enter(&mut player, &format!("(turtle/place \"{name}\" :up)"));
    assert!(refused.contains("none of that"), "{refused}");

    assert_eq!(terminal.enter(&mut player, "(turtle/right)"), ":east");
    assert_eq!(terminal.enter(&mut player, "(turtle/face :west)"), ":west");
    let scan = terminal.enter(&mut player, "(> (reduce + 0 (vals (turtle/scan))) 100)");
    assert_eq!(scan, "true");

    // Two processes cannot make it work twice as fast: actions queue.
    let took = terminal
        .enter(&mut player, "(let [t (now)] (monitor (spawn turtle/left)) (turtle/left) (receive :down) (- (now) t))");
    assert_eq!(took, "8");
}

#[test]
fn machines_talk_by_radio() {
    let mut player = Player::new(NoMods);
    player.place(core::COMPUTER);
    player.click(1.0, Action::Place(core::COMPUTER), true);
    assert_eq!(last_snapshot(&player.harness.ticks(1)).stats.machines, 2);

    let mut first = player.open(0.0);
    first.send(&player, MachineInput::Text("(do (radio/listen 5) (let [m (radio/receive 2000)] (map (fn [k] (get m k)) [:channel :from :distance :message])))".into()));
    first.send(&player, MachineInput::Key("enter".into()));
    player.harness.ticks(20);

    // Opening another terminal closes the first; its program carries on.
    let msgs = player.click(1.0, Action::Place(core::DIRT), false);
    assert_eq!(closed(&msgs), [first.machine]);
    let mut second = Terminal { machine: terminals(&msgs).last().unwrap().0, screen: terminals(&msgs)[0].1.clone() };
    assert_ne!(second.machine, first.machine);
    second.wait(&mut player, |screen| last_row(screen) == PROMPT);
    // Nobody hears a channel they have not opened, the sender least of all.
    assert_eq!(second.enter(&mut player, "(do (radio/listen 6) (radio/send 5 [:hello 1]) (radio/receive 5))"), "");

    let msgs = player.click(0.0, Action::Place(core::DIRT), false);
    first.screen = terminals(&msgs).last().unwrap().1.clone();
    first.wait(&mut player, |screen| last_row(screen) == PROMPT);
    let heard = rows(&first.screen);
    let heard = &heard[heard.len() - 2];
    assert_eq!(heard, &format!("[5 {} 1.0 [:hello 1]]", second.machine));
}

/// A mod whose block adds numbers for whatever computer stands against it.
fn adder() -> Handler {
    Box::new(|event, api| {
        match event {
            ModEvent::Start { .. } => {
                let ModReply::Block(block) = api.call(ModCall::RegisterBlock(BlockDef::new("adder:unit", [9, 9, 9])))
                else {
                    panic!("register");
                };
                let methods = vec![MethodDoc { name: "add".into(), doc: "Sums its arguments.".into() }];
                let device =
                    ModCall::RegisterDevice { block, kind: "adder".into(), doc: "Adds numbers.".into(), methods };
                assert_eq!(api.call(device), ModReply::Ok);
            }
            ModEvent::DeviceCall { call, method, args, .. } => {
                let result = match method.as_str() {
                    "add" => Ok(Datum::Int(args.iter().filter_map(Datum::as_int).sum())),
                    other => Err(format!("an adder cannot {other}")),
                };
                api.send(ModCommand::DeviceReply { call: *call, result });
            }
            _ => {}
        }
        Ok(())
    })
}

#[test]
fn a_machine_uses_the_mod_devices_it_stands_against() {
    let mut player = Player::new(Natives::default().with("adder", adder));
    player.harness.load("adder", "blocks devices");
    let unit = block_named(&player.harness.ticks(2), "adder:unit").expect("the mod registered its block");
    player.place(unit);
    player.place(core::COMPUTER);
    let mut terminal = player.open(0.0);

    assert!(terminal.enter(&mut player, "lsdev").contains("bottom       adder:adder"));
    assert_eq!(terminal.enter(&mut player, "(device/call \"bottom\" :add 2 40)"), "42");
    assert!(terminal.enter(&mut player, "(device/call \"bottom\" :fly)").contains("an adder cannot fly"));
    let page = terminal.enter(&mut player, "help bottom");
    assert!(page.contains("Adds numbers.") && page.contains("Sums its arguments."), "{page}");

    // The device goes when its mod does; the call fails instead of hanging.
    player.harness.send(ClientToSim::UnloadMod { id: "adder".into() });
    assert!(terminal.enter(&mut player, "(device/call \"bottom\" :add 1)").contains("no device named bottom"));
}

#[test]
fn loose_blocks_fall_when_their_footing_goes() {
    let mut player = Player::new(NoMods);
    // A turtle digs the ground out from under a stack of sand.
    player.place(core::TURTLE);
    let mut terminal = player.open(0.0);
    terminal.enter(&mut player, "(do (turtle/dig :down) (turtle/down) (turtle/dig :down) (turtle/down))");
    let hole = player.ground.offset(0, -1, 0);
    assert_eq!(player.below(), (hole, core::TURTLE));
    terminal.enter(&mut player, "(do (turtle/dig) (turtle/forward))");
    // The shaft is two deep and empty; the turtle waits beside its floor.
    player.place(core::DIRT);
    assert_eq!(player.below(), (hole, core::DIRT));
    player.place(core::SAND);
    player.place(core::GRAVEL);
    assert_eq!(player.below(), (hole.offset(0, 2, 0), core::GRAVEL));

    // The turtle comes back under the shaft's floor... which is solid
    // ground, so instead it digs the dirt from the side, one level up.
    assert_eq!(terminal.enter(&mut player, "(do (turtle/left) (turtle/left) (turtle/dig))"), "\"core:dirt\"");
    player.harness.ticks(4);
    // Sand and gravel have each dropped one block.
    assert_eq!(player.below(), (hole.offset(0, 1, 0), core::GRAVEL));
    assert_eq!(terminal.enter(&mut player, "(turtle/inspect)"), "\"core:sand\"");
}
