//! The printer: data to text.

use crate::heap::{Heap, MAX_DEPTH, Object, Value};

/// Output longer than this is cut short, so that printing a huge structure
/// cannot exhaust the host's memory.
const MAX_OUTPUT: usize = 64 << 10;

/// Appends `value` to `out`. With `readable`, strings are quoted and escaped
/// so that the reader gives back an equal value.
pub fn print(heap: &Heap, value: Value, readable: bool, out: &mut String) {
    print_at(heap, value, readable, out, 0);
}

pub fn to_string(heap: &Heap, value: Value, readable: bool) -> String {
    let mut out = String::new();
    print(heap, value, readable, &mut out);
    out
}

pub fn float_to_string(n: f64) -> String {
    if n.is_nan() {
        "nan".into()
    } else if n.is_infinite() {
        if n > 0.0 { "inf".into() } else { "-inf".into() }
    } else if n.fract() == 0.0 && n.abs() < 1.0e15 {
        format!("{n:.1}")
    } else {
        format!("{n}")
    }
}

fn print_at(heap: &Heap, value: Value, readable: bool, out: &mut String, depth: usize) {
    if out.len() > MAX_OUTPUT {
        return;
    }
    match value {
        Value::Nil => out.push_str("nil"),
        Value::Bool(b) => out.push_str(if b { "true" } else { "false" }),
        Value::Int(n) => out.push_str(&n.to_string()),
        Value::Float(n) => out.push_str(&float_to_string(n)),
        Value::Sym(s) => out.push_str(heap.name(s)),
        Value::Key(s) => {
            out.push(':');
            out.push_str(heap.name(s));
        }
        Value::Native(_) => out.push_str("#<fn>"),
        Value::Obj(r) => {
            if depth > MAX_DEPTH {
                out.push_str("...");
                return;
            }
            match heap.get(r) {
                Object::Str(s) if readable => {
                    out.push('"');
                    for c in s.chars() {
                        match c {
                            '"' => out.push_str("\\\""),
                            '\\' => out.push_str("\\\\"),
                            '\n' => out.push_str("\\n"),
                            '\t' => out.push_str("\\t"),
                            '\r' => out.push_str("\\r"),
                            '\u{1b}' => out.push_str("\\e"),
                            '\0' => out.push_str("\\0"),
                            c => out.push(c),
                        }
                    }
                    out.push('"');
                }
                Object::Str(s) => out.push_str(s),
                Object::Pair(..) => {
                    out.push('(');
                    let mut rest = value;
                    let mut first = true;
                    loop {
                        match heap.as_pair(rest) {
                            Some((head, tail)) => {
                                if !first {
                                    out.push(' ');
                                }
                                first = false;
                                print_at(heap, head, readable, out, depth + 1);
                                rest = tail;
                            }
                            None => {
                                if !rest.is_nil() {
                                    out.push_str(" . ");
                                    print_at(heap, rest, readable, out, depth + 1);
                                }
                                break;
                            }
                        }
                        if out.len() > MAX_OUTPUT {
                            break;
                        }
                    }
                    out.push(')');
                }
                Object::Vector(items) => {
                    out.push('[');
                    for (i, item) in items.iter().enumerate() {
                        if i > 0 {
                            out.push(' ');
                        }
                        print_at(heap, *item, readable, out, depth + 1);
                    }
                    out.push(']');
                }
                Object::Table(table) => {
                    out.push('{');
                    for (i, (key, item)) in table.values().enumerate() {
                        if i > 0 {
                            out.push(' ');
                        }
                        print_at(heap, *key, readable, out, depth + 1);
                        out.push(' ');
                        print_at(heap, *item, readable, out, depth + 1);
                    }
                    out.push('}');
                }
                Object::Closure { proto, .. } => {
                    let name = match heap.get(*proto) {
                        Object::Proto(p) => p.name,
                        _ => None,
                    };
                    match name {
                        Some(name) => {
                            out.push_str("#<fn ");
                            out.push_str(heap.name(name));
                            out.push('>');
                        }
                        None => out.push_str("#<fn>"),
                    }
                }
                Object::Proto(_) => out.push_str("#<code>"),
                Object::Cell(_) => out.push_str("#<cell>"),
            }
        }
    }
}
