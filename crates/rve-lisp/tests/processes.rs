//! Processes, limits and snapshots, driven the way an embedder drives them.

use rve_lisp::{Error, Host, Limits, Outcome, Pid, Status, Value, Vm};

/// A host with one function, `(out x)`, that records what it is given, and
/// one, `(ask x)`, that parks the caller until the test answers.
#[derive(Default)]
struct Recorder {
    lines: Vec<String>,
    asked: Vec<(Pid, String)>,
}

impl Host for Recorder {
    fn call(&mut self, vm: &mut Vm, pid: Pid, id: u32, args: &[Value]) -> Result<Outcome, Error> {
        match id {
            0 => {
                self.lines.push(vm.display(args[0]));
                Ok(Outcome::Value(Value::Nil))
            }
            _ => {
                self.asked.push((pid, vm.display(args[0])));
                Ok(Outcome::Park)
            }
        }
    }
}

fn machine(limits: Limits) -> (Vm, Recorder) {
    let mut vm = Vm::new(limits);
    vm.define_host("out", 1, Some(1), 0);
    vm.define_host("ask", 1, Some(1), 1);
    (vm, Recorder::default())
}

/// Defines things with `setup`, then starts `(main)` as a process.
fn start(vm: &mut Vm, host: &mut Recorder, setup: &str) -> Pid {
    vm.boot(host, setup).unwrap();
    let main = vm.global("main").expect("setup defines main");
    vm.spawn(main, &[]).unwrap()
}

#[test]
fn processes_exchange_messages() {
    let (mut vm, mut host) = machine(Limits::default());
    start(
        &mut vm,
        &mut host,
        "(defn worker [parent]
           (let [n (receive)]
             (send parent [:square (* n n)])))
         (defn main []
           (let [w (spawn worker (self))]
             (send w 7)
             (out (receive))))",
    );
    assert_eq!(vm.run(&mut host, 100_000), Status::Idle);
    assert_eq!(host.lines, ["[:square 49]"]);
    assert!(vm.pids().is_empty());
    assert!(vm.take_exits().iter().all(|exit| exit.error.is_none()));
}

#[test]
fn receive_can_select_by_tag_and_time_out() {
    let (mut vm, mut host) = machine(Limits::default());
    let pid = start(
        &mut vm,
        &mut host,
        "(defn main []
           (out (receive :wanted))
           (out (receive))
           (out (receive [:a :b] 5))
           (out (receive nil 0)))",
    );
    vm.run(&mut host, 10_000);
    let other = vm.keyword("other");
    let wanted = vm.keyword("wanted");
    let tagged = vm.heap_mut().vector(vec![wanted, Value::Int(1)]).unwrap();
    assert!(vm.send(pid, other));
    assert!(vm.send(pid, tagged));
    vm.run(&mut host, 10_000);
    // The tagged message was taken first; the other one stayed in the mailbox.
    assert_eq!(host.lines, ["[:wanted 1]", ":other"]);
    vm.set_time(4);
    vm.run(&mut host, 10_000);
    assert_eq!(host.lines.len(), 2);
    vm.set_time(5);
    assert_eq!(vm.run(&mut host, 10_000), Status::Idle);
    assert_eq!(host.lines[2..], ["nil", "nil"]);
}

#[test]
fn a_busy_process_cannot_starve_the_others() {
    let (mut vm, mut host) = machine(Limits::default());
    start(
        &mut vm,
        &mut host,
        "(defn spin [] (while true nil))
         (defn main []
           (spawn spin)
           (dotimes [i 3] (out i) (sleep 1)))",
    );
    for tick in 1..=4 {
        vm.set_time(tick);
        // The spinner uses up every budget, yet main still gets its turn.
        assert_eq!(vm.run(&mut host, 20_000), Status::Busy);
    }
    assert_eq!(host.lines, ["0", "1", "2"]);
    assert_eq!(vm.pids().len(), 1);
}

#[test]
fn fuel_is_a_hard_bound_on_work() {
    let (mut vm, mut host) = machine(Limits::default());
    start(&mut vm, &mut host, "(def n 0) (defn main [] (while true (set! n (+ n 1))))");
    vm.run(&mut host, 7_000);
    let first = vm.global("n").unwrap();
    vm.run(&mut host, 7_000);
    let second = vm.global("n").unwrap();
    let (Value::Int(first), Value::Int(second)) = (first, second) else { panic!("n is an integer") };
    // Ten instructions per iteration: the same budget buys the same work.
    assert_eq!(first, 700);
    assert_eq!(second, 1400);
}

#[test]
fn an_uncaught_error_ends_only_that_process() {
    let (mut vm, mut host) = machine(Limits::default());
    start(
        &mut vm,
        &mut host,
        "(defn helper [] (+ 1 nil))
         (defn fragile [] (helper) :unreachable)
         (defn main []
           (monitor (spawn fragile))
           (out (receive))
           (monitor 999)
           (out (receive)))",
    );
    assert_eq!(vm.run(&mut host, 100_000), Status::Idle);
    assert_eq!(host.lines[0], "[:down 2 +: expected a number, got nil\n  in helper\n  in fragile]");
    assert_eq!(host.lines[1], "[:down 999 :noproc]");
    let exits = vm.take_exits();
    assert_eq!(exits.len(), 2);
    assert_eq!(exits[0].pid, 2);
    assert!(exits[0].error.as_deref().unwrap().starts_with("+: expected a number"));
    assert_eq!(exits[1].error, None);
}

#[test]
fn parked_calls_are_completed_by_the_host() {
    let (mut vm, mut host) = machine(Limits::default());
    let pid = start(
        &mut vm,
        &mut host,
        "(defn main []
           (out (ask \"first\"))
           (out (try (ask \"second\") (catch e (str \"failed: \" e)))))",
    );
    assert_eq!(vm.run(&mut host, 10_000), Status::Idle);
    assert_eq!(host.asked, [(pid, "first".to_string())]);
    vm.unpark(pid, Ok(Value::Int(41)));
    vm.run(&mut host, 10_000);
    vm.unpark(pid, Err("device unplugged".into()));
    assert_eq!(vm.run(&mut host, 10_000), Status::Idle);
    assert_eq!(host.lines, ["41", "failed: device unplugged"]);
}

#[test]
fn garbage_is_collected_and_the_memory_limit_holds() {
    let limits = Limits { memory: 256 << 10, ..Limits::default() };
    // Far more garbage than the limit, but little of it alive at once.
    let (mut vm, mut host) = machine(limits);
    start(
        &mut vm,
        &mut host,
        "(defn main []
           (dotimes [i 20000] (str \"garbage \" i (range 20)))
           (out :done))",
    );
    assert_eq!(vm.run(&mut host, 10_000_000), Status::Idle);
    assert_eq!(host.lines, [":done"]);
    assert!(vm.heap().bytes() <= limits.memory);

    // Data that stays reachable hits the limit.
    let (mut vm, mut host) = machine(limits);
    start(&mut vm, &mut host, "(def hoard []) (defn main [] (while true (push! hoard (str \"kept \" (count hoard)))))");
    assert_eq!(vm.run(&mut host, 10_000_000), Status::OutOfMemory);

    // So does a single huge allocation made by native code.
    let (mut vm, mut host) = machine(limits);
    start(&mut vm, &mut host, "(defn main [] (out (try (count (range 1000000)) (catch e e))))");
    assert_eq!(vm.run(&mut host, 10_000_000), Status::OutOfMemory);
}

#[test]
fn collection_keeps_everything_reachable() {
    let limits = Limits { memory: 256 << 10, ..Limits::default() };
    let (mut vm, mut host) = machine(limits);
    start(
        &mut vm,
        &mut host,
        "(def kept {:list '(1 2 3) :text \"keep me\"})
         (defn make-adder [n] (fn [x] (+ x n)))
         (defn waiter [] (out (receive)))
         (defn main []
           (let [add (make-adder 5) local [\"on\" \"the\" \"stack\"] w (spawn waiter)]
             (send w [:mail \"in a mailbox\"])
             (dotimes [i 5000] (str \"garbage \" i (range 30)))
             (out [(add 1) local kept])))",
    );
    assert_eq!(vm.run(&mut host, 10_000_000), Status::Idle);
    host.lines.sort();
    assert_eq!(host.lines, ["[6 [on the stack] {:list (1 2 3) :text keep me}]", "[:mail in a mailbox]"]);
}

#[test]
fn a_machine_can_be_saved_and_restored_mid_computation() {
    let setup = "(defn fib [n] (if (< n 2) n (+ (fib (- n 1)) (fib (- n 2)))))
                 (defn main []
                   (let [w (spawn (fn [] (out (str \"got \" (receive)))))]
                     (out (fib 16))
                     (send w \"mail\")
                     (sleep 3)
                     (out :end)))";
    let (mut vm, mut host) = machine(Limits::default());
    start(&mut vm, &mut host, setup);
    // Stop in the middle of the recursion.
    assert_eq!(vm.run(&mut host, 5_000), Status::Busy);
    assert!(host.lines.is_empty());
    let image = vm.snapshot();

    // The original carries on.
    let finish = |vm: &mut Vm, host: &mut Recorder| {
        assert_eq!(vm.run(host, 1_000_000), Status::Idle);
        vm.set_time(3);
        assert_eq!(vm.run(host, 1_000_000), Status::Idle);
    };
    finish(&mut vm, &mut host);
    assert_eq!(host.lines, ["987", "got mail", ":end"]);

    // A new machine picks up from the snapshot and does exactly the same.
    let (mut copy, mut copy_host) = machine(Limits::default());
    copy.restore(&image).unwrap();
    finish(&mut copy, &mut copy_host);
    assert_eq!(copy_host.lines, host.lines);

    // A machine with different built-in functions refuses the image.
    let mut plain = Vm::new(Limits::default());
    assert!(plain.restore(&image).is_err());
    assert!(plain.restore(&image[..40]).is_err());
}

#[test]
fn limits_on_processes_and_mailboxes() {
    let limits = Limits { processes: 4, mailbox: 3, ..Limits::default() };
    let (mut vm, mut host) = machine(limits);
    let pid = start(
        &mut vm,
        &mut host,
        "(defn idle [] (receive :never))
         (defn main []
           (out (try (dotimes [i 10] (spawn idle)) (catch e e)))
           (receive :never))",
    );
    vm.run(&mut host, 100_000);
    assert_eq!(host.lines, ["spawn: too many processes"]);
    assert_eq!(vm.pids().len(), 4);
    let sent = (0..5).filter(|i| vm.send(pid, Value::Int(*i))).count();
    assert_eq!(sent, 3);
    vm.kill(pid);
    assert!(!vm.is_alive(pid));
    assert!(!vm.send(pid, Value::Nil));
}
