//! The compiler: forms to bytecode.
//!
//! Two passes. *Analysis* expands macros, resolves every name to a local
//! slot, a captured variable or a global, and builds a tree. *Emission*
//! turns the tree into instructions. Emission comes second because whether
//! a variable must live in a heap cell (it is both captured by a closure and
//! assigned with `set!`) is only known once the whole form has been seen.
//!
//! # Special forms
//!
//! ```text
//! (quote x)                     x, unevaluated
//! (if test then else?)
//! (do form...)
//! (def name value)              define a global
//! (set! name value)             assign a local or global
//! (fn name? [params & rest] body...)
//! (let [name value ...] body...)
//! (while test body...)
//! (and form...) (or form...)
//! (try body... (catch name handler...))
//! (defmacro name [params] body...)
//! (quasiquote x)                with (unquote x) and (unquote-splicing x)
//! ```
//!
//! Calls in tail position reuse the caller's frame, so loops may be written
//! as recursion.

use crate::bail;
use crate::heap::{Capture, Error, Object, Op, Proto, Ref, Result, Symbol, Value};
use crate::vm::{Host, MACRO_FUEL, Vm};

/// Forms nested deeper than this (after macro expansion) are refused.
const MAX_DEPTH: usize = 200;

type VarId = usize;

struct Var {
    slot: u16,
    captured: bool,
    assigned: bool,
}

impl Var {
    /// A variable that closures share and somebody assigns lives in a cell.
    fn boxed(&self) -> bool {
        self.captured && self.assigned
    }
}

enum Ast {
    Const(Value),
    Local(VarId),
    Upval(u16, VarId),
    Global(Symbol),
    SetLocal(VarId, Box<Ast>),
    SetUpval(u16, Box<Ast>),
    SetGlobal(Symbol, Box<Ast>),
    Def(Symbol, Box<Ast>),
    If(Box<Ast>, Box<Ast>, Box<Ast>),
    Do(Vec<Ast>),
    Let(Vec<(VarId, Ast)>, Box<Ast>),
    Fn(Box<FnAst>),
    Call(Box<Ast>, Vec<Ast>),
    While(Box<Ast>, Box<Ast>),
    And(Vec<Ast>),
    Or(Vec<Ast>),
    Try(Box<Ast>, VarId, Box<Ast>),
    Vector(Vec<Ast>),
    Table(Vec<(Ast, Ast)>),
}

struct FnAst {
    name: Option<Symbol>,
    /// The variable through which a named function refers to itself.
    self_var: Option<VarId>,
    params: Vec<VarId>,
    arity: u8,
    variadic: bool,
    nlocals: u16,
    captures: Vec<Capture>,
    body: Ast,
}

/// A function being analysed.
struct Scope {
    /// Lexical blocks, innermost last.
    blocks: Vec<Vec<(Symbol, VarId)>>,
    /// Variables of enclosing functions this one closes over.
    captures: Vec<(VarId, Capture)>,
    next_slot: u16,
    max_slot: u16,
}

impl Scope {
    fn new() -> Scope {
        // Slot 0 holds the function being called.
        Scope { blocks: vec![Vec::new()], captures: Vec::new(), next_slot: 1, max_slot: 1 }
    }

    fn lookup(&self, name: Symbol) -> Option<VarId> {
        self.blocks.iter().rev().find_map(|block| block.iter().rev().find(|(n, _)| *n == name).map(|(_, var)| *var))
    }
}

enum Resolved {
    Local(VarId),
    Upval(u16, VarId),
    Global,
}

struct Analyzer<'a> {
    vm: &'a mut Vm,
    host: &'a mut dyn Host,
    scopes: Vec<Scope>,
    vars: Vec<Var>,
    depth: usize,
}

/// Compiles `form` into a closure of no arguments.
pub fn compile(vm: &mut Vm, host: &mut dyn Host, form: Value) -> Result<Value> {
    let mut analyzer = Analyzer { vm, host, scopes: vec![Scope::new()], vars: Vec::new(), depth: 0 };
    let body = analyzer.form(form)?;
    let scope = analyzer.scopes.pop().expect("the top-level scope");
    let top = FnAst {
        name: None,
        self_var: None,
        params: Vec::new(),
        arity: 0,
        variadic: false,
        nlocals: scope.max_slot,
        captures: Vec::new(),
        body,
    };
    let vars = analyzer.vars;
    let proto = Emitter { vm, vars: &vars }.function(&top)?;
    let closure = vm.heap_mut().alloc(Object::Closure { proto, upvalues: Box::new([]) })?;
    Ok(Value::Obj(closure))
}

impl Analyzer<'_> {
    fn scope(&mut self) -> &mut Scope {
        self.scopes.last_mut().expect("at least the top-level scope")
    }

    fn declare(&mut self, name: Symbol) -> Result<VarId> {
        let scope = self.scope();
        if scope.next_slot == u16::MAX {
            bail!("too many local variables");
        }
        let slot = scope.next_slot;
        scope.next_slot += 1;
        scope.max_slot = scope.max_slot.max(scope.next_slot);
        let var = self.vars.len();
        self.vars.push(Var { slot, captured: false, assigned: false });
        self.scope().blocks.last_mut().expect("a block").push((name, var));
        Ok(var)
    }

    fn enter_block(&mut self) -> u16 {
        let scope = self.scope();
        scope.blocks.push(Vec::new());
        scope.next_slot
    }

    fn leave_block(&mut self, saved_slot: u16) {
        let scope = self.scope();
        scope.blocks.pop();
        scope.next_slot = saved_slot;
    }

    fn resolve(&mut self, name: Symbol) -> Resolved {
        let top = self.scopes.len() - 1;
        let Some((owner, var)) = (0..=top).rev().find_map(|i| self.scopes[i].lookup(name).map(|var| (i, var))) else {
            return Resolved::Global;
        };
        if owner == top {
            return Resolved::Local(var);
        }
        // Thread the variable through every function between its owner and
        // the one that uses it.
        self.vars[var].captured = true;
        let mut source = Capture::Local(self.vars[var].slot);
        let mut index = 0;
        for scope in &mut self.scopes[owner + 1..=top] {
            index = match scope.captures.iter().position(|(v, _)| *v == var) {
                Some(index) => index,
                None => {
                    scope.captures.push((var, source));
                    scope.captures.len() - 1
                }
            } as u16;
            source = Capture::Upval(index);
        }
        Resolved::Upval(index, var)
    }

    fn is_bound_locally(&self, name: Symbol) -> bool {
        self.scopes.iter().any(|scope| scope.lookup(name).is_some())
    }

    fn list(&self, form: Value) -> Result<Vec<Value>> {
        match self.vm.heap().list_to_vec(form) {
            Some(items) => Ok(items),
            None => bail!("malformed form: {}", self.show(form)),
        }
    }

    fn show(&self, form: Value) -> String {
        let mut text = self.vm.repr(form);
        if text.len() > 60 {
            let cut = (0..=60).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
            text.truncate(cut);
            text.push_str("...");
        }
        text
    }

    fn symbol(&self, form: Value, what: &str) -> Result<Symbol> {
        match form {
            Value::Sym(symbol) => Ok(symbol),
            other => bail!("{what} must be a symbol, got {}", self.show(other)),
        }
    }

    fn form(&mut self, form: Value) -> Result<Ast> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            bail!("code is nested too deeply");
        }
        let result = self.form_inner(form);
        self.depth -= 1;
        result
    }

    fn form_inner(&mut self, form: Value) -> Result<Ast> {
        match form {
            Value::Sym(name) => Ok(match self.resolve(name) {
                Resolved::Local(var) => Ast::Local(var),
                Resolved::Upval(index, var) => Ast::Upval(index, var),
                Resolved::Global => Ast::Global(name),
            }),
            Value::Obj(r) => match self.vm.heap().get(r) {
                Object::Pair(..) => self.combination(form),
                Object::Vector(items) => {
                    let items = items.clone();
                    Ok(Ast::Vector(items.into_iter().map(|item| self.form(item)).collect::<Result<_>>()?))
                }
                Object::Table(table) => {
                    let entries: Vec<(Value, Value)> = table.values().copied().collect();
                    let mut pairs = Vec::with_capacity(entries.len());
                    for (key, value) in entries {
                        pairs.push((self.form(key)?, self.form(value)?));
                    }
                    Ok(Ast::Table(pairs))
                }
                _ => Ok(Ast::Const(form)),
            },
            _ => Ok(Ast::Const(form)),
        }
    }

    fn body(&mut self, forms: &[Value]) -> Result<Ast> {
        match forms {
            [] => Ok(Ast::Const(Value::Nil)),
            [single] => self.form(*single),
            many => Ok(Ast::Do(many.iter().map(|form| self.form(*form)).collect::<Result<_>>()?)),
        }
    }

    fn combination(&mut self, form: Value) -> Result<Ast> {
        let items = self.list(form)?;
        let sp = self.vm.sp;
        if let Value::Sym(head) = items[0] {
            let args = &items[1..];
            if head == sp.quote {
                return match args {
                    [quoted] => Ok(Ast::Const(*quoted)),
                    _ => bail!("quote takes one form"),
                };
            } else if head == sp.if_ {
                return match args {
                    [test, then] => Ok(Ast::If(
                        Box::new(self.form(*test)?),
                        Box::new(self.form(*then)?),
                        Box::new(Ast::Const(Value::Nil)),
                    )),
                    [test, then, otherwise] => Ok(Ast::If(
                        Box::new(self.form(*test)?),
                        Box::new(self.form(*then)?),
                        Box::new(self.form(*otherwise)?),
                    )),
                    _ => bail!("if takes a test, a then form and an optional else form: {}", self.show(form)),
                };
            } else if head == sp.do_ {
                return self.body(args);
            } else if head == sp.def {
                return match args {
                    [name, value] => {
                        let name = self.symbol(*name, "the name in def")?;
                        Ok(Ast::Def(name, Box::new(self.form(*value)?)))
                    }
                    _ => bail!("def takes a name and a value: {}", self.show(form)),
                };
            } else if head == sp.set {
                return match args {
                    [name, value] => {
                        let name = self.symbol(*name, "the name in set!")?;
                        let value = Box::new(self.form(*value)?);
                        Ok(match self.resolve(name) {
                            Resolved::Local(var) => {
                                self.vars[var].assigned = true;
                                Ast::SetLocal(var, value)
                            }
                            Resolved::Upval(index, var) => {
                                self.vars[var].assigned = true;
                                Ast::SetUpval(index, value)
                            }
                            Resolved::Global => Ast::SetGlobal(name, value),
                        })
                    }
                    _ => bail!("set! takes a name and a value: {}", self.show(form)),
                };
            } else if head == sp.fn_ {
                return Ok(Ast::Fn(Box::new(self.function(args, form)?)));
            } else if head == sp.let_ {
                return self.let_form(args, form);
            } else if head == sp.while_ {
                return match args {
                    [test, body @ ..] => Ok(Ast::While(Box::new(self.form(*test)?), Box::new(self.body(body)?))),
                    [] => bail!("while needs a test"),
                };
            } else if head == sp.and {
                return Ok(Ast::And(args.iter().map(|f| self.form(*f)).collect::<Result<_>>()?));
            } else if head == sp.or {
                return Ok(Ast::Or(args.iter().map(|f| self.form(*f)).collect::<Result<_>>()?));
            } else if head == sp.try_ {
                return self.try_form(args, form);
            } else if head == sp.defmacro {
                return self.defmacro(args, form);
            } else if head == sp.quasiquote {
                return match args {
                    [template] => self.quasi(*template),
                    _ => bail!("quasiquote takes one form"),
                };
            } else if head == sp.unquote || head == sp.unquote_splicing {
                bail!("~ is only meaningful inside a ` template");
            } else if !self.is_bound_locally(head)
                && let Some(expander) = self.vm.macro_for(head)
            {
                let expanded = self.expand(head, expander, args)?;
                return self.form(expanded);
            }
        }
        if items.len() > 256 {
            bail!("too many arguments in a call");
        }
        let function = self.form(items[0])?;
        let args = items[1..].iter().map(|f| self.form(*f)).collect::<Result<Vec<_>>>()?;
        Ok(Ast::Call(Box::new(function), args))
    }

    fn expand(&mut self, name: Symbol, expander: Value, args: &[Value]) -> Result<Value> {
        match self.vm.eval_sync(self.host, expander, args, MACRO_FUEL) {
            Ok(form) => Ok(form),
            Err(Error::OutOfMemory) => Err(Error::OutOfMemory),
            Err(error) => {
                bail!("while expanding {}: {}", self.vm.heap().name(name), self.vm.describe(&error))
            }
        }
    }

    fn function(&mut self, args: &[Value], form: Value) -> Result<FnAst> {
        let (name, args) = match args {
            [Value::Sym(name), rest @ ..] => (Some(*name), rest),
            _ => (None, args),
        };
        let Some((params, body)) = args.split_first() else {
            bail!("fn needs a parameter vector: {}", self.show(form));
        };
        let Some(params) = self.vm.heap().as_vector(*params).cloned() else {
            bail!("fn needs a parameter vector: {}", self.show(form));
        };
        let amp = self.vm.sp.amp;
        self.scopes.push(Scope::new());
        let self_var = name.map(|name| {
            // The function can call itself through slot 0 of its own frame.
            let var = self.vars.len();
            self.vars.push(Var { slot: 0, captured: false, assigned: false });
            self.scope().blocks[0].push((name, var));
            var
        });
        let result = (|| {
            let mut vars = Vec::new();
            let mut variadic = false;
            let mut iter = params.iter();
            while let Some(param) = iter.next() {
                let param = self.symbol(*param, "a parameter")?;
                if param == amp {
                    let Some(rest) = iter.next() else {
                        bail!("& must be followed by a name");
                    };
                    if iter.next().is_some() {
                        bail!("only one name may follow &");
                    }
                    let rest = self.symbol(*rest, "a parameter")?;
                    vars.push(self.declare(rest)?);
                    variadic = true;
                } else {
                    vars.push(self.declare(param)?);
                }
            }
            let arity = vars.len() - variadic as usize;
            if arity > 255 {
                bail!("too many parameters");
            }
            let body = self.body(body)?;
            Ok((vars, arity as u8, variadic, body))
        })();
        let scope = self.scopes.pop().expect("the function's scope");
        let (params, arity, variadic, body) = result?;
        Ok(FnAst {
            name,
            self_var,
            params,
            arity,
            variadic,
            nlocals: scope.max_slot,
            captures: scope.captures.into_iter().map(|(_, capture)| capture).collect(),
            body,
        })
    }

    fn let_form(&mut self, args: &[Value], form: Value) -> Result<Ast> {
        let Some((bindings, body)) = args.split_first() else {
            bail!("let needs a binding vector: {}", self.show(form));
        };
        let Some(bindings) = self.vm.heap().as_vector(*bindings).cloned() else {
            bail!("let needs a binding vector: {}", self.show(form));
        };
        if bindings.len() % 2 != 0 {
            bail!("let needs a value for every name: {}", self.show(form));
        }
        let saved = self.enter_block();
        let result = (|| {
            let mut inits = Vec::with_capacity(bindings.len() / 2);
            for pair in bindings.chunks(2) {
                let name = self.symbol(pair[0], "a name in let")?;
                // The value is analysed before the name comes into scope.
                let value = self.form(pair[1])?;
                inits.push((self.declare(name)?, value));
            }
            Ok(Ast::Let(inits, Box::new(self.body(body)?)))
        })();
        self.leave_block(saved);
        result
    }

    fn try_form(&mut self, args: &[Value], form: Value) -> Result<Ast> {
        let sp = self.vm.sp;
        let Some((clause, body)) = args.split_last() else {
            bail!("try needs a (catch name ...) clause: {}", self.show(form));
        };
        let clause = self.vm.heap().list_to_vec(*clause).unwrap_or_default();
        let (name, handler) = match clause.as_slice() {
            [Value::Sym(head), Value::Sym(name), handler @ ..] if *head == sp.catch => (*name, handler),
            _ => bail!("try must end with a (catch name ...) clause: {}", self.show(form)),
        };
        let body = self.body(body)?;
        let saved = self.enter_block();
        let result = (|| {
            let var = self.declare(name)?;
            Ok(Ast::Try(Box::new(body), var, Box::new(self.body(handler)?)))
        })();
        self.leave_block(saved);
        result
    }

    fn defmacro(&mut self, args: &[Value], form: Value) -> Result<Ast> {
        let Some(Value::Sym(name)) = args.first().copied() else {
            bail!("defmacro needs a name: {}", self.show(form));
        };
        // A macro is an ordinary function, compiled and installed right now
        // so that the forms after this one can use it.
        let function = {
            let saved = std::mem::replace(&mut self.scopes, vec![Scope::new()]);
            let saved_vars = std::mem::take(&mut self.vars);
            let result = self.function(args, form);
            let scope = self.scopes.pop().expect("the macro's enclosing scope");
            let vars = std::mem::replace(&mut self.vars, saved_vars);
            self.scopes = saved;
            let function = result?;
            let top = FnAst {
                name: None,
                self_var: None,
                params: Vec::new(),
                arity: 0,
                variadic: false,
                nlocals: scope.max_slot,
                captures: Vec::new(),
                body: Ast::Fn(Box::new(function)),
            };
            let proto = Emitter { vm: self.vm, vars: &vars }.function(&top)?;
            let thunk = self.vm.heap_mut().alloc(Object::Closure { proto, upvalues: Box::new([]) })?;
            self.vm.eval_sync(self.host, Value::Obj(thunk), &[], MACRO_FUEL)?
        };
        self.vm.set_macro(name, function);
        Ok(Ast::Const(Value::Nil))
    }

    /// Expands a quasiquote template into code that builds the data.
    fn quasi(&mut self, template: Value) -> Result<Ast> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            bail!("code is nested too deeply");
        }
        let result = self.quasi_inner(template);
        self.depth -= 1;
        result
    }

    fn quasi_inner(&mut self, template: Value) -> Result<Ast> {
        let sp = self.vm.sp;
        let Value::Obj(r) = template else {
            return Ok(Ast::Const(template));
        };
        match self.vm.heap().get(r) {
            Object::Pair(..) => {
                let items = self.list(template)?;
                if let [Value::Sym(head), form] = items.as_slice()
                    && *head == sp.unquote
                {
                    return self.form(*form);
                }
                self.quasi_sequence(&items)
            }
            Object::Vector(items) => {
                let items = items.clone();
                let list = self.quasi_sequence(&items)?;
                Ok(Ast::Call(Box::new(Ast::Const(self.vm.native("vec"))), vec![list]))
            }
            Object::Table(table) => {
                let entries: Vec<(Value, Value)> = table.values().copied().collect();
                let mut pairs = Vec::with_capacity(entries.len());
                for (key, value) in entries {
                    pairs.push((self.quasi(key)?, self.quasi(value)?));
                }
                Ok(Ast::Table(pairs))
            }
            _ => Ok(Ast::Const(template)),
        }
    }

    /// Builds a list from template items, splicing where asked.
    fn quasi_sequence(&mut self, items: &[Value]) -> Result<Ast> {
        let sp = self.vm.sp;
        let list = Ast::Const(self.vm.native("list"));
        let mut segments: Vec<Ast> = Vec::new();
        let mut run: Vec<Ast> = Vec::new();
        let mut spliced = false;
        for item in items {
            let parts = self.vm.heap().list_to_vec(*item).unwrap_or_default();
            if let [Value::Sym(head), form] = parts.as_slice()
                && *head == sp.unquote_splicing
            {
                if !run.is_empty() {
                    segments.push(Ast::Call(Box::new(Ast::Const(self.vm.native("list"))), std::mem::take(&mut run)));
                }
                segments.push(self.form(*form)?);
                spliced = true;
            } else {
                run.push(self.quasi(*item)?);
            }
        }
        if !spliced {
            return Ok(Ast::Call(Box::new(list), run));
        }
        if !run.is_empty() {
            segments.push(Ast::Call(Box::new(list), run));
        }
        Ok(Ast::Call(Box::new(Ast::Const(self.vm.native("concat"))), segments))
    }
}

struct Code {
    ops: Vec<Op>,
    consts: Vec<Value>,
}

impl Code {
    fn constant(&mut self, value: Value) -> u32 {
        // Small pools are searched so that repeated constants share a slot.
        if self.consts.len() < 64
            && let Some(index) = self.consts.iter().position(|c| *c == value)
        {
            return index as u32;
        }
        self.consts.push(value);
        self.consts.len() as u32 - 1
    }

    /// Emits a jump to be pointed somewhere later.
    fn jump(&mut self, op: fn(u32) -> Op) -> usize {
        self.ops.push(op(0));
        self.ops.len() - 1
    }

    /// Points a pending jump at the next instruction.
    fn land(&mut self, at: usize) {
        let target = self.ops.len() as u32;
        self.ops[at] = match self.ops[at] {
            Op::Jump(_) => Op::Jump(target),
            Op::JumpIfFalse(_) => Op::JumpIfFalse(target),
            Op::JumpIfFalseKeep(_) => Op::JumpIfFalseKeep(target),
            Op::JumpIfTrueKeep(_) => Op::JumpIfTrueKeep(target),
            Op::PushHandler(_) => Op::PushHandler(target),
            other => other,
        };
    }
}

struct Emitter<'a> {
    vm: &'a mut Vm,
    vars: &'a [Var],
}

impl Emitter<'_> {
    fn function(&mut self, function: &FnAst) -> Result<Ref> {
        let mut code = Code { ops: Vec::new(), consts: Vec::new() };
        for param in function.self_var.iter().chain(&function.params) {
            let var = &self.vars[*param];
            if var.boxed() {
                code.ops.extend([Op::GetLocal(var.slot), Op::MakeBox, Op::SetLocal(var.slot)]);
            }
        }
        self.emit(&mut code, &function.body, true)?;
        code.ops.push(Op::Return);
        let proto = Proto {
            name: function.name,
            arity: function.arity,
            variadic: function.variadic,
            nlocals: function.nlocals,
            code: code.ops,
            consts: code.consts,
            captures: function.captures.clone(),
        };
        self.vm.heap_mut().alloc(Object::Proto(Box::new(proto)))
    }

    fn emit(&mut self, code: &mut Code, ast: &Ast, tail: bool) -> Result<()> {
        match ast {
            Ast::Const(Value::Nil) => code.ops.push(Op::Nil),
            Ast::Const(value) => {
                let index = code.constant(*value);
                code.ops.push(Op::Const(index));
            }
            Ast::Local(var) => {
                let var = &self.vars[*var];
                code.ops.push(Op::GetLocal(var.slot));
                if var.boxed() {
                    code.ops.push(Op::Unbox);
                }
            }
            Ast::Upval(index, var) => {
                code.ops.push(Op::GetUpval(*index));
                if self.vars[*var].boxed() {
                    code.ops.push(Op::Unbox);
                }
            }
            Ast::Global(name) => code.ops.push(Op::GetGlobal(*name)),
            Ast::SetLocal(var, value) => {
                self.emit(code, value, false)?;
                let var = &self.vars[*var];
                code.ops.push(if var.boxed() { Op::SetBoxLocal(var.slot) } else { Op::SetLocal(var.slot) });
                code.ops.push(Op::Nil);
            }
            Ast::SetUpval(index, value) => {
                // Assigning it is what makes a captured variable boxed.
                self.emit(code, value, false)?;
                code.ops.extend([Op::SetBoxUpval(*index), Op::Nil]);
            }
            Ast::SetGlobal(name, value) => {
                self.emit(code, value, false)?;
                code.ops.extend([Op::SetGlobal(*name), Op::Nil]);
            }
            Ast::Def(name, value) => {
                self.emit(code, value, false)?;
                let index = code.constant(Value::Sym(*name));
                code.ops.extend([Op::SetGlobal(*name), Op::Const(index)]);
            }
            Ast::If(test, then, otherwise) => {
                self.emit(code, test, false)?;
                let to_else = code.jump(Op::JumpIfFalse);
                self.emit(code, then, tail)?;
                let to_end = code.jump(Op::Jump);
                code.land(to_else);
                self.emit(code, otherwise, tail)?;
                code.land(to_end);
            }
            Ast::Do(forms) => {
                let (last, init) = forms.split_last().expect("a do has at least two forms");
                for form in init {
                    self.emit(code, form, false)?;
                    code.ops.push(Op::Pop);
                }
                self.emit(code, last, tail)?;
            }
            Ast::Let(inits, body) => {
                for (var, value) in inits {
                    self.emit(code, value, false)?;
                    let var = &self.vars[*var];
                    if var.boxed() {
                        code.ops.push(Op::MakeBox);
                    }
                    code.ops.push(Op::SetLocal(var.slot));
                }
                self.emit(code, body, tail)?;
            }
            Ast::Fn(function) => {
                let proto = self.function(function)?;
                let index = code.constant(Value::Obj(proto));
                code.ops.push(Op::Closure(index));
            }
            Ast::Call(function, args) => {
                self.emit(code, function, false)?;
                for arg in args {
                    self.emit(code, arg, false)?;
                }
                let argc = args.len() as u8;
                code.ops.push(if tail { Op::TailCall(argc) } else { Op::Call(argc) });
            }
            Ast::While(test, body) => {
                let top = code.ops.len() as u32;
                self.emit(code, test, false)?;
                let to_end = code.jump(Op::JumpIfFalse);
                self.emit(code, body, false)?;
                code.ops.extend([Op::Pop, Op::Jump(top)]);
                code.land(to_end);
                code.ops.push(Op::Nil);
            }
            Ast::And(forms) | Ast::Or(forms) => {
                let Some((last, init)) = forms.split_last() else {
                    let empty = if matches!(ast, Ast::And(_)) { Value::Bool(true) } else { Value::Nil };
                    return self.emit(code, &Ast::Const(empty), tail);
                };
                let op = if matches!(ast, Ast::And(_)) { Op::JumpIfFalseKeep } else { Op::JumpIfTrueKeep };
                let mut exits = Vec::with_capacity(init.len());
                for form in init {
                    self.emit(code, form, false)?;
                    exits.push(code.jump(op));
                }
                self.emit(code, last, false)?;
                for exit in exits {
                    code.land(exit);
                }
            }
            Ast::Try(body, var, handler) => {
                let to_handler = code.jump(Op::PushHandler);
                // Not a tail position: the handler must be removed first.
                self.emit(code, body, false)?;
                code.ops.push(Op::PopHandler);
                let to_end = code.jump(Op::Jump);
                code.land(to_handler);
                let var = &self.vars[*var];
                if var.boxed() {
                    code.ops.push(Op::MakeBox);
                }
                code.ops.push(Op::SetLocal(var.slot));
                self.emit(code, handler, tail)?;
                code.land(to_end);
            }
            Ast::Vector(items) => {
                if items.len() > u16::MAX as usize {
                    bail!("vector literal is too long");
                }
                for item in items {
                    self.emit(code, item, false)?;
                }
                code.ops.push(Op::MakeVector(items.len() as u16));
            }
            Ast::Table(pairs) => {
                if pairs.len() > u16::MAX as usize {
                    bail!("table literal is too long");
                }
                for (key, value) in pairs {
                    self.emit(code, key, false)?;
                    self.emit(code, value, false)?;
                }
                code.ops.push(Op::MakeTable(pairs.len() as u16));
            }
        }
        Ok(())
    }
}
