//! Values, heap objects and the garbage collector.
//!
//! Everything a program can reach lives in one [`Heap`]: strings, lists,
//! vectors, tables, closures and compiled code. Values are small and `Copy`;
//! anything larger is a [`Ref`] into the heap. Because the heap is plain data
//! with no pointers, a whole machine can be serialised mid-computation.
//!
//! Collection is mark and sweep, and only ever runs between two instructions
//! of the interpreter. Native code may therefore hold values in Rust locals
//! across allocations without registering them anywhere.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, Error>;

/// Why an evaluation stopped abnormally.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// A value raised by the program with `(error v)`.
    Thrown(Value),
    /// A runtime error raised by the interpreter or a native function.
    Msg(String),
    /// The heap is over its limit. Programs cannot catch this.
    OutOfMemory,
}

impl Error {
    pub fn msg(text: impl Into<String>) -> Error {
        Error::Msg(text.into())
    }
}

/// Returns early with an [`Error::Msg`] built like `format!`.
#[macro_export]
macro_rules! bail {
    ($($arg:tt)*) => {
        return Err($crate::Error::Msg(format!($($arg)*)))
    };
}

/// An interned name. Symbols and keywords share one table.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct Symbol(pub u32);

/// The address of a heap object.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct Ref(pub u32);

/// A Lisp value. `Nil` doubles as the empty list.
#[derive(Clone, Copy, PartialEq, Debug, Default, Serialize, Deserialize)]
pub enum Value {
    #[default]
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    Sym(Symbol),
    Key(Symbol),
    /// A function implemented by the host, by index into the native table.
    Native(u16),
    Obj(Ref),
}

impl Value {
    /// Everything is true except `nil` and `false`.
    pub fn truthy(self) -> bool {
        !matches!(self, Value::Nil | Value::Bool(false))
    }

    pub fn is_nil(self) -> bool {
        matches!(self, Value::Nil)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}

impl From<i64> for Value {
    fn from(n: i64) -> Value {
        Value::Int(n)
    }
}

impl From<f64> for Value {
    fn from(n: f64) -> Value {
        Value::Float(n)
    }
}

/// One instruction of the virtual machine. See `vm.rs` for what each does.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Op {
    Const(u32),
    Nil,
    Pop,
    GetLocal(u16),
    SetLocal(u16),
    GetUpval(u16),
    MakeBox,
    Unbox,
    SetBoxLocal(u16),
    SetBoxUpval(u16),
    GetGlobal(Symbol),
    SetGlobal(Symbol),
    Jump(u32),
    JumpIfFalse(u32),
    JumpIfFalseKeep(u32),
    JumpIfTrueKeep(u32),
    Call(u8),
    TailCall(u8),
    Return,
    Closure(u32),
    MakeVector(u16),
    MakeTable(u16),
    PushHandler(u32),
    PopHandler,
}

/// Where a closure finds a variable it closes over when it is created.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Capture {
    /// A slot of the creating function's frame.
    Local(u16),
    /// One of the creating function's own captured variables.
    Upval(u16),
}

/// A compiled function body.
#[derive(Debug, Serialize, Deserialize)]
pub struct Proto {
    pub name: Option<Symbol>,
    /// Required parameters.
    pub arity: u8,
    /// Whether extra arguments are collected into a list.
    pub variadic: bool,
    /// Frame slots: the callee, the parameters, then `let` variables.
    pub nlocals: u16,
    pub code: Vec<Op>,
    pub consts: Vec<Value>,
    pub captures: Vec<Capture>,
}

/// A table key. Strings are keyed by content, numbers by value, everything
/// else by identity. Iteration follows this ordering, so it is the same on
/// every run.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub enum TableKey {
    Nil,
    Bool(bool),
    Int(i64),
    Float(u64),
    Str(Box<str>),
    Sym(Symbol),
    Key(Symbol),
    Native(u16),
    Obj(Ref),
}

/// A table maps keys to `(original key, value)`.
pub type Table = BTreeMap<TableKey, (Value, Value)>;

#[derive(Debug, Serialize, Deserialize)]
pub enum Object {
    Str(Box<str>),
    Pair(Value, Value),
    Vector(Vec<Value>),
    Table(Table),
    Closure {
        proto: Ref,
        upvalues: Box<[Value]>,
    },
    Proto(Box<Proto>),
    /// A variable that is both closed over and assigned to.
    Cell(Value),
}

impl Object {
    /// An estimate of the memory the object occupies, for quotas.
    fn size(&self) -> usize {
        match self {
            Object::Str(s) => 24 + s.len(),
            Object::Pair(..) => 40,
            Object::Vector(v) => 32 + 16 * v.len(),
            Object::Table(t) => 48 + t.keys().map(key_size).sum::<usize>(),
            Object::Closure { upvalues, .. } => 32 + 16 * upvalues.len(),
            Object::Proto(p) => 96 + 8 * p.code.len() + 16 * p.consts.len() + 4 * p.captures.len(),
            Object::Cell(_) => 24,
        }
    }
}

/// The estimated size of one table entry.
fn key_size(key: &TableKey) -> usize {
    64 + match key {
        TableKey::Str(s) => s.len(),
        _ => 0,
    }
}

const MIN_THRESHOLD: usize = 64 << 10;

/// Nesting beyond this is treated as unequal / elided when printing, so that
/// self-referential vectors and tables cannot overflow the host stack.
pub const MAX_DEPTH: usize = 64;

#[derive(Serialize, Deserialize)]
pub struct Heap {
    slots: Vec<Option<Object>>,
    free: Vec<u32>,
    #[serde(skip)]
    marks: Vec<bool>,
    bytes: usize,
    threshold: usize,
    limit: usize,
    names: Vec<Box<str>>,
    name_bytes: usize,
    #[serde(skip)]
    ids: BTreeMap<Box<str>, u32>,
}

impl Heap {
    /// A heap that may hold about `limit` bytes of live data.
    pub fn new(limit: usize) -> Heap {
        Heap {
            slots: Vec::new(),
            free: Vec::new(),
            marks: Vec::new(),
            bytes: 0,
            threshold: MIN_THRESHOLD.min(limit),
            limit,
            names: Vec::new(),
            name_bytes: 0,
            ids: BTreeMap::new(),
        }
    }

    /// Rebuilds what is not stored in a snapshot.
    pub(crate) fn rebuild_index(&mut self) {
        self.ids = self.names.iter().enumerate().map(|(i, name)| (name.clone(), i as u32)).collect();
    }

    pub fn intern(&mut self, name: &str) -> Symbol {
        if let Some(&id) = self.ids.get(name) {
            return Symbol(id);
        }
        let id = self.names.len() as u32;
        self.names.push(name.into());
        self.ids.insert(name.into(), id);
        self.name_bytes += 48 + 2 * name.len();
        self.bytes += 48 + 2 * name.len();
        Symbol(id)
    }

    pub fn name(&self, symbol: Symbol) -> &str {
        &self.names[symbol.0 as usize]
    }

    /// Estimated bytes in use, including garbage not yet collected.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Whether enough has been allocated to make a collection worthwhile.
    pub fn needs_gc(&self) -> bool {
        self.bytes > self.threshold
    }

    /// Whether live data alone exceeds the limit. Meaningful after `collect`.
    pub fn over_limit(&self) -> bool {
        self.bytes > self.limit
    }

    /// Records that an existing object grew by about `bytes`.
    pub fn grew(&mut self, bytes: usize) {
        self.bytes += bytes;
    }

    pub fn alloc(&mut self, object: Object) -> Result<Ref> {
        let size = object.size();
        // Native code cannot be interrupted for a collection, so it is
        // allowed to overshoot, but not without bound.
        if self.bytes + size > self.limit.saturating_mul(2) {
            return Err(Error::OutOfMemory);
        }
        self.bytes += size;
        if let Some(index) = self.free.pop() {
            self.slots[index as usize] = Some(object);
            Ok(Ref(index))
        } else {
            self.slots.push(Some(object));
            Ok(Ref(self.slots.len() as u32 - 1))
        }
    }

    pub fn get(&self, r: Ref) -> &Object {
        self.slots[r.0 as usize].as_ref().expect("dangling heap reference")
    }

    pub fn get_mut(&mut self, r: Ref) -> &mut Object {
        self.slots[r.0 as usize].as_mut().expect("dangling heap reference")
    }

    /// Frees everything not reachable from `roots`.
    pub fn collect(&mut self, roots: Vec<Value>) {
        self.marks.clear();
        self.marks.resize(self.slots.len(), false);
        let mut pending: Vec<Ref> = Vec::new();
        let marks = &mut self.marks;
        let mut visit = |value: Value, pending: &mut Vec<Ref>| {
            if let Value::Obj(r) = value
                && !marks[r.0 as usize]
            {
                marks[r.0 as usize] = true;
                pending.push(r);
            }
        };
        for root in roots {
            visit(root, &mut pending);
        }
        while let Some(r) = pending.pop() {
            match self.slots[r.0 as usize].as_ref().expect("dangling heap reference") {
                Object::Str(_) => {}
                Object::Pair(a, b) => {
                    visit(*a, &mut pending);
                    visit(*b, &mut pending);
                }
                Object::Vector(items) => items.iter().for_each(|v| visit(*v, &mut pending)),
                Object::Table(table) => {
                    for (key, value) in table.values() {
                        visit(*key, &mut pending);
                        visit(*value, &mut pending);
                    }
                }
                Object::Closure { proto, upvalues } => {
                    visit(Value::Obj(*proto), &mut pending);
                    upvalues.iter().for_each(|v| visit(*v, &mut pending));
                }
                Object::Proto(proto) => proto.consts.iter().for_each(|v| visit(*v, &mut pending)),
                Object::Cell(value) => visit(*value, &mut pending),
            }
        }
        let mut live = self.name_bytes;
        for (index, slot) in self.slots.iter_mut().enumerate() {
            match slot {
                Some(object) if self.marks[index] => live += object.size(),
                Some(_) => {
                    *slot = None;
                    self.free.push(index as u32);
                }
                None => {}
            }
        }
        self.bytes = live;
        self.threshold = (live * 2).max(MIN_THRESHOLD).min(self.limit);
    }

    // ---- constructors ----------------------------------------------------

    pub fn string(&mut self, text: &str) -> Result<Value> {
        Ok(Value::Obj(self.alloc(Object::Str(text.into()))?))
    }

    pub fn cons(&mut self, head: Value, tail: Value) -> Result<Value> {
        Ok(Value::Obj(self.alloc(Object::Pair(head, tail))?))
    }

    pub fn list(&mut self, items: &[Value]) -> Result<Value> {
        self.list_with_tail(items, Value::Nil)
    }

    pub fn list_with_tail(&mut self, items: &[Value], tail: Value) -> Result<Value> {
        let mut list = tail;
        for item in items.iter().rev() {
            list = self.cons(*item, list)?;
        }
        Ok(list)
    }

    pub fn vector(&mut self, items: Vec<Value>) -> Result<Value> {
        Ok(Value::Obj(self.alloc(Object::Vector(items))?))
    }

    pub fn table(&mut self, table: Table) -> Result<Value> {
        Ok(Value::Obj(self.alloc(Object::Table(table))?))
    }

    // ---- accessors -------------------------------------------------------

    pub fn as_str(&self, value: Value) -> Option<&str> {
        match value {
            Value::Obj(r) => match self.get(r) {
                Object::Str(s) => Some(s),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn as_pair(&self, value: Value) -> Option<(Value, Value)> {
        match value {
            Value::Obj(r) => match self.get(r) {
                Object::Pair(a, b) => Some((*a, *b)),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn as_vector(&self, value: Value) -> Option<&Vec<Value>> {
        match value {
            Value::Obj(r) => match self.get(r) {
                Object::Vector(v) => Some(v),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn as_vector_mut(&mut self, value: Value) -> Option<&mut Vec<Value>> {
        match value {
            Value::Obj(r) => match self.get_mut(r) {
                Object::Vector(v) => Some(v),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn as_table(&self, value: Value) -> Option<&Table> {
        match value {
            Value::Obj(r) => match self.get(r) {
                Object::Table(t) => Some(t),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn as_table_mut(&mut self, value: Value) -> Option<&mut Table> {
        match value {
            Value::Obj(r) => match self.get_mut(r) {
                Object::Table(t) => Some(t),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn is_fn(&self, value: Value) -> bool {
        match value {
            Value::Native(_) => true,
            Value::Obj(r) => matches!(self.get(r), Object::Closure { .. }),
            _ => false,
        }
    }

    /// The elements of a proper list, or `None` if `value` is not one.
    pub fn list_to_vec(&self, value: Value) -> Option<Vec<Value>> {
        let mut items = Vec::new();
        let mut rest = value;
        loop {
            match rest {
                Value::Nil => return Some(items),
                _ => {
                    let (head, tail) = self.as_pair(rest)?;
                    items.push(head);
                    rest = tail;
                }
            }
        }
    }

    /// The elements of a list or vector; `nil` is the empty sequence.
    pub fn seq_to_vec(&self, value: Value) -> Result<Vec<Value>> {
        if let Some(items) = self.as_vector(value) {
            return Ok(items.clone());
        }
        match self.list_to_vec(value) {
            Some(items) => Ok(items),
            None => bail!("expected a list or vector, got {}", self.type_name(value)),
        }
    }

    pub fn type_name(&self, value: Value) -> &'static str {
        match value {
            Value::Nil => "nil",
            Value::Bool(_) => "boolean",
            Value::Int(_) => "integer",
            Value::Float(_) => "float",
            Value::Sym(_) => "symbol",
            Value::Key(_) => "keyword",
            Value::Native(_) => "function",
            Value::Obj(r) => match self.get(r) {
                Object::Str(_) => "string",
                Object::Pair(..) => "list",
                Object::Vector(_) => "vector",
                Object::Table(_) => "table",
                Object::Closure { .. } => "function",
                Object::Proto(_) => "code",
                Object::Cell(_) => "cell",
            },
        }
    }

    pub fn table_key(&self, value: Value) -> TableKey {
        match value {
            Value::Nil => TableKey::Nil,
            Value::Bool(b) => TableKey::Bool(b),
            Value::Int(n) => TableKey::Int(n),
            // An integral float is the same key as the integer.
            Value::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => TableKey::Int(f as i64),
            Value::Float(f) => TableKey::Float(f.to_bits()),
            Value::Sym(s) => TableKey::Sym(s),
            Value::Key(s) => TableKey::Key(s),
            Value::Native(n) => TableKey::Native(n),
            Value::Obj(r) => match self.get(r) {
                Object::Str(s) => TableKey::Str(s.clone()),
                _ => TableKey::Obj(r),
            },
        }
    }

    /// Structural equality: numbers by value, strings and collections by
    /// content, functions by identity.
    pub fn equal(&self, a: Value, b: Value) -> bool {
        self.equal_at(a, b, 0)
    }

    fn equal_at(&self, a: Value, b: Value, depth: usize) -> bool {
        match (a, b) {
            (Value::Int(x), Value::Float(y)) | (Value::Float(y), Value::Int(x)) => x as f64 == y,
            (Value::Obj(x), Value::Obj(y)) => {
                if x == y {
                    return true;
                }
                if depth > MAX_DEPTH {
                    return false;
                }
                match (self.get(x), self.get(y)) {
                    (Object::Str(s), Object::Str(t)) => s == t,
                    (Object::Pair(..), Object::Pair(..)) => {
                        // Walk the spine iteratively; lists can be long.
                        let (mut p, mut q) = (a, b);
                        loop {
                            match (self.as_pair(p), self.as_pair(q)) {
                                (Some((h1, t1)), Some((h2, t2))) => {
                                    if !self.equal_at(h1, h2, depth + 1) {
                                        return false;
                                    }
                                    p = t1;
                                    q = t2;
                                }
                                (None, None) => return self.equal_at(p, q, depth + 1),
                                _ => return false,
                            }
                        }
                    }
                    (Object::Vector(v), Object::Vector(w)) => {
                        v.len() == w.len() && v.iter().zip(w).all(|(p, q)| self.equal_at(*p, *q, depth + 1))
                    }
                    (Object::Table(t), Object::Table(u)) => {
                        t.len() == u.len()
                            && t.iter()
                                .zip(u)
                                .all(|((k1, (_, v1)), (k2, (_, v2)))| k1 == k2 && self.equal_at(*v1, *v2, depth + 1))
                    }
                    _ => false,
                }
            }
            _ => a == b,
        }
    }

    // ---- tables ----------------------------------------------------------

    pub fn table_get(&self, table: &Table, key: Value) -> Option<Value> {
        table.get(&self.table_key(key)).map(|(_, value)| *value)
    }

    /// Sets `key` in the table at `target`. The caller has checked that
    /// `target` is a table.
    pub fn table_put(&mut self, target: Value, key: Value, value: Value) {
        let table_key = self.table_key(key);
        let size = key_size(&table_key);
        let table = self.as_table_mut(target).expect("table_put on a non-table");
        if table.insert(table_key, (key, value)).is_none() {
            self.bytes += size;
        }
    }
}
