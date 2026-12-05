# Machines

The world has computers in it. A **computer** is a block; a **turtle** is a
computer that can move, dig and build. Each is a Lisp machine: one language
from the first file it runs to the prompt, with the shell, the editor and
the manual written in that language and open to change while they run.

This document is the outside view: what a machine is, what the language
is, and how the pieces fit. The inside view is the manual every machine
carries. Type `help` at its prompt.

The design owes a great deal to two games. From
[Bussard](https://gitlab.com/technomancy/bussard), technomancy's
programmable space game: as much as possible lives in userspace where the
player can read and replace it; documentation is part of the world; and
nothing a player types can break a machine for good. From ComputerCraft:
computers are blocks, peripherals are whatever stands next to them, and
turtles turn programs into holes in the ground.

## Using one

Choose `core:computer` or `core:turtle` in the hotbar and right-click to
place it. Right-click the block to open its terminal; Esc leaves. The
machine keeps running whether anyone watches or not.

```
Lodestone LM-1   4096K memory   256K disk free   unit 1
Type help for the manual.

/> (map (fn [x] (* x x)) [1 2 3 4])
[1 4 9 16]
/> lsdev
env          env
radio        radio
turtle       turtle
/> (do (turtle/dig :down) (turtle/down) (turtle/inventory))
{"core:grass" 1}
/> edit /startup.lisp
```

A line that starts like Lisp is evaluated. Any other line is a command and
its arguments: `ls /rom/bin` is `(ls "/rom/bin")`. A command is a function;
if none of that name is defined, the shell loads `/bin/NAME.lisp` or
`/rom/bin/NAME.lisp`.

The frame around the terminal has three controls. **Restart** clears memory
and keeps the disk. **Safe mode** restarts without running the owner's
`/startup.lisp`, which is the way out when a startup file breaks the
machine. **Off** switches it off; using the block switches it on again.
Ctrl-C stops the program that has the keyboard.

## What a machine is made of

| Part | What it is | Limits |
|---|---|---|
| Processor | A bytecode interpreter for the Lisp below, given a number of instructions each tick. | 40 000 instructions a tick; less when many machines are busy at once. |
| Memory | A garbage-collected heap. Lost on restart. | 4 MiB. Running out halts the machine until it is restarted. |
| Screen | 64 by 24 characters, sixteen colours. | |
| Disk | A small file system. Kept across restarts. | 256 KiB. |
| ROM | `/rom`: the system software and the manual. Read-only, the same on every machine. | |
| Keyboard | Keys, text and pastes, delivered as messages to the process that has the focus. | |
| Bus | The devices attached at this moment. | |

Everything above the system calls is in `/rom`, in Lisp:

| File | What it is |
|---|---|
| `/rom/boot.lisp` | The first thing a machine runs: defines `print` and `load`, then the first process, which starts the shell and restarts it if it dies. |
| `/rom/lib/line.lisp` | The line editor with history. |
| `/rom/lib/shell.lisp` | The prompt. |
| `/rom/lib/help.lisp` | The manual viewer and `doc`. |
| `/rom/bin/*.lisp` | Commands: `ls cat cp mv rm mkdir cd pwd edit run ps free label lsdev programs clear reboot shutdown`. |
| `/rom/lib/<kind>.lisp` | Libraries for devices, loaded when a device of that kind is attached. |
| `/rom/help/*.txt` | The manual. |

To change how the machine behaves, copy a file out of `/rom`, change the
copy and put it where it is found first: a command in `/bin` shadows one in
`/rom/bin`, and `/startup.lisp` can redefine anything. The original is
always still in `/rom`.

## The language

A Lisp-1 with lexical scope, closures, proper tail calls and macros. Its
surface is close to Clojure and Fennel; its data is mutable.

```lisp
42  -7  0xff  3.5              ; numbers: 64-bit integers and floats
"text"                         ; strings
:north                         ; keywords
nil  true  false               ; only nil and false are false
'(1 2 3)                       ; lists
[1 2 3]                        ; vectors: indexed, growable
{:x 1 :y 2}                    ; tables; (:x t) looks up

(def limit 10)
(defn area "Width times height." [w h] (* w h))
(let [a 1 b (+ a 1)] (set! a 5) (+ a b))
(fn [x & rest] ...)

(if test then else)  (when test ...)  (cond t1 a  t2 b  true c)
(case x  1 "one"  [2 3] "few"  "many")
(while test ...)  (dotimes [i 10] ...)  (doseq [x coll] ...)
(for [x coll] (* x x))

(try (risky) (catch e (print e)))   ; (error value) raises any value

(defmacro unless [test & body] `(if ~test nil (do ~@body)))
```

The functions are listed in the machine's manual (`help functions`), and
`(doc name)` describes any function written in Lisp, which includes
everything a player defines with a docstring.

### Processes

A machine runs many processes. Each has a mailbox; they take turns in
short slices, so none can lock the others out.

```lisp
(defn doubler []
  (let [msg (receive :double)]              ; wait for [:double ...]
    (send (nth msg 1) [:result (* 2 (nth msg 2))]))
  (doubler))                                ; a tail call: loops forever

(def d (spawn doubler))
(send d [:double (self) 21])
(receive :result)                           ; [:result 42]
(receive :result 40)                        ; ... or nil after 40 ticks
(monitor d)                                 ; be sent [:down pid reason]
```

Everything from outside arrives as a message: keys go to the focused
process, radio messages to the processes that subscribed. A process that
fails stops alone and the error is shown; the prompt is itself a process,
and the first process starts a new one if it dies.

### What the implementation guarantees

The language is implemented in `rve-lisp`, for code written by players:

- **Metered.** Every instruction costs fuel. A loop that never ends uses
  its machine's share of the tick and nothing more.
- **Bounded.** The heap has a byte limit, the call stack a depth limit,
  mailboxes a length limit. Tail calls use no stack.
- **Resumable.** The interpreter never recurses on the host's stack, so a
  program can be paused between any two instructions, and a whole machine
  with its running processes can be serialised (`Vm::snapshot`).
- **Deterministic.** No clock but the tick, a seeded random generator, and
  tables that iterate in key order.

## Devices

A program touches the world only through devices.

```lisp
(devices)                             ; {"env" "env" "radio" "radio" ...}
(device/call "radio" :send 7 [:hello])
(device/doc "turtle")                 ; what it is and what it can do
```

`lsdev` lists them and `help NAME` shows a device's page. A call waits for
the device: an action that takes time returns when it is done. A device
that goes away in the meantime makes the call fail with an error that
`try` can catch.

### env

Where and when the machine is. Library: `env/position`, `env/temperature`,
`env/rainfall`, `env/light`, `env/time`.

The world has a climate: colder high up, at night and in winter. A year is
32 days in four seasons; a day lasts twenty minutes.

### radio

Messages to machines within 96 blocks, on numbered channels.

```lisp
(radio/listen 7)                  ; hear channel 7 in this process
(radio/send 7 [:dig 3])           ; any data
(radio/receive)                   ; {:channel 7 :from 12 :distance 31.4 :message [:dig 3]}
(radio/receive 40)                ; give up after 40 ticks
```

A message sent in one tick is heard in the next. Nothing is stored for
machines that are off or out of range, and anyone can listen.

### turtle

On turtles only.

```lisp
(turtle/forward) (turtle/back) (turtle/up) (turtle/down)   ; true if it moved
(turtle/left) (turtle/right) (turtle/face :north)
(turtle/dig) (turtle/dig :up)        ; the name of what was dug, or nil
(turtle/place "core:granite" :down)  ; true if placed
(turtle/inspect :down)               ; the block's name, or nil
(turtle/inventory)                   ; {"core:granite" 12}
(turtle/scan)                        ; counts of every block within 4, by name
(turtle/tunnel 10)                   ; dig ahead, clearing what falls in
```

Everything takes time: a step eight ticks, a turn four, digging as long as
the block is hard (soil 4 ticks, granite 22), a scan forty. Actions queue;
starting several processes does not make a turtle faster.

Scanning is how ore is found. Ore lies in veins and the kind depends on
the rock: coal in sedimentary rock, copper and tin in metamorphic, iron in
igneous. Sand and gravel fall into the holes a turtle leaves.

### Devices from mods

A mod can make any of its block types a device
([mod-api.md](mod-api.md#15-devices)). A machine placed against such a
block finds it on its bus under the name of the side it is on: `top`,
`bottom`, `north`, `south`, `east` or `west`.

The bundled `tnt` mod has one, the charge:

```lisp
/> lsdev
bottom       tnt:charge
/> help bottom
/> (device/call "bottom" :fire 40)    ; two seconds to get clear
```

The call crosses from the Lisp machine to the WebAssembly mod and back
through the simulation's device bus. Neither side can reach the other in
any other way.

## For engine developers

`rve-machine` is independent of the voxel engine. A `Machine` is given a
`Bus` each tick and a budget of instructions:

```rust
let mut machine = Machine::new(Config::new(1, Arc::new(standard_rom())));
machine.boot(now, false);
machine.text("(+ 1 2)");
machine.key("enter");
machine.tick(now, &mut bus, 40_000);
machine.terminal().text();
```

A `Bus` lists devices, describes them and answers calls with
`Reply::Now(result)`, `Reply::After(ticks, value)` or `Reply::Later(call)`
followed by `machine.complete(call, result)`. Values cross as
`rve_protocol::Datum`. `rve-sim::machines` is the bus that plugs machines
into the world; its `world_rom()` adds the libraries and manual pages for
the devices it provides.

## Known limits

- A machine's disk, label, place and cargo are saved with the world; its
  memory is not. When the world is opened again, a machine that was on
  starts from its disk, as after a power cut: put what should survive in
  a file, and what should resume in `/startup.lisp`. Breaking the block
  destroys the disk and, for a turtle, its cargo.
- A world runs at most 256 machines.
- Turtles need no fuel and players have no inventory: this is the
  programming model, not yet an economy.
- Machines keep running wherever they are: each keeps the chunks around
  it loaded, players or no players.
- The radio is the only way for machines to talk to each other, and a
  machine cannot be used as a device by its neighbour.
- Text only: no graphics mode and no sound.
