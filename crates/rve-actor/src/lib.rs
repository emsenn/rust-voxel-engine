//! A small actor kernel.
//!
//! The engine is split into *isolates* that share no memory: the browser's
//! main thread, the simulation worker, and in time other workers and a
//! server. Inside an isolate, work is organised as actors run by a
//! [`System`]; between isolates, actors talk through proxy [`Addr`]s that
//! serialise the message and hand it to a transport.
//!
//! The rules are the usual ones:
//!
//! * an actor's state is private and is only touched by its own `handle`;
//! * the only way to affect an actor is to send a message to its address;
//! * messages from one sender to one receiver arrive in the order sent;
//! * a handler runs to completion and must not block.
//!
//! A sender cannot tell whether an [`Addr`] leads to an actor in the same
//! system or to a proxy for one on another thread or machine, so an actor can
//! be moved without changing the code that talks to it.
//!
//! The system is cooperative and single-threaded on purpose. WebAssembly
//! isolates are single-threaded, and a scheduler that hands out one message
//! at a time lets the embedder decide how long to run before yielding to the
//! browser's event loop (see [`System::pump_while`]).

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
};

/// A unit of isolated state that reacts to messages.
pub trait Actor: 'static {
    type Msg: 'static;

    /// Called once, before the first message.
    fn started(&mut self, _cx: &mut Context<'_, Self::Msg>) {}

    fn handle(&mut self, msg: Self::Msg, cx: &mut Context<'_, Self::Msg>);
}

/// What an actor can do while handling a message, besides sending.
pub struct Context<'a, M> {
    spawner: &'a Spawner,
    me: &'a Addr<M>,
    stop: bool,
}

impl<M: 'static> Context<'_, M> {
    /// The address of the actor being run.
    pub fn me(&self) -> Addr<M> {
        self.me.clone()
    }

    pub fn spawn<A: Actor>(&self, actor: A) -> Addr<A::Msg> {
        self.spawner.spawn(actor)
    }

    /// See [`Spawner::spawn_with`].
    pub fn spawn_with<A: Actor>(&self, build: impl FnOnce(Addr<A::Msg>) -> A) -> Addr<A::Msg> {
        self.spawner.spawn_with(build)
    }

    /// Removes this actor once the current handler returns. Messages still
    /// in, or later sent to, its mailbox are dropped.
    pub fn stop(&mut self) {
        self.stop = true;
    }
}

/// Where to send messages of type `M`.
pub struct Addr<M> {
    sink: Rc<dyn Sink<M>>,
}

impl<M> Clone for Addr<M> {
    fn clone(&self) -> Self {
        Self { sink: self.sink.clone() }
    }
}

trait Sink<M> {
    fn send(&self, msg: M);
}

impl<M: 'static> Addr<M> {
    /// Queues a message. Never blocks and never fails: a message for an actor
    /// that has stopped is dropped, as it would be for a peer that is gone.
    pub fn send(&self, msg: M) {
        self.sink.send(msg);
    }

    /// An address backed by a function, the building block for reaching
    /// another isolate: `f` typically encodes the message and posts it.
    pub fn from_fn(f: impl Fn(M) + 'static) -> Self {
        struct FnSink<F>(F);
        impl<M, F: Fn(M)> Sink<M> for FnSink<F> {
            fn send(&self, msg: M) {
                (self.0)(msg)
            }
        }
        Self { sink: Rc::new(FnSink(f)) }
    }

    /// An address that accepts `N` by converting it to `M`. Lets an actor
    /// hand out a narrow view of its own message type.
    pub fn contramap<N: 'static>(&self, f: impl Fn(N) -> M + 'static) -> Addr<N> {
        let target = self.clone();
        Addr::from_fn(move |msg| target.send(f(msg)))
    }

    /// An address that drops everything.
    pub fn null() -> Self {
        Self::from_fn(|_| {})
    }
}

/// State shared between the system and every mailbox in it.
struct Shared {
    /// Slots of actors with pending messages, in the order they became ready.
    ready: RefCell<VecDeque<usize>>,
    /// Actors spawned but not yet adopted by the system.
    newborn: RefCell<Vec<(usize, Box<dyn Cell_>)>>,
    next_slot: Cell<usize>,
}

struct Mailbox<M> {
    queue: RefCell<VecDeque<M>>,
    /// Whether the actor is already in the ready queue.
    scheduled: Cell<bool>,
    closed: Cell<bool>,
    slot: usize,
    shared: Rc<Shared>,
}

impl<M> Sink<M> for Mailbox<M> {
    fn send(&self, msg: M) {
        if self.closed.get() {
            return;
        }
        self.queue.borrow_mut().push_back(msg);
        if !self.scheduled.replace(true) {
            self.shared.ready.borrow_mut().push_back(self.slot);
        }
    }
}

/// Spawns actors into a [`System`]. Cheap to clone.
#[derive(Clone)]
pub struct Spawner {
    shared: Rc<Shared>,
}

impl Spawner {
    pub fn spawn<A: Actor>(&self, actor: A) -> Addr<A::Msg> {
        self.spawn_with(|_| actor)
    }

    /// Spawns an actor that is built knowing its own address, for wiring
    /// it to things that answer to it. Messages sent to the address while
    /// the actor is being built are delivered once it runs.
    pub fn spawn_with<A: Actor>(&self, build: impl FnOnce(Addr<A::Msg>) -> A) -> Addr<A::Msg> {
        let slot = self.shared.next_slot.get();
        self.shared.next_slot.set(slot + 1);
        let mailbox = Rc::new(Mailbox {
            queue: RefCell::new(VecDeque::new()),
            // Scheduled from birth so that `started` runs even if nothing is
            // ever sent.
            scheduled: Cell::new(true),
            closed: Cell::new(false),
            slot,
            shared: self.shared.clone(),
        });
        let addr = Addr { sink: mailbox.clone() as Rc<dyn Sink<A::Msg>> };
        let actor = build(addr.clone());
        let cell = ActorCell { actor, mailbox, addr: addr.clone(), started: false };
        self.shared.newborn.borrow_mut().push((slot, Box::new(cell)));
        self.shared.ready.borrow_mut().push_back(slot);
        addr
    }
}

/// Type-erased actor plus mailbox.
trait Cell_ {
    /// Handles at most one message. Returns false once the actor has stopped.
    fn step(&mut self, spawner: &Spawner) -> bool;
}

struct ActorCell<A: Actor> {
    actor: A,
    mailbox: Rc<Mailbox<A::Msg>>,
    addr: Addr<A::Msg>,
    started: bool,
}

impl<A: Actor> Cell_ for ActorCell<A> {
    fn step(&mut self, spawner: &Spawner) -> bool {
        let mut cx = Context { spawner, me: &self.addr, stop: false };
        if !self.started {
            self.started = true;
            self.actor.started(&mut cx);
        }
        // The borrow must end before `handle`, which may send to itself.
        let msg = self.mailbox.queue.borrow_mut().pop_front();
        if let (Some(msg), false) = (msg, cx.stop) {
            self.actor.handle(msg, &mut cx);
        }
        if cx.stop {
            self.mailbox.closed.set(true);
            self.mailbox.queue.borrow_mut().clear();
            return false;
        }
        if self.mailbox.queue.borrow().is_empty() {
            self.mailbox.scheduled.set(false);
        } else {
            // Back of the line: one message per turn keeps actors fair.
            self.mailbox.shared.ready.borrow_mut().push_back(self.mailbox.slot);
        }
        true
    }
}

/// Owns the actors of one isolate and runs them.
pub struct System {
    spawner: Spawner,
    actors: Vec<Option<Box<dyn Cell_>>>,
}

impl Default for System {
    fn default() -> Self {
        Self::new()
    }
}

impl System {
    pub fn new() -> Self {
        let shared = Rc::new(Shared {
            ready: RefCell::new(VecDeque::new()),
            newborn: RefCell::new(Vec::new()),
            next_slot: Cell::new(0),
        });
        Self { spawner: Spawner { shared }, actors: Vec::new() }
    }

    pub fn spawner(&self) -> Spawner {
        self.spawner.clone()
    }

    pub fn spawn<A: Actor>(&self, actor: A) -> Addr<A::Msg> {
        self.spawner.spawn(actor)
    }

    /// See [`Spawner::spawn_with`].
    pub fn spawn_with<A: Actor>(&self, build: impl FnOnce(Addr<A::Msg>) -> A) -> Addr<A::Msg> {
        self.spawner.spawn_with(build)
    }

    /// Whether no actor has a message waiting.
    pub fn is_idle(&self) -> bool {
        self.spawner.shared.ready.borrow().is_empty()
    }

    /// Delivers one message to one actor. Returns false if there was nothing
    /// to do.
    pub fn step(&mut self) -> bool {
        self.adopt_newborn();
        let Some(slot) = self.spawner.shared.ready.borrow_mut().pop_front() else {
            return false;
        };
        if let Some(cell) = self.actors[slot].as_mut()
            && !cell.step(&self.spawner)
        {
            self.actors[slot] = None;
        }
        true
    }

    /// Runs until `keep_going` returns false or every mailbox is empty.
    /// Returns the number of deliveries made. `keep_going` is consulted
    /// before each delivery, so an embedder can pass a deadline check and
    /// return to its event loop on time.
    pub fn pump_while(&mut self, mut keep_going: impl FnMut() -> bool) -> usize {
        let mut delivered = 0;
        while keep_going() && self.step() {
            delivered += 1;
        }
        delivered
    }

    /// Runs until every mailbox is empty. Does not return if actors keep
    /// each other busy forever.
    pub fn run_until_idle(&mut self) -> usize {
        self.pump_while(|| true)
    }

    fn adopt_newborn(&mut self) {
        let mut newborn = self.spawner.shared.newborn.borrow_mut();
        for (slot, cell) in newborn.drain(..) {
            if self.actors.len() <= slot {
                self.actors.resize_with(slot + 1, || None);
            }
            self.actors[slot] = Some(cell);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Log = Rc<RefCell<Vec<String>>>;

    struct Echo {
        name: &'static str,
        log: Log,
    }

    impl Actor for Echo {
        type Msg = u32;
        fn handle(&mut self, msg: u32, _cx: &mut Context<'_, u32>) {
            self.log.borrow_mut().push(format!("{}:{msg}", self.name));
        }
    }

    #[test]
    fn delivers_in_order_and_round_robin() {
        let log = Log::default();
        let mut system = System::new();
        let a = system.spawn(Echo { name: "a", log: log.clone() });
        let b = system.spawn(Echo { name: "b", log: log.clone() });
        a.send(1);
        a.send(2);
        b.send(3);
        b.send(4);
        system.run_until_idle();
        assert_eq!(*log.borrow(), ["a:1", "b:3", "a:2", "b:4"]);
        assert!(system.is_idle());
    }

    struct PingPong {
        peer: Option<Addr<PingMsg>>,
        log: Log,
    }

    enum PingMsg {
        Peer(Addr<PingMsg>),
        Ball(u32),
    }

    impl Actor for PingPong {
        type Msg = PingMsg;
        fn handle(&mut self, msg: PingMsg, cx: &mut Context<'_, PingMsg>) {
            match msg {
                PingMsg::Peer(peer) => self.peer = Some(peer),
                PingMsg::Ball(0) => cx.stop(),
                PingMsg::Ball(n) => {
                    self.log.borrow_mut().push(n.to_string());
                    self.peer.as_ref().unwrap().send(PingMsg::Ball(n - 1));
                }
            }
        }
    }

    #[test]
    fn actors_talk_to_each_other_and_stop() {
        let log = Log::default();
        let mut system = System::new();
        let a = system.spawn(PingPong { peer: None, log: log.clone() });
        let b = system.spawn(PingPong { peer: None, log: log.clone() });
        a.send(PingMsg::Peer(b.clone()));
        b.send(PingMsg::Peer(a.clone()));
        a.send(PingMsg::Ball(4));
        system.run_until_idle();
        assert_eq!(*log.borrow(), ["4", "3", "2", "1"]);
        // The actor that received Ball(0) is gone; sending is harmless.
        a.send(PingMsg::Ball(9));
        b.send(PingMsg::Ball(9));
        system.run_until_idle();
        assert_eq!(log.borrow().len(), 5);
    }

    struct Parent {
        log: Log,
    }

    impl Actor for Parent {
        type Msg = u32;
        fn started(&mut self, cx: &mut Context<'_, u32>) {
            self.log.borrow_mut().push("started".into());
            cx.me().send(7);
        }
        fn handle(&mut self, msg: u32, cx: &mut Context<'_, u32>) {
            let child = cx.spawn(Echo { name: "child", log: self.log.clone() });
            child.send(msg);
        }
    }

    #[test]
    fn started_runs_first_and_actors_can_spawn() {
        let log = Log::default();
        let mut system = System::new();
        system.spawn(Parent { log: log.clone() });
        system.run_until_idle();
        assert_eq!(*log.borrow(), ["started", "child:7"]);
    }

    #[test]
    fn an_actor_can_be_built_around_its_own_address() {
        let log = Log::default();
        let mut system = System::new();
        // The actor's collaborator answers to the actor: it needs the
        // address before the actor exists.
        let echo = system.spawn_with(|me: Addr<u32>| {
            me.send(1);
            Echo { name: "e", log: log.clone() }
        });
        echo.send(2);
        system.run_until_idle();
        assert_eq!(*log.borrow(), ["e:1", "e:2"]);
    }

    #[test]
    fn proxies_and_budgets() {
        let log = Log::default();
        let mut system = System::new();
        let echo = system.spawn(Echo { name: "e", log: log.clone() });
        // A proxy stands in for a transport to another isolate.
        let wire: Rc<RefCell<Vec<Vec<u8>>>> = Rc::default();
        let remote = {
            let wire = wire.clone();
            Addr::<u32>::from_fn(move |n| wire.borrow_mut().push(n.to_le_bytes().to_vec()))
        };
        remote.send(5);
        assert_eq!(wire.borrow()[0], 5u32.to_le_bytes());

        let doubled = echo.contramap(|n: u16| u32::from(n) * 2);
        for n in 0..10 {
            doubled.send(n);
        }
        let mut budget = 3;
        let delivered = system.pump_while(|| {
            budget -= 1;
            budget >= 0
        });
        assert_eq!(delivered, 3);
        assert_eq!(*log.borrow(), ["e:0", "e:2", "e:4"]);
        assert!(!system.is_idle());
    }
}
