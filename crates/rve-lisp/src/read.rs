//! The reader: text to data.
//!
//! ```text
//! 42 -7 0xff 3.5 1e3      numbers
//! "text\n"                strings
//! foo  set!  str/join     symbols
//! :name                   keywords
//! nil true false
//! (a b c)                 list
//! [a b c]                 vector
//! {:k v, :k2 v2}          table (commas are white space)
//! 'x  `x  ~x  ~@x         quote, quasiquote, unquote, unquote-splicing
//! ; comment to end of line
//! ```

use std::fmt;

use crate::heap::{Heap, Table, Value};

/// A syntax error, with the position it was noticed at.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadError {
    /// The text ended inside a form. A prompt can ask for another line.
    pub incomplete: bool,
    pub line: u32,
    pub column: u32,
    pub message: String,
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.column, self.message)
    }
}

/// Forms nested deeper than this are refused, so that hostile input cannot
/// overflow the host stack.
const MAX_NESTING: usize = 128;

/// Reads every form in `source`.
pub fn read_all(heap: &mut Heap, source: &str) -> Result<Vec<Value>, ReadError> {
    let mut reader = Reader { heap, chars: source.chars().collect(), at: 0, line: 1, column: 1 };
    let mut forms = Vec::new();
    loop {
        reader.skip_blank();
        if reader.peek().is_none() {
            return Ok(forms);
        }
        forms.push(reader.form(0)?);
    }
}

struct Reader<'a> {
    heap: &'a mut Heap,
    chars: Vec<char>,
    at: usize,
    line: u32,
    column: u32,
}

fn is_delimiter(c: char) -> bool {
    c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '{' | '}' | '"' | ';' | ',' | '\'' | '`' | '~')
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.at += 1;
        if c == '\n' {
            self.line += 1;
            self.column = 1;
        } else {
            self.column += 1;
        }
        Some(c)
    }

    fn error(&self, message: impl Into<String>) -> ReadError {
        ReadError { incomplete: false, line: self.line, column: self.column, message: message.into() }
    }

    fn incomplete(&self, message: impl Into<String>) -> ReadError {
        ReadError { incomplete: true, ..self.error(message) }
    }

    fn memory(&self) -> ReadError {
        self.error("out of memory")
    }

    fn skip_blank(&mut self) {
        while let Some(c) = self.peek() {
            if c == ';' {
                while !matches!(self.peek(), None | Some('\n')) {
                    self.next();
                }
            } else if c.is_whitespace() || c == ',' {
                self.next();
            } else {
                break;
            }
        }
    }

    fn form(&mut self, depth: usize) -> Result<Value, ReadError> {
        if depth > MAX_NESTING {
            return Err(self.error("nested too deeply"));
        }
        self.skip_blank();
        let Some(c) = self.next() else {
            return Err(self.incomplete("unexpected end of input"));
        };
        match c {
            '(' => {
                let items = self.sequence(')', depth)?;
                self.heap.list(&items).map_err(|_| self.memory())
            }
            '[' => {
                let items = self.sequence(']', depth)?;
                self.heap.vector(items).map_err(|_| self.memory())
            }
            '{' => {
                let items = self.sequence('}', depth)?;
                if items.len() % 2 != 0 {
                    return Err(self.error("a table needs an even number of forms"));
                }
                let table = self.heap.table(Table::new()).map_err(|_| self.memory())?;
                for pair in items.chunks(2) {
                    self.heap.table_put(table, pair[0], pair[1]);
                }
                Ok(table)
            }
            ')' | ']' | '}' => Err(self.error(format!("unexpected '{c}'"))),
            '"' => self.string(),
            '\'' => self.wrap("quote", depth),
            '`' => self.wrap("quasiquote", depth),
            '~' => {
                if self.peek() == Some('@') {
                    self.next();
                    self.wrap("unquote-splicing", depth)
                } else {
                    self.wrap("unquote", depth)
                }
            }
            _ => {
                let mut token = String::from(c);
                while let Some(c) = self.peek() {
                    if is_delimiter(c) {
                        break;
                    }
                    token.push(c);
                    self.next();
                }
                self.atom(&token)
            }
        }
    }

    fn wrap(&mut self, name: &str, depth: usize) -> Result<Value, ReadError> {
        let form = self.form(depth + 1)?;
        let head = Value::Sym(self.heap.intern(name));
        self.heap.list(&[head, form]).map_err(|_| self.memory())
    }

    fn sequence(&mut self, close: char, depth: usize) -> Result<Vec<Value>, ReadError> {
        let (line, column) = (self.line, self.column - 1);
        let mut items = Vec::new();
        loop {
            self.skip_blank();
            match self.peek() {
                None => {
                    return Err(self.incomplete(format!("missing '{close}' for the form opened at {line}:{column}")));
                }
                Some(c) if c == close => {
                    self.next();
                    return Ok(items);
                }
                Some(_) => items.push(self.form(depth + 1)?),
            }
        }
    }

    fn string(&mut self) -> Result<Value, ReadError> {
        let mut text = String::new();
        loop {
            match self.next() {
                None => return Err(self.incomplete("unterminated string")),
                Some('"') => break,
                Some('\\') => match self.next() {
                    None => return Err(self.incomplete("unterminated string")),
                    Some('n') => text.push('\n'),
                    Some('t') => text.push('\t'),
                    Some('r') => text.push('\r'),
                    Some('e') => text.push('\u{1b}'),
                    Some('0') => text.push('\0'),
                    Some(c @ ('"' | '\\')) => text.push(c),
                    Some(c) => return Err(self.error(format!("unknown escape '\\{c}'"))),
                },
                Some(c) => text.push(c),
            }
        }
        self.heap.string(&text).map_err(|_| self.memory())
    }

    fn atom(&mut self, token: &str) -> Result<Value, ReadError> {
        match token {
            "nil" => return Ok(Value::Nil),
            "true" => return Ok(Value::Bool(true)),
            "false" => return Ok(Value::Bool(false)),
            _ => {}
        }
        if let Some(name) = token.strip_prefix(':') {
            if name.is_empty() {
                return Err(self.error("a keyword needs a name"));
            }
            return Ok(Value::Key(self.heap.intern(name)));
        }
        let digits = token.strip_prefix(['-', '+']).unwrap_or(token);
        if digits.starts_with(|c: char| c.is_ascii_digit())
            || (digits.starts_with('.') && digits.len() > 1 && digits[1..].starts_with(|c: char| c.is_ascii_digit()))
        {
            return self.number(token, digits);
        }
        Ok(Value::Sym(self.heap.intern(token)))
    }

    fn number(&self, token: &str, digits: &str) -> Result<Value, ReadError> {
        if let Some(hex) = digits.strip_prefix("0x") {
            return match i64::from_str_radix(hex, 16) {
                Ok(n) => Ok(Value::Int(if token.starts_with('-') { -n } else { n })),
                Err(_) => Err(self.error(format!("bad number '{token}'"))),
            };
        }
        let plain = token.strip_prefix('+').unwrap_or(token);
        if let Ok(n) = plain.parse::<i64>() {
            return Ok(Value::Int(n));
        }
        match plain.parse::<f64>() {
            Ok(n) if digits.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '-' | '+')) => {
                Ok(Value::Float(n))
            }
            _ => Err(self.error(format!("bad number '{token}'"))),
        }
    }
}
