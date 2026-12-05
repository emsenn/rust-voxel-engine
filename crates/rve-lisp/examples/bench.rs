//! Rough interpreter speed: `cargo run --release -p rve-lisp --example bench`.

use std::time::Instant;

use rve_lisp::{Limits, NoHost, Status, Vm};

fn main() {
    let start = Instant::now();
    let mut vm = Vm::new(Limits::default());
    println!("new machine (prelude compiled): {:?}", start.elapsed());

    vm.boot(
        &mut NoHost,
        "(def n 0)
         (defn fib [k] (if (< k 2) k (+ (fib (- k 1)) (fib (- k 2)))))
         (defn spin [] (while true (set! n (+ n 1))))
         (defn work [] (while true (fib 20) (map inc (range 100)) (str \"a\" n)))",
    )
    .unwrap();
    for name in ["spin", "work"] {
        let f = vm.global(name).unwrap();
        let pid = vm.spawn(f, &[]).unwrap();
        let budget = 50_000_000;
        let start = Instant::now();
        assert_eq!(vm.run(&mut NoHost, budget), Status::Busy);
        let seconds = start.elapsed().as_secs_f64();
        println!("{name}: {:.0} million instructions per second", budget as f64 / seconds / 1e6);
        vm.kill(pid);
    }
}
