//! A machine as its user meets it: through the keyboard and the screen.

use std::sync::Arc;

use rve_machine::{Bus, Config, Datum, DeviceDoc, DeviceInfo, Machine, NoBus, Power, Reply, standard_rom};

const BUDGET: u64 = 100_000;

struct Rig {
    machine: Machine,
    now: u64,
}

impl Rig {
    fn new() -> Rig {
        let mut rig = Rig { machine: Machine::new(Config::new(7, Arc::new(standard_rom()))), now: 0 };
        rig.machine.boot(0, false);
        rig.run(5);
        rig
    }

    fn run(&mut self, ticks: u64) {
        self.run_with(ticks, &mut NoBus);
    }

    fn run_with(&mut self, ticks: u64, bus: &mut dyn Bus) {
        for _ in 0..ticks {
            self.now += 1;
            self.machine.tick(self.now, bus, BUDGET);
        }
    }

    /// Types a line and presses enter.
    fn enter(&mut self, line: &str) {
        self.machine.text(line);
        self.machine.key("enter");
        self.run(3);
    }

    fn keys(&mut self, names: &[&str]) {
        for name in names {
            self.machine.key(name);
        }
        self.run(3);
    }

    fn screen(&self) -> String {
        self.machine.terminal().text()
    }

    /// The row above the prompt: the output of the last command.
    #[track_caller]
    fn last_output(&self) -> String {
        let screen = self.screen();
        let lines: Vec<&str> = screen.lines().collect();
        assert!(lines.last().is_some_and(|l| l.ends_with('>')), "no prompt at the bottom of:\n{screen}");
        lines[lines.len() - 2].to_string()
    }
}

#[test]
fn boots_to_a_prompt() {
    let rig = Rig::new();
    let screen = rig.screen();
    assert!(screen.starts_with("Lodestone LM-1   4096K memory   256K disk free   unit 7"), "{screen}");
    assert!(screen.ends_with("\n/>"), "{screen}");
    assert_eq!(rig.machine.power(), &Power::On);
    assert!(rig.machine.terminal().cursor_visible);
}

#[test]
fn the_prompt_evaluates_lisp_and_runs_commands() {
    let mut rig = Rig::new();
    rig.enter("(+ 1 2)");
    assert_eq!(rig.last_output(), "3");
    rig.enter("(defn square [x] (* x x))");
    rig.enter("(map square [1 2 3])");
    assert_eq!(rig.last_output(), "[1 4 9]");
    // A bare name with arguments is a command; the arguments are strings.
    rig.enter("print hello world");
    assert_eq!(rig.last_output(), "hello world");
    // A form may span lines.
    rig.enter("(str \"a\"");
    assert!(rig.screen().ends_with(".."));
    rig.enter("\"b\")");
    assert_eq!(rig.last_output(), "\"ab\"");
    rig.enter("(nope)");
    assert_eq!(rig.last_output(), "undefined: nope");
    rig.enter("nope");
    assert_eq!(rig.last_output(), "undefined: nope");
}

#[test]
fn the_line_editor_edits_and_remembers() {
    let mut rig = Rig::new();
    rig.machine.text("(+ 1 3)");
    rig.keys(&["left", "backspace"]);
    rig.machine.text("20");
    rig.keys(&["home", "delete"]);
    rig.machine.text("(");
    rig.keys(&["enter"]);
    assert_eq!(rig.last_output(), "21");
    rig.keys(&["up", "enter"]);
    let screen = rig.screen();
    assert!(screen.ends_with("/> (+ 1 20)\n21\n/> (+ 1 20)\n21\n/>"), "{screen}");
    // A line longer than the screen is wide wraps and still evaluates.
    let long = format!("(count \"{}\")", "x".repeat(100));
    rig.enter(&long);
    assert_eq!(rig.last_output(), "100");
}

#[test]
fn files_survive_a_reboot_and_memory_does_not() {
    let mut rig = Rig::new();
    rig.enter("(def kept 1)");
    rig.enter("(fs/write \"/notes/a.txt\" \"hello disk\")");
    rig.enter("mkdir /bin");
    rig.enter("(fs/write \"/bin/greet.lisp\" \"(defn greet [who] (print (str \\\"hi \\\" who)))\")");
    rig.enter("ls /");
    assert!(rig.screen().contains("bin/\nnotes/\nrom/\n/>"), "{}", rig.screen());
    rig.enter("cd notes");
    rig.enter("cat a.txt");
    assert_eq!(rig.last_output(), "hello disk");
    assert!(rig.screen().ends_with("/notes>"));
    // A file in /bin becomes a command the first time it is used.
    rig.enter("greet you");
    assert_eq!(rig.last_output(), "hi you");
    rig.enter("(fs/write \"/rom/x\" \"\")");
    assert_eq!(rig.last_output(), "fs/write: /rom is read-only");

    rig.enter("reboot");
    rig.run(5);
    assert!(rig.screen().starts_with("Lodestone LM-1"));
    rig.enter("kept");
    assert_eq!(rig.last_output(), "undefined: kept");
    rig.enter("(fs/read \"/notes/a.txt\")");
    assert_eq!(rig.last_output(), "\"hello disk\"");
}

#[test]
fn the_startup_file_runs_unless_in_safe_mode() {
    let mut rig = Rig::new();
    rig.machine.disk_mut().write("/startup.lisp", "(print \"started\") (error \"bad startup\")").unwrap();
    rig.machine.boot(rig.now, false);
    rig.run(5);
    assert!(rig.screen().contains("started\nstartup.lisp: bad startup\n/>"), "{}", rig.screen());
    rig.machine.boot(rig.now, true);
    rig.run(5);
    assert!(rig.screen().contains("Safe mode: /startup.lisp was not run."));
    assert!(!rig.screen().contains("started"));
}

#[test]
fn the_editor_edits_saves_and_evaluates() {
    let mut rig = Rig::new();
    rig.enter("edit /hello.lisp");
    let status = rig.machine.terminal().row(23);
    assert!(status.starts_with(" /hello.lisp   1:1"), "{status}");
    rig.machine.text("(defn hello []");
    rig.keys(&["enter"]);
    rig.machine.text("  (+ 40 1))");
    rig.keys(&["enter"]);
    // The new line keeps the indentation of the one above.
    assert_eq!(rig.machine.terminal().cursor(), (2, 2));
    rig.keys(&["up", "end", "left", "left", "backspace"]);
    rig.machine.text("2");
    rig.run(2);
    assert_eq!(rig.machine.terminal().row(1), "  (+ 40 2))");
    assert!(rig.machine.terminal().row(23).contains("/hello.lisp *"));
    rig.keys(&["ctrl-q"]);
    assert!(rig.machine.terminal().row(23).contains("not saved"));
    rig.keys(&["ctrl-e"]);
    assert!(rig.machine.terminal().row(23).ends_with("evaluated"), "{}", rig.machine.terminal().row(23));
    // ctrl-c does not kill the editor.
    rig.keys(&["ctrl-c", "ctrl-q"]);
    assert_eq!(rig.screen(), "/>");
    assert_eq!(rig.machine.disk().read("/hello.lisp").unwrap(), Some("(defn hello []\n  (+ 40 2))\n  "));
    rig.enter("(hello)");
    assert_eq!(rig.last_output(), "42");
}

#[test]
fn the_editor_scrolls_joins_and_pastes() {
    let mut rig = Rig::new();
    let text: String = (1..=40).map(|i| format!("line {i}\n")).collect();
    rig.machine.disk_mut().write("/long.txt", text.trim_end()).unwrap();
    rig.enter("edit /long.txt");
    rig.keys(&["pagedown", "pagedown", "end"]);
    assert_eq!(rig.machine.terminal().row(22), "line 40");
    rig.keys(&["backspace", "backspace"]);
    rig.keys(&["home", "backspace"]);
    assert_eq!(rig.machine.terminal().row(21), "line 39line");
    rig.machine.paste("A\nB\nC");
    rig.keys(&["ctrl-s", "ctrl-q"]);
    let saved = rig.machine.disk().read("/long.txt").unwrap().unwrap();
    assert!(saved.ends_with("line 38\nline 39A\nB\nCline "), "{saved}");
}

#[test]
fn ctrl_c_stops_a_runaway_program_and_the_prompt_returns() {
    let mut rig = Rig::new();
    rig.enter("(def progress 0)");
    rig.enter("(while true (set! progress (+ progress 1)))");
    rig.run(10);
    assert!(!rig.screen().ends_with("/>"));
    rig.keys(&["ctrl-c"]);
    rig.run(2);
    assert!(rig.screen().ends_with("/>"), "{}", rig.screen());
    // What was defined is still there.
    rig.enter("(> progress 1000)");
    assert_eq!(rig.last_output(), "true");
}

#[test]
fn a_failing_background_process_is_reported() {
    let mut rig = Rig::new();
    rig.enter("(spawn (fn worker [] (sleep 2) (+ 1 nil)))");
    rig.machine.text("(+ 2");
    rig.run(5);
    // The report appears above the line being typed, which is kept.
    let screen = rig.screen();
    assert!(screen.ends_with("process 3 stopped: +: expected a number, got nil\n  in worker\n/> (+ 2"), "{screen}");
    rig.enter(" 2)");
    assert_eq!(rig.last_output(), "4");
}

#[test]
fn running_out_of_memory_halts_and_a_reboot_recovers() {
    let mut rig = Rig::new();
    rig.enter("(def hoard [])");
    rig.enter("(while true (push! hoard (str \"some text to keep \" (count hoard))))");
    rig.run(200);
    assert_eq!(rig.machine.power(), &Power::Halted("out of memory".into()));
    assert!(rig.screen().contains("SYSTEM HALTED: out of memory"));
    rig.machine.boot(rig.now, false);
    rig.run(5);
    rig.enter("(+ 1 1)");
    assert_eq!(rig.last_output(), "2");
}

#[test]
fn the_manual_is_on_board() {
    let mut rig = Rig::new();
    rig.enter("help");
    assert!(rig.screen().contains("LODESTONE LM-1  --  OPERATOR'S MANUAL"));
    rig.enter("help lisp");
    assert!(rig.screen().ends_with("more: any key, q to stop"), "{}", rig.screen());
    rig.machine.text("q");
    rig.run(2);
    assert!(rig.screen().ends_with("/>"));
    rig.enter("(doc map)");
    assert!(rig.screen().contains("(map f coll)\nThe results of calling f on every element"), "{}", rig.screen());
    rig.enter("doc +");
    assert_eq!(rig.last_output(), "+ is built into the machine. See: help functions");
    rig.enter("doc load");
    assert!(rig.screen().contains("(load file)\nEvaluates every form in a file."), "{}", rig.screen());
    rig.enter("programs");
    assert!(rig.screen().contains("cat  cd  clear  cp  edit"), "{}", rig.screen());
    rig.enter("help nonsense");
    assert_eq!(rig.last_output(), "no help on nonsense. Try: help contents");
}

/// A lamp that can be switched at once, a drill that takes five ticks, and
/// an oracle that answers whenever the test decides to.
#[derive(Default)]
struct Workshop {
    lamp: bool,
    asked: Vec<u64>,
}

impl Bus for Workshop {
    fn devices(&mut self) -> Vec<DeviceInfo> {
        ["lamp", "drill", "oracle"].map(|name| DeviceInfo { name: name.into(), kind: format!("test:{name}") }).into()
    }

    fn describe(&mut self, device: &str) -> Option<DeviceDoc> {
        (device == "lamp").then(|| DeviceDoc {
            kind: "test:lamp".into(),
            summary: "A lamp.".into(),
            methods: vec![("set".into(), "Switches the lamp on (true) or off (false).".into())],
        })
    }

    fn call(&mut self, device: &str, method: &str, args: Vec<Datum>) -> Reply {
        match (device, method) {
            ("lamp", "set") => {
                self.lamp = args.first() == Some(&Datum::Bool(true));
                Reply::Now(Ok(Datum::Map(vec![(Datum::key("on"), Datum::Bool(self.lamp))])))
            }
            ("drill", "dig") => Reply::After(5, Datum::key("ore")),
            ("oracle", "ask") => {
                self.asked.push(self.asked.len() as u64 + 100);
                Reply::Later(*self.asked.last().unwrap())
            }
            _ => Reply::Now(Err(format!("{device} cannot {method}"))),
        }
    }
}

#[test]
fn programs_reach_the_world_through_devices() {
    let mut rig = Rig::new();
    let mut shop = Workshop::default();
    let enter = |rig: &mut Rig, shop: &mut Workshop, line: &str, ticks: u64| {
        rig.machine.text(line);
        rig.machine.key("enter");
        rig.run_with(ticks, shop);
    };
    enter(&mut rig, &mut shop, "lsdev", 3);
    assert!(rig.screen().contains("drill        test:drill\nlamp         test:lamp\noracle       test:oracle"));
    enter(&mut rig, &mut shop, "(device/call \"lamp\" :set true)", 3);
    assert_eq!(rig.last_output(), "{:on true}");
    assert!(shop.lamp);
    enter(&mut rig, &mut shop, "(device/call \"lamp\" :explode)", 3);
    assert_eq!(rig.last_output(), "device/call: lamp cannot explode");
    enter(&mut rig, &mut shop, "help lamp", 3);
    assert!(
        rig.screen().contains("lamp  (test:lamp)\nA lamp.\n\n  (device/call \"lamp\" :set ...)"),
        "{}",
        rig.screen()
    );

    // An action that takes time holds the program up for that long.
    enter(&mut rig, &mut shop, "(device/call \"drill\" :dig)", 4);
    assert!(!rig.screen().ends_with("/>"));
    rig.run_with(3, &mut shop);
    assert_eq!(rig.last_output(), ":ore");

    // A deferred answer arrives when the world supplies it.
    enter(&mut rig, &mut shop, "(try (device/call \"oracle\" :ask) (catch e (str \"oracle: \" e)))", 5);
    assert_eq!(shop.asked, [100]);
    rig.machine.complete(100, Ok(Datum::List(vec![Datum::Int(4), Datum::from("two")])));
    rig.run_with(2, &mut shop);
    assert_eq!(rig.last_output(), "[4 \"two\"]");
    enter(&mut rig, &mut shop, "(try (device/call \"oracle\" :ask) (catch e (str \"oracle: \" e)))", 5);
    rig.machine.complete(101, Err("silence".into()));
    rig.run_with(2, &mut shop);
    assert_eq!(rig.last_output(), "\"oracle: silence\"");
}

#[test]
fn events_reach_the_processes_that_subscribed() {
    let mut rig = Rig::new();
    rig.enter("(def heard [])");
    rig.enter("(spawn (fn [] (subscribe :radio) (while true (push! heard (receive :radio)))))");
    rig.machine.event("radio", vec![Datum::Int(3), Datum::from("ping")]);
    rig.machine.event("other", vec![]);
    rig.run(2);
    rig.enter("heard");
    assert_eq!(rig.last_output(), "[[:radio 3 \"ping\"]]");
}

#[test]
fn a_machine_gets_only_its_share_of_work() {
    let mut rig = Rig::new();
    rig.enter("(def n 0)");
    rig.enter("(spawn (fn [] (while true (set! n (+ n 1)))))");
    rig.enter("(def before n)");
    rig.run(10);
    rig.enter("(- n before)");
    let done: u64 = rig.last_output().parse().unwrap();
    // 13 ticks of 100000 instructions at ten per iteration, shared with the
    // prompt, which is mostly asleep.
    assert!((100_000..=130_000).contains(&done), "{done}");
}
