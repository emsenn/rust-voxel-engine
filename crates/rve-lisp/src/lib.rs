//! A small Lisp for in-game machines.
//!
//! The language is a Lisp-1 with lexical scope, closures, proper tail calls,
//! macros, and mutable vectors and tables; its surface borrows from Clojure
//! and Fennel. What sets the implementation apart is what a game needs from
//! code written by players:
//!
//! - **Metered.** Every instruction costs fuel. A program that loops forever
//!   uses up its share of the tick and no more.
//! - **Bounded.** The heap has a byte limit, the call stack a depth limit,
//!   and mailboxes a length limit.
//! - **Resumable.** The interpreter never recurses on the host stack, so a
//!   program can be paused after any instruction, and a machine, including
//!   every running process, can be saved and restored ([`Vm::snapshot`]).
//! - **Deterministic.** No clock, no ambient randomness, and table iteration
//!   has a fixed order: the same inputs give the same run.
//! - **Concurrent.** A machine runs many processes that share nothing but
//!   messages: `spawn`, `send`, `receive`, `monitor`.
//!
//! The crate knows nothing about games. An embedder gives a [`Vm`] its
//! abilities by registering host functions and implementing [`Host`].
//!
//! ```
//! use rve_lisp::{Limits, NoHost, Vm};
//!
//! let mut vm = Vm::new(Limits::default());
//! let value = vm.boot(&mut NoHost, "(defn square [x] (* x x)) (map square [1 2 3])").unwrap();
//! assert_eq!(vm.repr(value), "[1 4 9]");
//! ```

mod compile;
mod heap;
mod natives;
mod print;
mod read;
mod vm;

pub use heap::{Error, Heap, Object, Ref, Result, Symbol, Table, TableKey, Value};
pub use print::float_to_string;
pub use read::ReadError;
pub use vm::{Cx, Exit, Host, Limits, NativeFn, NoHost, Outcome, Pid, Status, Vm};
