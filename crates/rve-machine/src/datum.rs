//! Plain data that crosses between a machine and the world outside it.

use rve_lisp::{Table, Value, Vm};

/// A value with no ties to any machine's heap: what device calls take and
/// return, and what events carry.
#[derive(Clone, Debug, PartialEq)]
pub enum Datum {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    /// A keyword, such as `:ok`.
    Key(String),
    List(Vec<Datum>),
    Map(Vec<(Datum, Datum)>),
}

impl From<bool> for Datum {
    fn from(b: bool) -> Datum {
        Datum::Bool(b)
    }
}

impl From<i64> for Datum {
    fn from(n: i64) -> Datum {
        Datum::Int(n)
    }
}

impl From<&str> for Datum {
    fn from(s: &str) -> Datum {
        Datum::Str(s.into())
    }
}

impl From<String> for Datum {
    fn from(s: String) -> Datum {
        Datum::Str(s)
    }
}

impl Datum {
    pub fn key(name: &str) -> Datum {
        Datum::Key(name.into())
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Datum::Int(n) => Some(*n),
            Datum::Float(f) if f.fract() == 0.0 => Some(*f as i64),
            _ => None,
        }
    }

    /// The text of a string or keyword.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Datum::Str(s) | Datum::Key(s) => Some(s),
            _ => None,
        }
    }
}

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 4096;

/// Copies a Lisp value out of a machine. Functions cannot leave.
pub fn to_datum(vm: &Vm, value: Value) -> Result<Datum, String> {
    let mut nodes = 0;
    convert(vm, value, 0, &mut nodes)
}

fn convert(vm: &Vm, value: Value, depth: usize, nodes: &mut usize) -> Result<Datum, String> {
    *nodes += 1;
    if depth > MAX_DEPTH || *nodes > MAX_NODES {
        return Err("the value is too large to send".into());
    }
    let heap = vm.heap();
    Ok(match value {
        Value::Nil => Datum::Nil,
        Value::Bool(b) => Datum::Bool(b),
        Value::Int(n) => Datum::Int(n),
        Value::Float(f) => Datum::Float(f),
        Value::Key(s) | Value::Sym(s) => Datum::Key(heap.name(s).into()),
        Value::Native(_) => return Err("a function cannot be sent".into()),
        Value::Obj(_) => {
            if let Some(s) = heap.as_str(value) {
                Datum::Str(s.into())
            } else if let Some(table) = heap.as_table(value) {
                let mut entries = Vec::with_capacity(table.len());
                for (key, item) in table.values() {
                    entries.push((convert(vm, *key, depth + 1, nodes)?, convert(vm, *item, depth + 1, nodes)?));
                }
                Datum::Map(entries)
            } else if heap.is_fn(value) {
                return Err("a function cannot be sent".into());
            } else {
                let items = heap.seq_to_vec(value).map_err(|_| "this value cannot be sent".to_string())?;
                Datum::List(
                    items.into_iter().map(|item| convert(vm, item, depth + 1, nodes)).collect::<Result<_, _>>()?,
                )
            }
        }
    })
}

/// Copies data into a machine: lists become vectors, maps become tables.
pub fn from_datum(vm: &mut Vm, datum: &Datum) -> rve_lisp::Result<Value> {
    Ok(match datum {
        Datum::Nil => Value::Nil,
        Datum::Bool(b) => Value::Bool(*b),
        Datum::Int(n) => Value::Int(*n),
        Datum::Float(f) => Value::Float(*f),
        Datum::Str(s) => vm.heap_mut().string(s)?,
        Datum::Key(s) => vm.keyword(s),
        Datum::List(items) => {
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                values.push(from_datum(vm, item)?);
            }
            vm.heap_mut().vector(values)?
        }
        Datum::Map(entries) => {
            let table = vm.heap_mut().table(Table::new())?;
            for (key, item) in entries {
                let (key, item) = (from_datum(vm, key)?, from_datum(vm, item)?);
                vm.heap_mut().table_put(table, key, item);
            }
            table
        }
    })
}
