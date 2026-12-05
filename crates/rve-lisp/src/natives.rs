//! The core library: the functions every machine has.
//!
//! Functions here never call back into Lisp. Anything that takes a function
//! argument (`map`, `filter`, `sort-by`, ...) is written in Lisp, in
//! `prelude.lisp`, so that it is metered and can be paused like user code.

use std::cmp::Ordering;

use crate::bail;
use crate::heap::{Error, Heap, Object, Result, Table, Value};
use crate::print;
use crate::read;
use crate::vm::{Cx, MACRO_FUEL, Outcome, Vm};

pub const PRELUDE: &str = include_str!("prelude.lisp");

fn ok(value: Value) -> Result<Outcome> {
    Ok(Outcome::Value(value))
}

fn int(heap: &Heap, value: Value) -> Result<i64> {
    match value {
        Value::Int(n) => Ok(n),
        Value::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Ok(f as i64),
        other => bail!("expected an integer, got {}", heap.type_name(other)),
    }
}

fn index(heap: &Heap, value: Value) -> Result<usize> {
    match int(heap, value)? {
        n if n >= 0 => Ok(n as usize),
        n => bail!("index {n} is negative"),
    }
}

fn float(heap: &Heap, value: Value) -> Result<f64> {
    match value {
        Value::Int(n) => Ok(n as f64),
        Value::Float(f) => Ok(f),
        other => bail!("expected a number, got {}", heap.type_name(other)),
    }
}

fn text(heap: &Heap, value: Value) -> Result<&str> {
    match heap.as_str(value) {
        Some(s) => Ok(s),
        None => bail!("expected a string, got {}", heap.type_name(value)),
    }
}

fn pid(heap: &Heap, value: Value) -> Result<u32> {
    match value {
        Value::Int(n) if n > 0 && n <= u32::MAX as i64 => Ok(n as u32),
        other => bail!("expected a process id, got {}", print::to_string(heap, other, true)),
    }
}

// ---- numbers ---------------------------------------------------------------

#[derive(Clone, Copy)]
enum Num {
    I(i64),
    F(f64),
}

fn num(heap: &Heap, value: Value) -> Result<Num> {
    match value {
        Value::Int(n) => Ok(Num::I(n)),
        Value::Float(f) => Ok(Num::F(f)),
        other => bail!("expected a number, got {}", heap.type_name(other)),
    }
}

impl Num {
    fn value(self) -> Value {
        match self {
            Num::I(n) => Value::Int(n),
            Num::F(f) => Value::Float(f),
        }
    }

    fn f(self) -> f64 {
        match self {
            Num::I(n) => n as f64,
            Num::F(f) => f,
        }
    }
}

fn arith(a: Num, b: Num, ints: fn(i64, i64) -> Option<i64>, floats: fn(f64, f64) -> f64) -> Result<Num> {
    match (a, b) {
        (Num::I(x), Num::I(y)) => match ints(x, y) {
            Some(n) => Ok(Num::I(n)),
            None => bail!("integer overflow"),
        },
        _ => Ok(Num::F(floats(a.f(), b.f()))),
    }
}

fn fold(
    cx: &Cx<'_>,
    args: &[Value],
    unit: i64,
    ints: fn(i64, i64) -> Option<i64>,
    floats: fn(f64, f64) -> f64,
) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let mut total = match args.first() {
        Some(first) => num(heap, *first)?,
        None => Num::I(unit),
    };
    for arg in args.iter().skip(1) {
        total = arith(total, num(heap, *arg)?, ints, floats)?;
    }
    ok(total.value())
}

fn add(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    fold(cx, args, 0, i64::checked_add, |a, b| a + b)
}

fn sub(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    if let [only] = args {
        return ok(arith(Num::I(0), num(cx.vm.heap(), *only)?, i64::checked_sub, |a, b| a - b)?.value());
    }
    fold(cx, args, 0, i64::checked_sub, |a, b| a - b)
}

fn mul(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    fold(cx, args, 1, i64::checked_mul, |a, b| a * b)
}

fn divide(a: Num, b: Num) -> Result<Num> {
    match (a, b) {
        (Num::I(_), Num::I(0)) => bail!("division by zero"),
        // Whole results stay integers; anything else becomes a float.
        (Num::I(x), Num::I(y)) if x % y == 0 => Ok(Num::I(x / y)),
        _ => Ok(Num::F(a.f() / b.f())),
    }
}

fn div(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let first = num(heap, args[0])?;
    if args.len() == 1 {
        return ok(divide(Num::I(1), first)?.value());
    }
    let mut total = first;
    for arg in &args[1..] {
        total = divide(total, num(heap, *arg)?)?;
    }
    ok(total.value())
}

fn int_pair(cx: &Cx<'_>, args: &[Value]) -> Result<(i64, i64)> {
    let heap = cx.vm.heap();
    let (a, b) = (int(heap, args[0])?, int(heap, args[1])?);
    if b == 0 {
        bail!("division by zero");
    }
    Ok((a, b))
}

fn quot(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let (a, b) = int_pair(cx, args)?;
    ok(Value::Int(a.wrapping_div(b)))
}

fn rem(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let (a, b) = int_pair(cx, args)?;
    ok(Value::Int(a.wrapping_rem(b)))
}

/// Like `rem`, but the result has the sign of the divisor.
fn modulo(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let (a, b) = int_pair(cx, args)?;
    let r = a.wrapping_rem(b);
    ok(Value::Int(if r != 0 && (r < 0) != (b < 0) { r + b } else { r }))
}

/// Orders numbers with numbers and strings with strings.
fn compare(heap: &Heap, a: Value, b: Value) -> Result<Ordering> {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => Ok(x.cmp(&y)),
        (Value::Int(_) | Value::Float(_), Value::Int(_) | Value::Float(_)) => {
            Ok(float(heap, a)?.partial_cmp(&float(heap, b)?).unwrap_or(Ordering::Equal))
        }
        (Value::Key(x), Value::Key(y)) | (Value::Sym(x), Value::Sym(y)) => Ok(heap.name(x).cmp(heap.name(y))),
        _ => match (heap.as_str(a), heap.as_str(b)) {
            (Some(x), Some(y)) => Ok(x.cmp(y)),
            _ => bail!("cannot compare {} with {}", heap.type_name(a), heap.type_name(b)),
        },
    }
}

fn chain(cx: &Cx<'_>, args: &[Value], accept: fn(Ordering) -> bool) -> Result<Outcome> {
    let heap = cx.vm.heap();
    for pair in args.windows(2) {
        if !accept(compare(heap, pair[0], pair[1])?) {
            return ok(Value::Bool(false));
        }
    }
    ok(Value::Bool(true))
}

fn lt(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    chain(cx, args, Ordering::is_lt)
}

fn le(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    chain(cx, args, Ordering::is_le)
}

fn gt(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    chain(cx, args, Ordering::is_gt)
}

fn ge(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    chain(cx, args, Ordering::is_ge)
}

fn eq(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    ok(Value::Bool(args.windows(2).all(|pair| heap.equal(pair[0], pair[1]))))
}

fn not_eq(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(Value::Bool(!cx.vm.heap().equal(args[0], args[1])))
}

fn not(_: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(Value::Bool(!args[0].truthy()))
}

fn extreme(cx: &Cx<'_>, args: &[Value], keep: Ordering) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let mut best = args[0];
    num(heap, best)?;
    for arg in &args[1..] {
        num(heap, *arg)?;
        if compare(heap, *arg, best)? == keep {
            best = *arg;
        }
    }
    ok(best)
}

fn min(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    extreme(cx, args, Ordering::Less)
}

fn max(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    extreme(cx, args, Ordering::Greater)
}

fn abs(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(match num(cx.vm.heap(), args[0])? {
        Num::I(n) => Value::Int(n.wrapping_abs()),
        Num::F(f) => Value::Float(f.abs()),
    })
}

fn to_int(f: f64) -> Result<Value> {
    if f.is_finite() && f.abs() < 9.0e18 {
        Ok(Value::Int(f as i64))
    } else {
        bail!("{} does not fit an integer", print::float_to_string(f))
    }
}

fn floor(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(to_int(float(cx.vm.heap(), args[0])?.floor())?)
}

fn ceil(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(to_int(float(cx.vm.heap(), args[0])?.ceil())?)
}

fn round(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(to_int(float(cx.vm.heap(), args[0])?.round())?)
}

fn sqrt(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(Value::Float(float(cx.vm.heap(), args[0])?.sqrt()))
}

fn sin(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(Value::Float(float(cx.vm.heap(), args[0])?.sin()))
}

fn cos(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(Value::Float(float(cx.vm.heap(), args[0])?.cos()))
}

fn atan2(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    ok(Value::Float(float(heap, args[0])?.atan2(float(heap, args[1])?)))
}

fn pow(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    if let (Value::Int(base), Value::Int(exp)) = (args[0], args[1])
        && (0..=u32::MAX as i64).contains(&exp)
    {
        return match base.checked_pow(exp as u32) {
            Some(n) => ok(Value::Int(n)),
            None => bail!("integer overflow"),
        };
    }
    ok(Value::Float(float(heap, args[0])?.powf(float(heap, args[1])?)))
}

/// `(int x)` truncates a number or parses a string; `nil` if it is not one.
fn to_integer(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    ok(match args[0] {
        Value::Int(n) => Value::Int(n),
        Value::Float(f) => to_int(f.trunc())?,
        other => match heap.as_str(other) {
            Some(s) => s.trim().parse::<i64>().map(Value::Int).unwrap_or(Value::Nil),
            None => bail!("expected a number or string, got {}", heap.type_name(other)),
        },
    })
}

fn to_float(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    ok(match args[0] {
        Value::Int(n) => Value::Float(n as f64),
        Value::Float(f) => Value::Float(f),
        other => match heap.as_str(other) {
            Some(s) => s.trim().parse::<f64>().map(Value::Float).unwrap_or(Value::Nil),
            None => bail!("expected a number or string, got {}", heap.type_name(other)),
        },
    })
}

fn rand(cx: &mut Cx<'_>, _: &[Value]) -> Result<Outcome> {
    ok(Value::Float((cx.vm.next_random() >> 11) as f64 / (1u64 << 53) as f64))
}

fn rand_int(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let bound = int(cx.vm.heap(), args[0])?;
    if bound <= 0 {
        bail!("the bound must be positive");
    }
    ok(Value::Int((cx.vm.next_random() % bound as u64) as i64))
}

// ---- types -----------------------------------------------------------------

fn type_of(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let name = cx.vm.heap().type_name(args[0]);
    ok(cx.vm.keyword(name))
}

macro_rules! predicate {
    ($name:ident, |$heap:ident, $value:ident| $test:expr) => {
        fn $name(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
            let $heap = cx.vm.heap();
            let $value = args[0];
            let _ = $heap;
            ok(Value::Bool($test))
        }
    };
}

predicate!(is_nil, |heap, v| v.is_nil());
predicate!(is_number, |heap, v| matches!(v, Value::Int(_) | Value::Float(_)));
predicate!(is_int, |heap, v| matches!(v, Value::Int(_)));
predicate!(is_float, |heap, v| matches!(v, Value::Float(_)));
predicate!(is_bool, |heap, v| matches!(v, Value::Bool(_)));
predicate!(is_symbol, |heap, v| matches!(v, Value::Sym(_)));
predicate!(is_keyword, |heap, v| matches!(v, Value::Key(_)));
predicate!(is_string, |heap, v| heap.as_str(v).is_some());
predicate!(is_list, |heap, v| v.is_nil() || heap.as_pair(v).is_some());
predicate!(is_vector, |heap, v| heap.as_vector(v).is_some());
predicate!(is_table, |heap, v| heap.as_table(v).is_some());
predicate!(is_fn, |heap, v| heap.is_fn(v));

// ---- collections -----------------------------------------------------------

fn cons(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap_mut();
    let tail = match heap.as_vector(args[1]) {
        Some(items) => {
            let items = items.clone();
            heap.list(&items)?
        }
        None => args[1],
    };
    if !tail.is_nil() && heap.as_pair(tail).is_none() {
        bail!("expected a list or vector, got {}", heap.type_name(tail));
    }
    ok(heap.cons(args[0], tail)?)
}

fn list(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(cx.vm.heap_mut().list(args)?)
}

fn vector(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(cx.vm.heap_mut().vector(args.to_vec())?)
}

fn table(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    if !args.len().is_multiple_of(2) {
        bail!("needs a value for every key");
    }
    let heap = cx.vm.heap_mut();
    let table = heap.table(Table::new())?;
    for pair in args.chunks(2) {
        heap.table_put(table, pair[0], pair[1]);
    }
    ok(table)
}

fn items(cx: &mut Cx<'_>, value: Value) -> Result<Vec<Value>> {
    let items = cx.vm.heap().seq_to_vec(value)?;
    cx.vm.charge(items.len());
    Ok(items)
}

fn vec(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let items = items(cx, args[0])?;
    ok(cx.vm.heap_mut().vector(items)?)
}

fn seq(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    if args[0].is_nil() || cx.vm.heap().as_pair(args[0]).is_some() {
        return ok(args[0]);
    }
    let items = items(cx, args[0])?;
    ok(cx.vm.heap_mut().list(&items)?)
}

fn first(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    ok(match args[0] {
        Value::Nil => Value::Nil,
        value => match (heap.as_pair(value), heap.as_vector(value)) {
            (Some((head, _)), _) => head,
            (_, Some(items)) => items.first().copied().unwrap_or(Value::Nil),
            _ => bail!("expected a list or vector, got {}", heap.type_name(value)),
        },
    })
}

fn rest(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let value = args[0];
    if value.is_nil() {
        return ok(Value::Nil);
    }
    if let Some((_, tail)) = cx.vm.heap().as_pair(value) {
        return ok(tail);
    }
    let items = items(cx, value)?;
    ok(cx.vm.heap_mut().list(items.get(1..).unwrap_or(&[]))?)
}

fn count(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let value = args[0];
    let n = if value.is_nil() {
        0
    } else if let Some(items) = heap.as_vector(value) {
        items.len()
    } else if let Some(table) = heap.as_table(value) {
        table.len()
    } else if let Some(s) = heap.as_str(value) {
        s.chars().count()
    } else if let Some(items) = heap.list_to_vec(value) {
        // The only kind that has to be walked.
        cx.vm.charge(items.len() / 4);
        items.len()
    } else {
        bail!("cannot count a {}", heap.type_name(value));
    };
    ok(Value::Int(n as i64))
}

fn is_empty(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let value = args[0];
    ok(Value::Bool(if value.is_nil() {
        true
    } else if let Some(items) = heap.as_vector(value) {
        items.is_empty()
    } else if let Some(table) = heap.as_table(value) {
        table.is_empty()
    } else if let Some(s) = heap.as_str(value) {
        s.is_empty()
    } else if heap.as_pair(value).is_some() {
        false
    } else {
        bail!("expected a collection, got {}", heap.type_name(value));
    }))
}

/// `(nth coll i)`: the element at `i`; an error if there is none, unless a
/// default is given.
fn nth(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let at = int(cx.vm.heap(), args[1])?;
    let found = if at < 0 {
        None
    } else if let Some(items) = cx.vm.heap().as_vector(args[0]) {
        items.get(at as usize).copied()
    } else if let Some(s) = cx.vm.heap().as_str(args[0]) {
        let c = s.chars().nth(at as usize);
        match c {
            Some(c) => Some(cx.vm.heap_mut().string(c.encode_utf8(&mut [0; 4]))?),
            None => None,
        }
    } else {
        let items = items(cx, args[0])?;
        items.get(at as usize).copied()
    };
    match (found, args.get(2)) {
        (Some(value), _) => ok(value),
        (None, Some(default)) => ok(*default),
        (None, None) => bail!("index {at} is out of range"),
    }
}

/// `(get coll key default?)`: look up a table key or a vector index.
fn get(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let found = if let Some(table) = heap.as_table(args[0]) {
        heap.table_get(table, args[1])
    } else if let Some(items) = heap.as_vector(args[0]) {
        match args[1] {
            Value::Int(n) if n >= 0 => items.get(n as usize).copied(),
            _ => None,
        }
    } else if args[0].is_nil() {
        None
    } else {
        bail!("expected a table or vector, got {}", heap.type_name(args[0]));
    };
    ok(found.unwrap_or(args.get(2).copied().unwrap_or(Value::Nil)))
}

/// `(put! coll key value)`: set a table key or a vector index.
fn put(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap_mut();
    if heap.as_table(args[0]).is_some() {
        heap.table_put(args[0], args[1], args[2]);
    } else if heap.as_vector(args[0]).is_some() {
        let at = index(heap, args[1])?;
        let items = heap.as_vector_mut(args[0]).expect("checked above");
        match at.cmp(&items.len()) {
            Ordering::Less => items[at] = args[2],
            Ordering::Equal => {
                items.push(args[2]);
                heap.grew(16);
            }
            Ordering::Greater => bail!("index {at} is out of range"),
        }
    } else {
        bail!("expected a table or vector, got {}", heap.type_name(args[0]));
    }
    ok(args[0])
}

fn push(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap_mut();
    let Some(items) = heap.as_vector_mut(args[0]) else {
        bail!("expected a vector, got {}", heap.type_name(args[0]));
    };
    items.extend_from_slice(&args[1..]);
    heap.grew(16 * (args.len() - 1));
    ok(args[0])
}

fn pop(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap_mut();
    let Some(items) = heap.as_vector_mut(args[0]) else {
        bail!("expected a vector, got {}", heap.type_name(args[0]));
    };
    ok(items.pop().unwrap_or(Value::Nil))
}

/// `(insert! vector i x)`: puts `x` at index `i`, moving the rest up.
fn insert(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap_mut();
    let at = index(heap, args[1])?;
    let Some(items) = heap.as_vector_mut(args[0]) else {
        bail!("expected a vector, got {}", heap.type_name(args[0]));
    };
    if at > items.len() {
        bail!("index {at} is out of range");
    }
    items.insert(at, args[2]);
    let moved = items.len() - at;
    heap.grew(16);
    cx.vm.charge(moved / 8);
    ok(args[0])
}

/// `(del! coll key)`: remove a table key or a vector index.
fn del(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap_mut();
    if heap.as_table(args[0]).is_some() {
        let key = heap.table_key(args[1]);
        heap.as_table_mut(args[0]).expect("checked above").remove(&key);
    } else if heap.as_vector(args[0]).is_some() {
        let at = index(heap, args[1])?;
        let items = heap.as_vector_mut(args[0]).expect("checked above");
        if at < items.len() {
            items.remove(at);
        }
    } else {
        bail!("expected a table or vector, got {}", heap.type_name(args[0]));
    }
    ok(args[0])
}

fn keys(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap_mut();
    let Some(table) = heap.as_table(args[0]) else {
        bail!("expected a table, got {}", heap.type_name(args[0]));
    };
    let keys: Vec<Value> = table.values().map(|(key, _)| *key).collect();
    cx.vm.charge(keys.len());
    ok(cx.vm.heap_mut().vector(keys)?)
}

fn vals(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap_mut();
    let Some(table) = heap.as_table(args[0]) else {
        bail!("expected a table, got {}", heap.type_name(args[0]));
    };
    let values: Vec<Value> = table.values().map(|(_, value)| *value).collect();
    cx.vm.charge(values.len());
    ok(cx.vm.heap_mut().vector(values)?)
}

fn contains(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let Some(table) = heap.as_table(args[0]) else {
        bail!("expected a table, got {}", heap.type_name(args[0]));
    };
    ok(Value::Bool(heap.table_get(table, args[1]).is_some()))
}

/// `(index-of coll x)`: where `x` first occurs in a list, vector or string.
fn index_of(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    if let Some(haystack) = cx.vm.heap().as_str(args[0]) {
        let needle = text(cx.vm.heap(), args[1])?;
        return ok(match haystack.find(needle) {
            Some(bytes) => Value::Int(haystack[..bytes].chars().count() as i64),
            None => Value::Nil,
        });
    }
    let items = items(cx, args[0])?;
    let heap = cx.vm.heap();
    ok(items.iter().position(|item| heap.equal(*item, args[1])).map(|i| Value::Int(i as i64)).unwrap_or(Value::Nil))
}

fn concat(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let mut all = Vec::new();
    for arg in args {
        all.extend(items(cx, *arg)?);
    }
    ok(cx.vm.heap_mut().list(&all)?)
}

fn reverse(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    if let Some(s) = cx.vm.heap().as_str(args[0]) {
        let reversed: String = s.chars().rev().collect();
        return ok(cx.vm.heap_mut().string(&reversed)?);
    }
    let is_vector = cx.vm.heap().as_vector(args[0]).is_some();
    let mut items = items(cx, args[0])?;
    items.reverse();
    let heap = cx.vm.heap_mut();
    ok(if is_vector { heap.vector(items)? } else { heap.list(&items)? })
}

/// `(range end)`, `(range start end)`, `(range start end step)`.
fn range(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let (start, end, step) = match args {
        [end] => (0, int(heap, *end)?, 1),
        [start, end] => (int(heap, *start)?, int(heap, *end)?, 1),
        [start, end, step] => (int(heap, *start)?, int(heap, *end)?, int(heap, *step)?),
        _ => unreachable!("arity is checked by the caller"),
    };
    if step == 0 {
        bail!("the step must not be zero");
    }
    let span = if step > 0 { end.saturating_sub(start) } else { start.saturating_sub(end) };
    let count = if span <= 0 { 0 } else { (span - 1) / step.abs() + 1 };
    if count > 1_000_000 {
        bail!("range of {count} elements is too long");
    }
    cx.vm.charge(count as usize);
    let items: Vec<Value> = (0..count).map(|i| Value::Int(start + i * step)).collect();
    ok(cx.vm.heap_mut().list(&items)?)
}

/// `(slice coll start end?)`: part of a vector, list or string.
fn slice(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let start = index(cx.vm.heap(), args[1])?;
    let end = match args.get(2) {
        Some(Value::Nil) | None => usize::MAX,
        Some(end) => index(cx.vm.heap(), *end)?,
    };
    if let Some(s) = cx.vm.heap().as_str(args[0]) {
        let part: String = s.chars().skip(start).take(end.saturating_sub(start)).collect();
        cx.vm.charge(part.len() / 8);
        return ok(cx.vm.heap_mut().string(&part)?);
    }
    let is_vector = cx.vm.heap().as_vector(args[0]).is_some();
    let items = items(cx, args[0])?;
    let end = end.min(items.len());
    let part = if start < end { &items[start..end] } else { &[][..] };
    let heap = cx.vm.heap_mut();
    ok(if is_vector { heap.vector(part.to_vec())? } else { heap.list(part)? })
}

/// `(sort coll)`: ascending order of numbers or strings. Stable.
fn sort(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let is_vector = cx.vm.heap().as_vector(args[0]).is_some();
    let mut items = items(cx, args[0])?;
    cx.vm.charge(items.len() * 4);
    let heap = cx.vm.heap();
    let mut failure = None;
    items.sort_by(|a, b| match compare(heap, *a, *b) {
        Ok(order) => order,
        Err(error) => {
            failure.get_or_insert(error);
            Ordering::Equal
        }
    });
    if let Some(error) = failure {
        return Err(error);
    }
    let heap = cx.vm.heap_mut();
    ok(if is_vector { heap.vector(items)? } else { heap.list(&items)? })
}

/// `(sort-pairs pairs)`: sorts a vector of `[key value]` by key and returns
/// the values. The building block for `sort-by`.
fn sort_pairs(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let pairs = items(cx, args[0])?;
    cx.vm.charge(pairs.len() * 4);
    let heap = cx.vm.heap();
    let mut keyed = Vec::with_capacity(pairs.len());
    for pair in pairs {
        match heap.as_vector(pair).map(Vec::as_slice) {
            Some([key, value]) => keyed.push((*key, *value)),
            _ => bail!("expected [key value] pairs"),
        }
    }
    let mut failure = None;
    keyed.sort_by(|a, b| match compare(heap, a.0, b.0) {
        Ok(order) => order,
        Err(error) => {
            failure.get_or_insert(error);
            Ordering::Equal
        }
    });
    if let Some(error) = failure {
        return Err(error);
    }
    let values: Vec<Value> = keyed.into_iter().map(|(_, value)| value).collect();
    ok(cx.vm.heap_mut().vector(values)?)
}

/// `(copy coll)`: a new vector or table with the same elements.
fn copy(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap_mut();
    if let Some(items) = heap.as_vector(args[0]) {
        let items = items.clone();
        cx.vm.charge(items.len());
        return ok(cx.vm.heap_mut().vector(items)?);
    }
    if let Some(table) = heap.as_table(args[0]) {
        let table = table.clone();
        cx.vm.charge(table.len() * 2);
        let copy = cx.vm.heap_mut().table(Table::new())?;
        for (key, value) in table.into_values() {
            cx.vm.heap_mut().table_put(copy, key, value);
        }
        return ok(copy);
    }
    ok(args[0])
}

// ---- strings ---------------------------------------------------------------

fn str_(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let mut out = String::new();
    for arg in args {
        if !arg.is_nil() {
            print::print(cx.vm.heap(), *arg, false, &mut out);
        }
    }
    cx.vm.charge(out.len() / 8);
    ok(cx.vm.heap_mut().string(&out)?)
}

fn pr_str(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let mut out = String::new();
    for (i, arg) in args.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        print::print(cx.vm.heap(), *arg, true, &mut out);
    }
    cx.vm.charge(out.len() / 8);
    ok(cx.vm.heap_mut().string(&out)?)
}

/// `(split s sep)`: the pieces of `s` between occurrences of `sep`. With an
/// empty separator, its characters.
fn split(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let (s, sep) = (text(heap, args[0])?, text(heap, args[1])?);
    let parts: Vec<String> =
        if sep.is_empty() { s.chars().map(String::from).collect() } else { s.split(sep).map(String::from).collect() };
    cx.vm.charge(parts.len() + s.len() / 8);
    let mut values = Vec::with_capacity(parts.len());
    for part in parts {
        values.push(cx.vm.heap_mut().string(&part)?);
    }
    ok(cx.vm.heap_mut().vector(values)?)
}

/// `(join sep coll)`: the elements of `coll` as text, separated by `sep`.
fn join(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let sep = text(cx.vm.heap(), args[0])?.to_string();
    let items = items(cx, args[1])?;
    let mut out = String::new();
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push_str(&sep);
        }
        print::print(cx.vm.heap(), *item, false, &mut out);
    }
    cx.vm.charge(out.len() / 8);
    ok(cx.vm.heap_mut().string(&out)?)
}

fn map_text(cx: &mut Cx<'_>, value: Value, f: fn(&str) -> String) -> Result<Outcome> {
    let out = f(text(cx.vm.heap(), value)?);
    cx.vm.charge(out.len() / 8);
    ok(cx.vm.heap_mut().string(&out)?)
}

fn upper(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    map_text(cx, args[0], str::to_uppercase)
}

fn lower(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    map_text(cx, args[0], str::to_lowercase)
}

fn trim(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    map_text(cx, args[0], |s| s.trim().to_string())
}

fn starts_with(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    ok(Value::Bool(text(heap, args[0])?.starts_with(text(heap, args[1])?)))
}

fn ends_with(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    ok(Value::Bool(text(heap, args[0])?.ends_with(text(heap, args[1])?)))
}

fn replace(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let (s, from, to) = (text(heap, args[0])?, text(heap, args[1])?, text(heap, args[2])?);
    if from.is_empty() {
        return ok(args[0]);
    }
    let out = s.replace(from, to);
    if out.len() > heap.limit() {
        return Err(Error::OutOfMemory);
    }
    cx.vm.charge(out.len() / 8);
    ok(cx.vm.heap_mut().string(&out)?)
}

fn pad(cx: &mut Cx<'_>, args: &[Value], left: bool) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let s = print::to_string(heap, args[0], false);
    let width = index(heap, args[1])?.min(4096);
    let missing = width.saturating_sub(s.chars().count());
    let fill = " ".repeat(missing);
    let out = if left { format!("{fill}{s}") } else { format!("{s}{fill}") };
    ok(cx.vm.heap_mut().string(&out)?)
}

/// `(pad-left x width)`: `x` as text, right-aligned in `width` columns.
fn pad_left(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    pad(cx, args, true)
}

/// `(pad-right x width)`: `x` as text, left-aligned in `width` columns.
fn pad_right(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    pad(cx, args, false)
}

/// `(char-code s)`: the code point of the first character of `s`.
fn char_code(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(text(cx.vm.heap(), args[0])?.chars().next().map(|c| Value::Int(c as i64)).unwrap_or(Value::Nil))
}

/// `(char n)`: the one-character string with code point `n`.
fn char_(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let code = int(cx.vm.heap(), args[0])?;
    match u32::try_from(code).ok().and_then(char::from_u32) {
        Some(c) => ok(cx.vm.heap_mut().string(c.encode_utf8(&mut [0; 4]))?),
        None => bail!("{code} is not a character code"),
    }
}

// ---- symbols, reading, evaluating -----------------------------------------

fn symbol(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let name = text(cx.vm.heap(), args[0])?.to_string();
    ok(Value::Sym(cx.vm.intern(&name)))
}

fn keyword(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let name = match args[0] {
        Value::Key(_) => return ok(args[0]),
        Value::Sym(s) => return ok(Value::Key(s)),
        other => text(cx.vm.heap(), other)?.to_string(),
    };
    ok(cx.vm.keyword(&name))
}

/// `(name x)`: the text of a symbol, keyword or string.
fn name(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    match args[0] {
        Value::Sym(s) | Value::Key(s) => {
            let name = cx.vm.heap().name(s).to_string();
            ok(cx.vm.heap_mut().string(&name)?)
        }
        other => {
            text(cx.vm.heap(), other)?;
            ok(other)
        }
    }
}

/// `(bound? 'name)`: whether a global of that name is defined.
fn is_bound(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    match args[0] {
        Value::Sym(symbol) => ok(Value::Bool(cx.vm.global_by_symbol(symbol).is_some())),
        other => bail!("expected a symbol, got {}", cx.vm.heap().type_name(other)),
    }
}

/// `(resolve 'name)`: the value of the global of that name, or `nil`.
fn resolve(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    match args[0] {
        Value::Sym(symbol) => ok(cx.vm.global_by_symbol(symbol).unwrap_or(Value::Nil)),
        other => bail!("expected a symbol, got {}", cx.vm.heap().type_name(other)),
    }
}

fn gensym(cx: &mut Cx<'_>, _: &[Value]) -> Result<Outcome> {
    let n = cx.vm.next_gensym();
    ok(Value::Sym(cx.vm.intern(&format!("g#{n}"))))
}

fn read_forms(cx: &mut Cx<'_>, source: Value) -> Result<Vec<Value>> {
    let source = text(cx.vm.heap(), source)?.to_string();
    cx.vm.charge(source.len());
    match read::read_all(cx.vm.heap_mut(), &source) {
        Ok(forms) => Ok(forms),
        Err(error) => bail!("{error}"),
    }
}

/// `(read-string s)`: the first form in `s`, or `nil` if there is none.
fn read_string(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(read_forms(cx, args[0])?.first().copied().unwrap_or(Value::Nil))
}

/// `(read-all s)`: a list of every form in `s`.
fn read_all(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let forms = read_forms(cx, args[0])?;
    ok(cx.vm.heap_mut().list(&forms)?)
}

/// `(complete? s)`: false if `s` ends in the middle of a form, so that a
/// prompt knows to ask for another line.
fn is_complete(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let source = text(cx.vm.heap(), args[0])?.to_string();
    cx.vm.charge(source.len());
    ok(Value::Bool(!matches!(read::read_all(cx.vm.heap_mut(), &source), Err(error) if error.incomplete)))
}

fn eval(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let thunk = cx.vm.compile(cx.host, args[0])?;
    Ok(Outcome::Call(thunk, Vec::new()))
}

/// `(macroexpand form)`: expands the macro call at the head of `form` once.
fn macroexpand(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let Some(items) = cx.vm.heap().list_to_vec(args[0]) else {
        return ok(args[0]);
    };
    let expander = match items.first() {
        Some(Value::Sym(head)) => cx.vm.macro_for(*head),
        _ => None,
    };
    match expander {
        Some(expander) => ok(cx.vm.eval_sync(cx.host, expander, &items[1..], MACRO_FUEL)?),
        None => ok(args[0]),
    }
}

/// `(apply f a b ... coll)`: calls `f` with `a b ...` followed by the
/// elements of `coll`.
fn apply(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let (last, leading) = args[1..].split_last().expect("arity is checked by the caller");
    let mut all = leading.to_vec();
    all.extend(items(cx, *last)?);
    Ok(Outcome::Call(args[0], all))
}

fn error(_: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    Err(Error::Thrown(args[0]))
}

// ---- processes -------------------------------------------------------------

fn spawn(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    if !cx.vm.heap().is_fn(args[0]) {
        bail!("expected a function, got {}", cx.vm.heap().type_name(args[0]));
    }
    ok(Value::Int(cx.vm.spawn(args[0], &args[1..])? as i64))
}

fn self_(cx: &mut Cx<'_>, _: &[Value]) -> Result<Outcome> {
    ok(Value::Int(cx.pid as i64))
}

fn send(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let target = pid(cx.vm.heap(), args[0])?;
    ok(Value::Bool(cx.vm.send(target, args[1])))
}

/// `(receive)`, `(receive tags)`, `(receive tags timeout)`: the next message.
///
/// `tags` selects messages: a keyword, or a vector of keywords, matched
/// against the message itself or, for a vector or list message, its first
/// element. Other messages stay in the mailbox. `nil` accepts anything.
/// With a timeout, in ticks, the result is `nil` if nothing arrives in time.
fn receive(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap();
    let tags = match args.first().copied() {
        None | Some(Value::Nil) => Vec::new(),
        Some(value) => match heap.as_vector(value) {
            Some(items) => items.clone(),
            None => vec![value],
        },
    };
    if tags.iter().any(|tag| matches!(tag, Value::Obj(_))) {
        bail!("tags must be keywords, symbols or numbers");
    }
    let timeout = match args.get(1) {
        None | Some(Value::Nil) => None,
        Some(ticks) => Some(int(heap, *ticks)?.max(0) as u64),
    };
    if let Some(message) = cx.vm.take_message(cx.pid, &tags) {
        return ok(message);
    }
    if timeout == Some(0) {
        return ok(Value::Nil);
    }
    Ok(Outcome::Receive { tags, timeout })
}

fn sleep(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let ticks = int(cx.vm.heap(), args[0])?.max(0) as u64;
    Ok(if ticks == 0 { Outcome::Yield(Value::Nil) } else { Outcome::Sleep(ticks, Value::Nil) })
}

fn yield_(_: &mut Cx<'_>, _: &[Value]) -> Result<Outcome> {
    Ok(Outcome::Yield(Value::Nil))
}

fn now(cx: &mut Cx<'_>, _: &[Value]) -> Result<Outcome> {
    ok(Value::Int(cx.vm.now() as i64))
}

/// `(monitor pid)`: when that process ends, the caller is sent
/// `[:down pid reason]`, where the reason is `:normal`, `:killed`, `:noproc`
/// or the text of the error.
fn monitor(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let target = pid(cx.vm.heap(), args[0])?;
    cx.vm.monitor(cx.pid, target);
    ok(args[0])
}

fn kill(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let target = pid(cx.vm.heap(), args[0])?;
    if target == cx.pid {
        return Ok(Outcome::Exit);
    }
    cx.vm.kill(target);
    ok(Value::Nil)
}

fn exit(_: &mut Cx<'_>, _: &[Value]) -> Result<Outcome> {
    Ok(Outcome::Exit)
}

fn is_alive(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    let target = pid(cx.vm.heap(), args[0])?;
    ok(Value::Bool(cx.vm.is_alive(target)))
}

fn processes(cx: &mut Cx<'_>, _: &[Value]) -> Result<Outcome> {
    let pids: Vec<Value> = cx.vm.pids().into_iter().map(|p| Value::Int(p as i64)).collect();
    ok(cx.vm.heap_mut().vector(pids)?)
}

/// `(memory)`: `[used limit]` in bytes.
fn memory(cx: &mut Cx<'_>, _: &[Value]) -> Result<Outcome> {
    let heap = cx.vm.heap_mut();
    let usage = vec![Value::Int(heap.bytes() as i64), Value::Int(heap.limit() as i64)];
    ok(heap.vector(usage)?)
}

fn is_closure(heap: &Heap, value: Value) -> bool {
    matches!(value, Value::Obj(r) if matches!(heap.get(r), Object::Closure { .. }))
}

/// `(globals)`: the names of everything defined, sorted.
fn globals(cx: &mut Cx<'_>, _: &[Value]) -> Result<Outcome> {
    let mut names = cx.vm.global_names();
    names.sort();
    cx.vm.charge(names.len() * 4);
    let mut values = Vec::with_capacity(names.len());
    for name in names {
        values.push(cx.vm.heap_mut().string(&name)?);
    }
    ok(cx.vm.heap_mut().vector(values)?)
}

/// `(native? f)`: whether `f` is built into the machine rather than written
/// in Lisp.
fn is_native(cx: &mut Cx<'_>, args: &[Value]) -> Result<Outcome> {
    ok(Value::Bool(cx.vm.heap().is_fn(args[0]) && !is_closure(cx.vm.heap(), args[0])))
}

pub fn install(vm: &mut Vm) {
    let any = None;
    let table: &[(&str, u8, Option<u8>, crate::vm::NativeFn)] = &[
        ("+", 0, any, add),
        ("-", 1, any, sub),
        ("*", 0, any, mul),
        ("/", 1, any, div),
        ("quot", 2, Some(2), quot),
        ("rem", 2, Some(2), rem),
        ("mod", 2, Some(2), modulo),
        ("<", 1, any, lt),
        ("<=", 1, any, le),
        (">", 1, any, gt),
        (">=", 1, any, ge),
        ("=", 1, any, eq),
        ("not=", 2, Some(2), not_eq),
        ("not", 1, Some(1), not),
        ("min", 1, any, min),
        ("max", 1, any, max),
        ("abs", 1, Some(1), abs),
        ("floor", 1, Some(1), floor),
        ("ceil", 1, Some(1), ceil),
        ("round", 1, Some(1), round),
        ("sqrt", 1, Some(1), sqrt),
        ("sin", 1, Some(1), sin),
        ("cos", 1, Some(1), cos),
        ("atan2", 2, Some(2), atan2),
        ("pow", 2, Some(2), pow),
        ("int", 1, Some(1), to_integer),
        ("float", 1, Some(1), to_float),
        ("rand", 0, Some(0), rand),
        ("rand-int", 1, Some(1), rand_int),
        ("type", 1, Some(1), type_of),
        ("nil?", 1, Some(1), is_nil),
        ("number?", 1, Some(1), is_number),
        ("int?", 1, Some(1), is_int),
        ("float?", 1, Some(1), is_float),
        ("boolean?", 1, Some(1), is_bool),
        ("symbol?", 1, Some(1), is_symbol),
        ("keyword?", 1, Some(1), is_keyword),
        ("string?", 1, Some(1), is_string),
        ("list?", 1, Some(1), is_list),
        ("vector?", 1, Some(1), is_vector),
        ("table?", 1, Some(1), is_table),
        ("fn?", 1, Some(1), is_fn),
        ("native?", 1, Some(1), is_native),
        ("cons", 2, Some(2), cons),
        ("list", 0, any, list),
        ("vector", 0, any, vector),
        ("table", 0, any, table),
        ("vec", 1, Some(1), vec),
        ("seq", 1, Some(1), seq),
        ("first", 1, Some(1), first),
        ("rest", 1, Some(1), rest),
        ("count", 1, Some(1), count),
        ("empty?", 1, Some(1), is_empty),
        ("nth", 2, Some(3), nth),
        ("get", 2, Some(3), get),
        ("put!", 3, Some(3), put),
        ("push!", 1, any, push),
        ("pop!", 1, Some(1), pop),
        ("insert!", 3, Some(3), insert),
        ("del!", 2, Some(2), del),
        ("keys", 1, Some(1), keys),
        ("vals", 1, Some(1), vals),
        ("contains?", 2, Some(2), contains),
        ("index-of", 2, Some(2), index_of),
        ("concat", 0, any, concat),
        ("reverse", 1, Some(1), reverse),
        ("range", 1, Some(3), range),
        ("slice", 2, Some(3), slice),
        ("sort", 1, Some(1), sort),
        ("sort-pairs", 1, Some(1), sort_pairs),
        ("copy", 1, Some(1), copy),
        ("str", 0, any, str_),
        ("pr-str", 0, any, pr_str),
        ("split", 2, Some(2), split),
        ("join", 2, Some(2), join),
        ("upper", 1, Some(1), upper),
        ("lower", 1, Some(1), lower),
        ("trim", 1, Some(1), trim),
        ("starts-with?", 2, Some(2), starts_with),
        ("ends-with?", 2, Some(2), ends_with),
        ("replace", 3, Some(3), replace),
        ("pad-left", 2, Some(2), pad_left),
        ("pad-right", 2, Some(2), pad_right),
        ("char-code", 1, Some(1), char_code),
        ("char", 1, Some(1), char_),
        ("symbol", 1, Some(1), symbol),
        ("keyword", 1, Some(1), keyword),
        ("name", 1, Some(1), name),
        ("gensym", 0, Some(0), gensym),
        ("bound?", 1, Some(1), is_bound),
        ("resolve", 1, Some(1), resolve),
        ("read-string", 1, Some(1), read_string),
        ("read-all", 1, Some(1), read_all),
        ("complete?", 1, Some(1), is_complete),
        ("eval", 1, Some(1), eval),
        ("macroexpand", 1, Some(1), macroexpand),
        ("apply", 2, any, apply),
        ("error", 1, Some(1), error),
        ("spawn", 1, any, spawn),
        ("self", 0, Some(0), self_),
        ("send", 2, Some(2), send),
        ("receive", 0, Some(2), receive),
        ("sleep", 1, Some(1), sleep),
        ("yield", 0, Some(0), yield_),
        ("now", 0, Some(0), now),
        ("monitor", 1, Some(1), monitor),
        ("kill", 1, Some(1), kill),
        ("exit", 0, Some(0), exit),
        ("alive?", 1, Some(1), is_alive),
        ("processes", 0, Some(0), processes),
        ("memory", 0, Some(0), memory),
        ("globals", 0, Some(0), globals),
    ];
    for (name, min, max, function) in table {
        vm.define_native(name, *min, *max, *function);
    }
}
