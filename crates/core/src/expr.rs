//! A small, safe expression and template language.
//!
//! There is no embedded script engine. Expressions can only read the values in their [`Scope`],
//! call the fixed helper functions below and combine values with operators. Evaluation cannot
//! loop, allocate without bound, touch the filesystem or call back into the host.
//!
//! ```text
//! {{ nodes.resize.output.path }}          property access (missing properties are null)
//! {{ nodes["my-node"].output.files[0] }}  bracket access, negative indexes count from the end
//! {{ vars.count + 1 }}                    + - * / %  (+ also joins strings and arrays)
//! {{ trigger.size > 1024 && !vars.dry }}  == != < <= > >=  && || !  (also: and, or, not)
//! {{ vars.name ?? "untitled" }}           null fallback
//! {{ input.ok ? "yes" : "no" }}           conditional
//! {{ upper(extname(trigger.path)) }}      helper functions
//! ```
//!
//! A template is text with `{{ expression }}` placeholders. A template that is exactly one
//! placeholder evaluates to the expression's value with its type kept; anything else renders to a
//! string.

use std::borrow::Cow;
use std::fmt;

use serde_json::{Map, Number, Value};

/// Maximum nesting depth of an expression. Keeps the recursive parser and evaluator off the
/// stack limit for hostile input.
const MAX_DEPTH: usize = 64;
/// Maximum length of an expression source in bytes.
const MAX_SOURCE_LEN: usize = 16 * 1024;

/// A parse or evaluation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExprError {
    pub message: String,
}

impl ExprError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ExprError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ExprError {}

type Result<T> = std::result::Result<T, ExprError>;

/// The named values an expression can read, e.g. `nodes`, `vars`, `trigger`, `input`.
///
/// Later entries shadow earlier ones with the same name.
#[derive(Debug, Clone, Default)]
pub struct Scope<'a> {
    roots: Vec<(&'a str, &'a Value)>,
}

impl<'a> Scope<'a> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds (or shadows) a root value.
    pub fn with(mut self, name: &'a str, value: &'a Value) -> Self {
        self.roots.push((name, value));
        self
    }

    /// Adds every entry of `map` as a root value.
    pub fn with_all(mut self, map: &'a Map<String, Value>) -> Self {
        for (name, value) in map {
            self.roots.push((name.as_str(), value));
        }
        self
    }

    fn lookup(&self, name: &str) -> Option<&'a Value> {
        self.roots
            .iter()
            .rev()
            .find(|(root, _)| *root == name)
            .map(|(_, value)| *value)
    }
}

/// A parsed expression.
#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    root: Ast,
}

#[derive(Debug, Clone, PartialEq)]
enum Ast {
    Literal(Value),
    Ident(String),
    Member(Box<Ast>, String),
    Index(Box<Ast>, Box<Ast>),
    Call(String, Vec<Ast>),
    Array(Vec<Ast>),
    Not(Box<Ast>),
    Neg(Box<Ast>),
    Binary(BinOp, Box<Ast>, Box<Ast>),
    And(Box<Ast>, Box<Ast>),
    Or(Box<Ast>, Box<Ast>),
    Coalesce(Box<Ast>, Box<Ast>),
    Ternary(Box<Ast>, Box<Ast>, Box<Ast>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

impl Expr {
    /// Parses an expression (without the surrounding `{{ }}`).
    pub fn parse(source: &str) -> Result<Self> {
        if source.len() > MAX_SOURCE_LEN {
            return Err(ExprError::new("expression is too long"));
        }
        let tokens = lex(source)?;
        let mut parser = Parser {
            tokens,
            pos: 0,
            depth: 0,
        };
        let root = parser.expression()?;
        if parser.pos < parser.tokens.len() {
            return Err(ExprError::new(format!(
                "unexpected {} in expression `{}`",
                parser.tokens[parser.pos].describe(),
                source.trim()
            )));
        }
        Ok(Self { root })
    }

    /// Evaluates the expression against `scope`.
    pub fn eval(&self, scope: &Scope<'_>) -> Result<Value> {
        Ok(eval(&self.root, scope)?.into_owned())
    }
}

/// Parses and evaluates `source` in one step.
pub fn evaluate(source: &str, scope: &Scope<'_>) -> Result<Value> {
    Expr::parse(source)?.eval(scope)
}

/// Evaluates a condition that may be written with or without `{{ }}` and reports its truthiness.
pub fn evaluate_condition(source: &str, scope: &Scope<'_>) -> Result<bool> {
    let value = if source.contains("{{") {
        render(source, scope)?
    } else {
        evaluate(source, scope)?
    };
    Ok(truthy(&value))
}

/// Whether a value counts as true: everything except `null`, `false`, `0`, `""`, `[]` and `{}`.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

/// How a value is written when it is interpolated into text: strings as is, `null` as nothing,
/// arrays and objects as JSON.
pub fn display(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

// ---------------------------------------------------------------------------------------------
// Templates
// ---------------------------------------------------------------------------------------------

enum Segment<'s> {
    Text(&'s str),
    Expr(&'s str),
}

/// Splits a template into text and `{{ }}` segments. Quotes inside a placeholder are honoured, so
/// `{{ "}}" }}` works.
fn segments(template: &str) -> Result<Vec<Segment<'_>>> {
    let mut out = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find("{{") {
        if open > 0 {
            out.push(Segment::Text(&rest[..open]));
        }
        let body = &rest[open + 2..];
        let mut quote: Option<char> = None;
        let mut escaped = false;
        let mut close = None;
        let mut chars = body.char_indices().peekable();
        while let Some((idx, ch)) = chars.next() {
            match quote {
                Some(q) => {
                    if escaped {
                        escaped = false;
                    } else if ch == '\\' {
                        escaped =
                            matches!(chars.peek(), Some((_, next)) if *next == q || *next == '\\');
                    } else if ch == q {
                        quote = None;
                    }
                }
                None => {
                    if ch == '"' || ch == '\'' {
                        quote = Some(ch);
                    } else if ch == '}' && matches!(chars.peek(), Some((_, '}'))) {
                        close = Some(idx);
                        break;
                    }
                }
            }
        }
        let Some(close) = close else {
            return Err(ExprError::new("template has `{{` without a matching `}}`"));
        };
        out.push(Segment::Expr(&body[..close]));
        rest = &body[close + 2..];
    }
    if !rest.is_empty() {
        out.push(Segment::Text(rest));
    }
    Ok(out)
}

/// Whether the string contains at least one `{{ }}` placeholder.
pub fn is_template(text: &str) -> bool {
    text.contains("{{")
}

/// Checks the syntax of every placeholder in `template` without evaluating anything.
pub fn check(template: &str) -> Result<()> {
    for segment in segments(template)? {
        if let Segment::Expr(source) = segment {
            Expr::parse(source)?;
        }
    }
    Ok(())
}

/// Renders a template. A template that is exactly one placeholder returns the typed value;
/// otherwise the result is a string.
pub fn render(template: &str, scope: &Scope<'_>) -> Result<Value> {
    if !is_template(template) {
        return Ok(Value::String(template.to_owned()));
    }
    let parts = segments(template)?;
    if let [Segment::Expr(source)] = parts.as_slice() {
        return evaluate(source, scope);
    }
    let mut out = String::with_capacity(template.len());
    for part in parts {
        match part {
            Segment::Text(text) => out.push_str(text),
            Segment::Expr(source) => out.push_str(&display(&evaluate(source, scope)?)),
        }
    }
    Ok(Value::String(out))
}

/// Renders every string inside a JSON value (object values and array elements, recursively).
pub fn render_value(value: &Value, scope: &Scope<'_>) -> Result<Value> {
    Ok(match value {
        Value::String(text) => render(text, scope)?,
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| render_value(item, scope))
                .collect::<Result<_>>()?,
        ),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (key, item) in map {
                out.insert(key.clone(), render_value(item, scope)?);
            }
            Value::Object(out)
        }
        other => other.clone(),
    })
}

/// Checks the syntax of every template inside a JSON value.
pub fn check_value(value: &Value) -> Result<()> {
    match value {
        Value::String(text) => check(text),
        Value::Array(items) => items.iter().try_for_each(check_value),
        Value::Object(map) => map.values().try_for_each(check_value),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------------------------
// Lexer
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(Number),
    Str(String),
    Ident(String),
    Op(&'static str),
}

impl Token {
    fn describe(&self) -> String {
        match self {
            Token::Number(n) => format!("number {n}"),
            Token::Str(s) => format!("string {s:?}"),
            Token::Ident(s) => format!("`{s}`"),
            Token::Op(op) => format!("`{op}`"),
        }
    }
}

const OPERATORS: &[&str] = &[
    "==", "!=", "<=", ">=", "&&", "||", "??", "+", "-", "*", "/", "%", "<", ">", "!", "(", ")",
    "[", "]", ".", ",", "?", ":",
];

fn lex(source: &str) -> Result<Vec<Token>> {
    let bytes = source.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if c.is_ascii_whitespace() {
            i += 1;
        } else if c.is_ascii_digit() {
            let start = i;
            let mut float = false;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
                float = true;
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
            }
            if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                let mut j = i + 1;
                if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
                    j += 1;
                }
                if j < bytes.len() && bytes[j].is_ascii_digit() {
                    float = true;
                    i = j;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            let text = &source[start..i];
            let number = if float {
                None
            } else {
                text.parse::<i64>().ok().map(Number::from)
            }
            .or_else(|| text.parse::<f64>().ok().and_then(Number::from_f64))
            .ok_or_else(|| ExprError::new(format!("invalid number `{text}`")))?;
            tokens.push(Token::Number(number));
        } else if c == b'"' || c == b'\'' {
            // Backslash only escapes the quote character and itself, so Windows paths such as
            // 'C:\temp\new' stay intact.
            let quote = c as char;
            let mut out = String::new();
            let mut chars = source[i + 1..].char_indices().peekable();
            let mut end = None;
            while let Some((idx, ch)) = chars.next() {
                if ch == '\\' {
                    match chars.peek() {
                        Some((_, next)) if *next == quote || *next == '\\' => {
                            out.push(*next);
                            chars.next();
                        }
                        _ => out.push('\\'),
                    }
                } else if ch == quote {
                    end = Some(idx);
                    break;
                } else {
                    out.push(ch);
                }
            }
            let Some(end) = end else {
                return Err(ExprError::new("unterminated string literal"));
            };
            i += end + 2;
            tokens.push(Token::Str(out));
        } else if c.is_ascii_alphabetic() || c == b'_' || c == b'$' {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
            {
                i += 1;
            }
            tokens.push(Token::Ident(source[start..i].to_owned()));
        } else if let Some(op) = OPERATORS.iter().find(|op| source[i..].starts_with(**op)) {
            tokens.push(Token::Op(op));
            i += op.len();
        } else {
            let ch = source[i..].chars().next().unwrap_or('?');
            return Err(ExprError::new(format!("unexpected character `{ch}`")));
        }
    }
    Ok(tokens)
}

// ---------------------------------------------------------------------------------------------
// Parser (precedence climbing)
// ---------------------------------------------------------------------------------------------

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn eat_op(&mut self, op: &str) -> bool {
        if matches!(self.peek(), Some(Token::Op(found)) if *found == op) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn eat_word(&mut self, word: &str) -> bool {
        if matches!(self.peek(), Some(Token::Ident(found)) if found == word) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_op(&mut self, op: &str) -> Result<()> {
        if self.eat_op(op) {
            Ok(())
        } else {
            let found = self
                .peek()
                .map_or_else(|| "end of expression".to_owned(), Token::describe);
            Err(ExprError::new(format!("expected `{op}`, found {found}")))
        }
    }

    fn enter(&mut self) -> Result<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(ExprError::new("expression is nested too deeply"));
        }
        Ok(())
    }

    fn expression(&mut self) -> Result<Ast> {
        self.enter()?;
        let condition = self.coalesce()?;
        let result = if self.eat_op("?") {
            let then = self.expression()?;
            self.expect_op(":")?;
            let otherwise = self.expression()?;
            Ast::Ternary(Box::new(condition), Box::new(then), Box::new(otherwise))
        } else {
            condition
        };
        self.depth -= 1;
        Ok(result)
    }

    fn coalesce(&mut self) -> Result<Ast> {
        let mut left = self.or()?;
        while self.eat_op("??") {
            left = Ast::Coalesce(Box::new(left), Box::new(self.or()?));
        }
        Ok(left)
    }

    fn or(&mut self) -> Result<Ast> {
        let mut left = self.and()?;
        while self.eat_op("||") || self.eat_word("or") {
            left = Ast::Or(Box::new(left), Box::new(self.and()?));
        }
        Ok(left)
    }

    fn and(&mut self) -> Result<Ast> {
        let mut left = self.equality()?;
        while self.eat_op("&&") || self.eat_word("and") {
            left = Ast::And(Box::new(left), Box::new(self.equality()?));
        }
        Ok(left)
    }

    fn binary_level(
        &mut self,
        ops: &[(&str, BinOp)],
        next: fn(&mut Self) -> Result<Ast>,
    ) -> Result<Ast> {
        let mut left = next(self)?;
        'outer: loop {
            for (symbol, op) in ops {
                if self.eat_op(symbol) {
                    left = Ast::Binary(*op, Box::new(left), Box::new(next(self)?));
                    continue 'outer;
                }
            }
            return Ok(left);
        }
    }

    fn equality(&mut self) -> Result<Ast> {
        self.binary_level(&[("==", BinOp::Eq), ("!=", BinOp::Ne)], Self::comparison)
    }

    fn comparison(&mut self) -> Result<Ast> {
        self.binary_level(
            &[
                ("<=", BinOp::Le),
                (">=", BinOp::Ge),
                ("<", BinOp::Lt),
                (">", BinOp::Gt),
            ],
            Self::additive,
        )
    }

    fn additive(&mut self) -> Result<Ast> {
        self.binary_level(
            &[("+", BinOp::Add), ("-", BinOp::Sub)],
            Self::multiplicative,
        )
    }

    fn multiplicative(&mut self) -> Result<Ast> {
        self.binary_level(
            &[("*", BinOp::Mul), ("/", BinOp::Div), ("%", BinOp::Rem)],
            Self::unary,
        )
    }

    fn unary(&mut self) -> Result<Ast> {
        self.enter()?;
        let result = if self.eat_op("!") || self.eat_word("not") {
            Ast::Not(Box::new(self.unary()?))
        } else if self.eat_op("-") {
            Ast::Neg(Box::new(self.unary()?))
        } else {
            self.postfix()?
        };
        self.depth -= 1;
        Ok(result)
    }

    fn postfix(&mut self) -> Result<Ast> {
        let mut node = self.primary()?;
        loop {
            if self.eat_op(".") {
                match self.tokens.get(self.pos).cloned() {
                    Some(Token::Ident(name)) => {
                        self.pos += 1;
                        node = Ast::Member(Box::new(node), name);
                    }
                    // `list.0` reads naturally for positional access.
                    Some(Token::Number(n)) if n.is_u64() => {
                        self.pos += 1;
                        node = Ast::Index(Box::new(node), Box::new(Ast::Literal(n.into())));
                    }
                    _ => return Err(ExprError::new("expected a property name after `.`")),
                }
            } else if self.eat_op("[") {
                let index = self.expression()?;
                self.expect_op("]")?;
                node = Ast::Index(Box::new(node), Box::new(index));
            } else {
                return Ok(node);
            }
        }
    }

    fn list(&mut self, close: &str) -> Result<Vec<Ast>> {
        let mut items = Vec::new();
        if self.eat_op(close) {
            return Ok(items);
        }
        loop {
            items.push(self.expression()?);
            if self.eat_op(close) {
                return Ok(items);
            }
            self.expect_op(",")?;
        }
    }

    fn primary(&mut self) -> Result<Ast> {
        let Some(token) = self.tokens.get(self.pos).cloned() else {
            return Err(ExprError::new("unexpected end of expression"));
        };
        self.pos += 1;
        match token {
            Token::Number(n) => Ok(Ast::Literal(Value::Number(n))),
            Token::Str(s) => Ok(Ast::Literal(Value::String(s))),
            Token::Ident(name) => match name.as_str() {
                "true" => Ok(Ast::Literal(Value::Bool(true))),
                "false" => Ok(Ast::Literal(Value::Bool(false))),
                "null" => Ok(Ast::Literal(Value::Null)),
                _ if self.eat_op("(") => Ok(Ast::Call(name, self.list(")")?)),
                _ => Ok(Ast::Ident(name)),
            },
            Token::Op("(") => {
                let inner = self.expression()?;
                self.expect_op(")")?;
                Ok(inner)
            }
            Token::Op("[") => Ok(Ast::Array(self.list("]")?)),
            other => Err(ExprError::new(format!("unexpected {}", other.describe()))),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Evaluator
// ---------------------------------------------------------------------------------------------

static NULL: Value = Value::Null;

fn eval<'a>(ast: &'a Ast, scope: &Scope<'a>) -> Result<Cow<'a, Value>> {
    Ok(match ast {
        Ast::Literal(value) => Cow::Borrowed(value),
        Ast::Ident(name) => Cow::Borrowed(scope.lookup(name).ok_or_else(|| {
            ExprError::new(format!(
                "unknown name `{name}` (strings need quotes, e.g. \"{name}\")"
            ))
        })?),
        Ast::Member(target, name) => match eval(target, scope)? {
            Cow::Borrowed(value) => Cow::Borrowed(value.get(name.as_str()).unwrap_or(&NULL)),
            Cow::Owned(mut value) => Cow::Owned(
                value
                    .get_mut(name.as_str())
                    .map_or(Value::Null, Value::take),
            ),
        },
        Ast::Index(target, index) => {
            let index = eval(index, scope)?;
            match eval(target, scope)? {
                Cow::Borrowed(value) => index_value(value, &index)?,
                Cow::Owned(value) => Cow::Owned(index_value(&value, &index)?.into_owned()),
            }
        }
        Ast::Call(name, args) => {
            let args = args
                .iter()
                .map(|arg| eval(arg, scope).map(Cow::into_owned))
                .collect::<Result<Vec<_>>>()?;
            Cow::Owned(call(name, args)?)
        }
        Ast::Array(items) => Cow::Owned(Value::Array(
            items
                .iter()
                .map(|item| eval(item, scope).map(Cow::into_owned))
                .collect::<Result<_>>()?,
        )),
        Ast::Not(inner) => Cow::Owned(Value::Bool(!truthy(eval(inner, scope)?.as_ref()))),
        Ast::Neg(inner) => {
            let value = eval(inner, scope)?;
            Cow::Owned(match num(&value, "-")? {
                Num::Int(i) => i
                    .checked_neg()
                    .map_or_else(|| float(-(i as f64)), |v| Ok(Value::from(v)))?,
                Num::Float(f) => float(-f)?,
            })
        }
        Ast::And(left, right) => {
            let left = eval(left, scope)?;
            if truthy(&left) {
                eval(right, scope)?
            } else {
                left
            }
        }
        Ast::Or(left, right) => {
            let left = eval(left, scope)?;
            if truthy(&left) {
                left
            } else {
                eval(right, scope)?
            }
        }
        Ast::Coalesce(left, right) => {
            let left = eval(left, scope)?;
            if left.is_null() {
                eval(right, scope)?
            } else {
                left
            }
        }
        Ast::Ternary(condition, then, otherwise) => {
            if truthy(eval(condition, scope)?.as_ref()) {
                eval(then, scope)?
            } else {
                eval(otherwise, scope)?
            }
        }
        Ast::Binary(op, left, right) => {
            let left = eval(left, scope)?;
            let right = eval(right, scope)?;
            Cow::Owned(binary(*op, &left, &right)?)
        }
    })
}

fn index_value<'v>(target: &'v Value, index: &Value) -> Result<Cow<'v, Value>> {
    Ok(match (target, index) {
        (Value::Array(items), Value::Number(n)) => {
            let position = resolve_index(n, items.len());
            Cow::Borrowed(position.and_then(|p| items.get(p)).unwrap_or(&NULL))
        }
        (Value::String(text), Value::Number(n)) => {
            let position = resolve_index(n, text.chars().count());
            Cow::Owned(
                position
                    .and_then(|p| text.chars().nth(p))
                    .map_or(Value::Null, |ch| Value::String(ch.to_string())),
            )
        }
        (Value::Object(map), Value::String(key)) => Cow::Borrowed(map.get(key).unwrap_or(&NULL)),
        (Value::Null, _) => Cow::Borrowed(&NULL),
        (target, index) => {
            return Err(ExprError::new(format!(
                "cannot index {} with {}",
                type_name(target),
                type_name(index)
            )));
        }
    })
}

fn resolve_index(n: &Number, len: usize) -> Option<usize> {
    let i = n.as_i64()?;
    if i < 0 {
        len.checked_sub(usize::try_from(i.unsigned_abs()).ok()?)
    } else {
        usize::try_from(i).ok()
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[derive(Clone, Copy)]
enum Num {
    Int(i64),
    Float(f64),
}

impl Num {
    fn as_f64(self) -> f64 {
        match self {
            Num::Int(i) => i as f64,
            Num::Float(f) => f,
        }
    }
}

fn num(value: &Value, op: &str) -> Result<Num> {
    match value {
        Value::Number(n) => Ok(n
            .as_i64()
            .map(Num::Int)
            .unwrap_or_else(|| Num::Float(n.as_f64().unwrap_or(f64::NAN)))),
        other => Err(ExprError::new(format!(
            "`{op}` needs a number, got {}",
            type_name(other)
        ))),
    }
}

fn float(f: f64) -> Result<Value> {
    // Whole floats are written as integers so `10 / 2` is `5`, not `5.0`.
    if f.is_finite() && f.fract() == 0.0 && f.abs() < 9.0e15 {
        return Ok(Value::from(f as i64));
    }
    Number::from_f64(f)
        .map(Value::Number)
        .ok_or_else(|| ExprError::new("arithmetic result is not a finite number"))
}

fn binary(op: BinOp, left: &Value, right: &Value) -> Result<Value> {
    match op {
        BinOp::Eq => Ok(Value::Bool(equal(left, right))),
        BinOp::Ne => Ok(Value::Bool(!equal(left, right))),
        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
            let ordering = match (left, right) {
                (Value::Number(_), Value::Number(_)) => num(left, "<")?
                    .as_f64()
                    .partial_cmp(&num(right, "<")?.as_f64()),
                (Value::String(a), Value::String(b)) => Some(a.cmp(b)),
                _ => {
                    return Err(ExprError::new(format!(
                        "cannot compare {} with {}",
                        type_name(left),
                        type_name(right)
                    )));
                }
            };
            let Some(ordering) = ordering else {
                return Ok(Value::Bool(false));
            };
            Ok(Value::Bool(match op {
                BinOp::Lt => ordering.is_lt(),
                BinOp::Le => ordering.is_le(),
                BinOp::Gt => ordering.is_gt(),
                _ => ordering.is_ge(),
            }))
        }
        BinOp::Add => match (left, right) {
            (Value::Number(_), Value::Number(_)) => arithmetic(op, left, right),
            (Value::Array(a), Value::Array(b)) => {
                Ok(Value::Array(a.iter().chain(b).cloned().collect()))
            }
            (Value::String(_), _) | (_, Value::String(_)) => {
                Ok(Value::String(display(left) + &display(right)))
            }
            _ => Err(ExprError::new(format!(
                "cannot add {} and {}",
                type_name(left),
                type_name(right)
            ))),
        },
        _ => arithmetic(op, left, right),
    }
}

fn arithmetic(op: BinOp, left: &Value, right: &Value) -> Result<Value> {
    let symbol = match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        _ => "%",
    };
    let (a, b) = (num(left, symbol)?, num(right, symbol)?);
    if matches!(op, BinOp::Div | BinOp::Rem) && b.as_f64() == 0.0 {
        return Err(ExprError::new("division by zero"));
    }
    if let (Num::Int(a), Num::Int(b)) = (a, b) {
        let exact = match op {
            BinOp::Add => a.checked_add(b),
            BinOp::Sub => a.checked_sub(b),
            BinOp::Mul => a.checked_mul(b),
            BinOp::Div if a % b == 0 => a.checked_div(b),
            BinOp::Rem => a.checked_rem(b),
            _ => None,
        };
        if let Some(value) = exact {
            return Ok(Value::from(value));
        }
    }
    let (a, b) = (a.as_f64(), b.as_f64());
    float(match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        BinOp::Div => a / b,
        _ => a % b,
    })
}

fn equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Number(a), Value::Number(b)) => a.as_f64() == b.as_f64(),
        _ => left == right,
    }
}

// ---------------------------------------------------------------------------------------------
// Helper functions
// ---------------------------------------------------------------------------------------------

struct Args {
    name: String,
    values: Vec<Value>,
}

impl Args {
    fn arity(&self, min: usize, max: usize) -> Result<()> {
        if self.values.len() < min || self.values.len() > max {
            let expected = if min == max {
                format!("{min}")
            } else {
                format!("{min} to {max}")
            };
            return Err(ExprError::new(format!(
                "{}() takes {expected} argument(s), got {}",
                self.name,
                self.values.len()
            )));
        }
        Ok(())
    }

    fn get(&self, index: usize) -> &Value {
        self.values.get(index).unwrap_or(&NULL)
    }

    /// Argument as text: strings as is, other scalars via [`display`].
    fn text(&self, index: usize) -> Result<String> {
        match self.get(index) {
            value @ (Value::Array(_) | Value::Object(_)) => Err(ExprError::new(format!(
                "{}() expects text, got {}",
                self.name,
                type_name(value)
            ))),
            value => Ok(display(value)),
        }
    }

    fn number(&self, index: usize) -> Result<f64> {
        to_number(self.get(index)).ok_or_else(|| {
            ExprError::new(format!(
                "{}() expects a number, got {}",
                self.name,
                type_name(self.get(index))
            ))
        })
    }

    fn integer(&self, index: usize) -> Result<i64> {
        let f = self.number(index)?;
        if f.fract() != 0.0 || f.abs() > 9.0e15 {
            return Err(ExprError::new(format!(
                "{}() expects a whole number",
                self.name
            )));
        }
        Ok(f as i64)
    }
}

fn to_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

fn is_separator(ch: char) -> bool {
    ch == '/' || ch == '\\'
}

/// File name part of a path, accepting both `/` and `\` regardless of the host OS so templates
/// behave the same everywhere.
fn basename(path: &str) -> &str {
    let trimmed = path.trim_end_matches(is_separator);
    trimmed.rsplit(is_separator).next().unwrap_or(trimmed)
}

fn dirname(path: &str) -> &str {
    let trimmed = path.trim_end_matches(is_separator);
    match trimmed.rfind(is_separator) {
        Some(0) => &trimmed[..1],
        Some(idx) => &trimmed[..idx],
        None => "",
    }
}

/// Extension without the dot; empty for dotfiles and names without one.
fn extname(path: &str) -> &str {
    let name = basename(path);
    match name.rfind('.') {
        Some(idx) if idx > 0 => &name[idx + 1..],
        _ => "",
    }
}

fn stem(path: &str) -> &str {
    let name = basename(path);
    match name.rfind('.') {
        Some(idx) if idx > 0 => &name[..idx],
        _ => name,
    }
}

fn call(name: &str, values: Vec<Value>) -> Result<Value> {
    let args = Args {
        name: name.to_owned(),
        values,
    };
    let text_fn = |f: fn(&str) -> String| -> Result<Value> {
        args.arity(1, 1)?;
        Ok(Value::String(f(&args.text(0)?)))
    };
    match name {
        "len" => {
            args.arity(1, 1)?;
            let len = match args.get(0) {
                Value::String(s) => s.chars().count(),
                Value::Array(a) => a.len(),
                Value::Object(o) => o.len(),
                Value::Null => 0,
                other => {
                    return Err(ExprError::new(format!(
                        "len() expects text, a list or an object, got {}",
                        type_name(other)
                    )));
                }
            };
            Ok(Value::from(len))
        }
        "upper" => text_fn(|s| s.to_uppercase()),
        "lower" => text_fn(|s| s.to_lowercase()),
        "trim" => text_fn(|s| s.trim().to_owned()),
        "basename" => text_fn(|s| basename(s).to_owned()),
        "dirname" => text_fn(|s| dirname(s).to_owned()),
        "extname" => text_fn(|s| extname(s).to_owned()),
        "stem" => text_fn(|s| stem(s).to_owned()),
        "contains" => {
            args.arity(2, 2)?;
            Ok(Value::Bool(match args.get(0) {
                Value::Array(items) => items.iter().any(|item| equal(item, args.get(1))),
                Value::Object(map) => map.contains_key(&args.text(1)?),
                Value::Null => false,
                _ => args.text(0)?.contains(&args.text(1)?),
            }))
        }
        "starts_with" => {
            args.arity(2, 2)?;
            Ok(Value::Bool(args.text(0)?.starts_with(&args.text(1)?)))
        }
        "ends_with" => {
            args.arity(2, 2)?;
            Ok(Value::Bool(args.text(0)?.ends_with(&args.text(1)?)))
        }
        "replace" => {
            args.arity(3, 3)?;
            let from = args.text(1)?;
            if from.is_empty() {
                return Ok(Value::String(args.text(0)?));
            }
            Ok(Value::String(args.text(0)?.replace(&from, &args.text(2)?)))
        }
        "split" => {
            args.arity(2, 2)?;
            let (text, separator) = (args.text(0)?, args.text(1)?);
            let parts: Vec<Value> = if separator.is_empty() {
                text.chars().map(|ch| Value::String(ch.into())).collect()
            } else {
                text.split(&separator).map(Value::from).collect()
            };
            Ok(Value::Array(parts))
        }
        "join" => {
            args.arity(1, 2)?;
            let Value::Array(items) = args.get(0) else {
                return Err(ExprError::new("join() expects a list"));
            };
            let separator = if args.values.len() > 1 {
                args.text(1)?
            } else {
                ",".to_owned()
            };
            let parts: Vec<String> = items.iter().map(display).collect();
            Ok(Value::String(parts.join(&separator)))
        }
        "substr" => {
            args.arity(2, 3)?;
            let text = args.text(0)?;
            let count = text.chars().count();
            let start = args.integer(1)?;
            let start = if start < 0 {
                count.saturating_sub(usize::try_from(start.unsigned_abs()).unwrap_or(usize::MAX))
            } else {
                usize::try_from(start).unwrap_or(usize::MAX).min(count)
            };
            let take = if args.values.len() > 2 {
                usize::try_from(args.integer(2)?.max(0)).unwrap_or(usize::MAX)
            } else {
                usize::MAX
            };
            Ok(Value::String(text.chars().skip(start).take(take).collect()))
        }
        "number" => {
            args.arity(1, 1)?;
            float(args.number(0)?)
        }
        "string" => {
            args.arity(1, 1)?;
            Ok(Value::String(display(args.get(0))))
        }
        "bool" => {
            args.arity(1, 1)?;
            Ok(Value::Bool(match args.get(0) {
                Value::String(s) => !matches!(
                    s.trim().to_ascii_lowercase().as_str(),
                    "" | "false" | "0" | "no" | "off"
                ),
                other => truthy(other),
            }))
        }
        "round" => {
            args.arity(1, 2)?;
            let digits = if args.values.len() > 1 {
                args.integer(1)?.clamp(0, 12)
            } else {
                0
            };
            let factor = 10f64.powi(i32::try_from(digits).unwrap_or(0));
            float((args.number(0)? * factor).round() / factor)
        }
        "floor" => {
            args.arity(1, 1)?;
            float(args.number(0)?.floor())
        }
        "ceil" => {
            args.arity(1, 1)?;
            float(args.number(0)?.ceil())
        }
        "abs" => {
            args.arity(1, 1)?;
            float(args.number(0)?.abs())
        }
        "min" | "max" => {
            // Accepts either a single list or two or more numbers.
            let owned;
            let items: &[Value] = match args.values.as_slice() {
                [Value::Array(items)] => items,
                values => {
                    owned = values.to_vec();
                    &owned
                }
            };
            if items.is_empty() {
                return Ok(Value::Null);
            }
            let mut best: Option<f64> = None;
            for item in items {
                let n = to_number(item)
                    .ok_or_else(|| ExprError::new(format!("{name}() expects numbers")))?;
                best = Some(match best {
                    None => n,
                    Some(current) if name == "min" => current.min(n),
                    Some(current) => current.max(n),
                });
            }
            float(best.unwrap_or(0.0))
        }
        "default" => {
            args.arity(2, 2)?;
            let first = args.get(0);
            let missing = first.is_null() || matches!(first, Value::String(s) if s.is_empty());
            Ok(args.get(usize::from(missing)).clone())
        }
        "is_empty" => {
            args.arity(1, 1)?;
            Ok(Value::Bool(
                !truthy(args.get(0)) && !args.get(0).is_number() && !args.get(0).is_boolean(),
            ))
        }
        "keys" => {
            args.arity(1, 1)?;
            match args.get(0) {
                Value::Object(map) => Ok(map.keys().cloned().map(Value::String).collect()),
                Value::Null => Ok(Value::Array(Vec::new())),
                _ => Err(ExprError::new("keys() expects an object")),
            }
        }
        "values" => {
            args.arity(1, 1)?;
            match args.get(0) {
                Value::Object(map) => Ok(map.values().cloned().collect()),
                Value::Null => Ok(Value::Array(Vec::new())),
                _ => Err(ExprError::new("values() expects an object")),
            }
        }
        "first" | "last" => {
            args.arity(1, 1)?;
            match args.get(0) {
                Value::Array(items) => Ok(if name == "first" {
                    items.first()
                } else {
                    items.last()
                }
                .cloned()
                .unwrap_or(Value::Null)),
                Value::Null => Ok(Value::Null),
                _ => Err(ExprError::new(format!("{name}() expects a list"))),
            }
        }
        "json" => {
            args.arity(1, 1)?;
            Ok(Value::String(args.get(0).to_string()))
        }
        "parse_json" => {
            args.arity(1, 1)?;
            serde_json::from_str(&args.text(0)?)
                .map_err(|err| ExprError::new(format!("parse_json(): {err}")))
        }
        "join_path" => {
            args.arity(1, 16)?;
            let mut out = String::new();
            for index in 0..args.values.len() {
                let part = args.text(index)?;
                if part.is_empty() {
                    continue;
                }
                if !out.is_empty() && !out.ends_with(is_separator) {
                    out.push(std::path::MAIN_SEPARATOR);
                }
                let part = if out.is_empty() {
                    part.as_str()
                } else {
                    part.trim_start_matches(is_separator)
                };
                out.push_str(part);
            }
            Ok(Value::String(out))
        }
        "type" => {
            args.arity(1, 1)?;
            Ok(Value::from(type_name(args.get(0))))
        }
        "now" => {
            args.arity(0, 0)?;
            Ok(Value::from(crate::util::now_ms()))
        }
        _ => Err(ExprError::new(format!("unknown function `{name}()`"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ev(source: &str) -> Value {
        let data = json!({
            "nodes": {
                "resize": {"output": {"path": "C:\\out\\photo.final.png", "size": 2048}},
                "my-node": {"output": {"files": ["a.txt", "b.txt", "c.txt"]}}
            },
            "vars": {"count": 2, "name": "Abu", "empty": "", "ratio": 0.5, "flag": true},
            "trigger": {"path": "/home/abu/Pictures/cat.JPG", "tags": ["x", "y"]}
        });
        let scope = Scope::new()
            .with("nodes", &data["nodes"])
            .with("vars", &data["vars"])
            .with("trigger", &data["trigger"]);
        evaluate(source, &scope).unwrap_or_else(|err| panic!("`{source}` failed: {err}"))
    }

    fn err(source: &str) -> String {
        let vars = json!({"count": 2, "name": "Abu"});
        let scope = Scope::new().with("vars", &vars);
        evaluate(source, &scope)
            .expect_err("expression should fail")
            .message
    }

    #[test]
    fn property_and_index_access() {
        assert_eq!(ev("nodes.resize.output.size"), json!(2048));
        assert_eq!(ev("nodes['my-node'].output.files[1]"), json!("b.txt"));
        assert_eq!(ev("nodes[\"my-node\"].output.files[-1]"), json!("c.txt"));
        assert_eq!(ev("nodes['my-node'].output.files.0"), json!("a.txt"));
        assert_eq!(ev("trigger.tags[5]"), Value::Null);
        assert_eq!(ev("vars.name[0]"), json!("A"));
    }

    #[test]
    fn missing_properties_are_null_but_unknown_roots_fail() {
        assert_eq!(ev("nodes.nope.output.deep.deeper"), Value::Null);
        assert_eq!(ev("vars.missing ?? 'fallback'"), json!("fallback"));
        assert_eq!(ev("vars.count ?? 9"), json!(2));
        assert!(err("bogus.value").contains("unknown name `bogus`"));
        assert!(err("vars.count[\"x\"]").contains("cannot index"));
    }

    #[test]
    fn arithmetic_keeps_integers_when_exact() {
        assert_eq!(ev("1 + 2 * 3"), json!(7));
        assert_eq!(ev("(1 + 2) * 3"), json!(9));
        assert_eq!(ev("10 / 2"), json!(5));
        assert_eq!(ev("7 / 2"), json!(3.5));
        assert_eq!(ev("7 % 4"), json!(3));
        assert_eq!(ev("-vars.count + 1"), json!(-1));
        assert_eq!(ev("vars.ratio * 4"), json!(2));
        assert_eq!(ev("1.5e2 + 0"), json!(150));
        assert_eq!(
            ev("9223372036854775807 + 1"),
            json!(9_223_372_036_854_775_808.0_f64)
        );
    }

    #[test]
    fn arithmetic_errors() {
        assert_eq!(err("1 / 0"), "division by zero");
        assert_eq!(err("1 % 0"), "division by zero");
        assert!(err("vars.name - 1").contains("needs a number"));
        assert!(err("true + 1").contains("cannot add"));
        assert!(err("-'x'").contains("needs a number"));
    }

    #[test]
    fn plus_concatenates_strings_and_lists() {
        assert_eq!(ev("'a' + 1"), json!("a1"));
        assert_eq!(ev("vars.count + '-' + vars.name"), json!("2-Abu"));
        assert_eq!(ev("[1] + [2, 3]"), json!([1, 2, 3]));
        assert_eq!(ev("'x' + null"), json!("x"));
    }

    #[test]
    fn comparisons_and_equality() {
        assert_eq!(ev("vars.count >= 2 && vars.count < 3"), json!(true));
        assert_eq!(ev("1 == 1.0"), json!(true));
        assert_eq!(ev("'a' < 'b'"), json!(true));
        assert_eq!(ev("'1' == 1"), json!(false));
        assert_eq!(ev("null == vars.missing"), json!(true));
        assert_eq!(ev("[1, 2] == [1, 2]"), json!(true));
        assert_eq!(ev("vars.name != 'abu'"), json!(true));
        assert!(err("1 < 'a'").contains("cannot compare"));
    }

    #[test]
    fn boolean_logic_short_circuits() {
        assert_eq!(ev("false && bogus"), json!(false));
        assert_eq!(ev("true || bogus"), json!(true));
        assert_eq!(ev("not vars.flag or vars.count == 2"), json!(true));
        assert_eq!(ev("!vars.empty and true"), json!(true));
        assert_eq!(ev("vars.empty || 'default'"), json!("default"));
        assert_eq!(ev("vars.flag ? 'yes' : 'no'"), json!("yes"));
        assert_eq!(ev("vars.empty ? 1 : vars.count > 5 ? 2 : 3"), json!(3));
    }

    #[test]
    fn truthiness_table() {
        for falsy in [
            json!(null),
            json!(false),
            json!(0),
            json!(""),
            json!([]),
            json!({}),
        ] {
            assert!(!truthy(&falsy), "{falsy} should be falsy");
        }
        for truthy_value in [
            json!(true),
            json!(-1),
            json!("0"),
            json!([0]),
            json!({"a": 1}),
        ] {
            assert!(truthy(&truthy_value), "{truthy_value} should be truthy");
        }
    }

    #[test]
    fn string_helpers() {
        assert_eq!(ev("upper(vars.name)"), json!("ABU"));
        assert_eq!(ev("lower('ÄB')"), json!("äb"));
        assert_eq!(ev("trim('  x ')"), json!("x"));
        assert_eq!(ev("len('héllo')"), json!(5));
        assert_eq!(ev("len(trigger.tags)"), json!(2));
        assert_eq!(ev("len(vars.missing)"), json!(0));
        assert_eq!(ev("contains(vars.name, 'bu')"), json!(true));
        assert_eq!(ev("contains(trigger.tags, 'y')"), json!(true));
        assert_eq!(ev("contains(trigger.tags, 'z')"), json!(false));
        assert_eq!(
            ev("starts_with(vars.name, 'A') && ends_with(vars.name, 'u')"),
            json!(true)
        );
        assert_eq!(ev("replace('a-b-c', '-', '+')"), json!("a+b+c"));
        assert_eq!(ev("split('a,b', ',')"), json!(["a", "b"]));
        assert_eq!(ev("join(trigger.tags, '/')"), json!("x/y"));
        assert_eq!(ev("substr('abcdef', 1, 3)"), json!("bcd"));
        assert_eq!(ev("substr('abcdef', -2)"), json!("ef"));
        assert_eq!(ev("substr('abc', 10)"), json!(""));
    }

    #[test]
    fn number_and_misc_helpers() {
        assert_eq!(ev("number(' 42 ')"), json!(42));
        assert_eq!(ev("number('1.5') + 1"), json!(2.5));
        assert_eq!(ev("string(12) + string(true)"), json!("12true"));
        assert_eq!(ev("bool('no')"), json!(false));
        assert_eq!(ev("round(2.567, 2)"), json!(2.57));
        assert_eq!(ev("round(2.5)"), json!(3));
        assert_eq!(ev("floor(2.9) + ceil(2.1) + abs(-1)"), json!(6));
        assert_eq!(ev("min(3, 1, 2)"), json!(1));
        assert_eq!(ev("max([3, 9, 2])"), json!(9));
        assert_eq!(ev("default(vars.empty, 'd')"), json!("d"));
        assert_eq!(ev("default(0, 'd')"), json!(0));
        assert_eq!(
            ev("is_empty(vars.empty) && is_empty([]) && !is_empty(0)"),
            json!(true)
        );
        assert_eq!(ev("keys(vars)[0]"), json!("count"));
        assert_eq!(ev("first(trigger.tags) + last(trigger.tags)"), json!("xy"));
        assert_eq!(ev("parse_json('{\"a\":[1]}').a[0]"), json!(1));
        assert_eq!(ev("json([1, 'a'])"), json!("[1,\"a\"]"));
        assert_eq!(
            ev("type(vars) + type(1) + type(null)"),
            json!("objectnumbernull")
        );
        assert!(ev("now()").as_i64().expect("integer") > 1_600_000_000_000);
    }

    #[test]
    fn path_helpers_accept_both_separators() {
        assert_eq!(ev("basename(trigger.path)"), json!("cat.JPG"));
        assert_eq!(ev("lower(extname(trigger.path))"), json!("jpg"));
        assert_eq!(ev("stem(nodes.resize.output.path)"), json!("photo.final"));
        assert_eq!(ev("dirname(nodes.resize.output.path)"), json!("C:\\out"));
        assert_eq!(ev("dirname('/file')"), json!("/"));
        assert_eq!(ev("dirname('file')"), json!(""));
        assert_eq!(ev("extname('.gitignore')"), json!(""));
        assert_eq!(ev("basename('/a/b/')"), json!("b"));
        let joined = ev("join_path('a', '/b', 'c.txt')");
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(joined, json!(format!("a{sep}b{sep}c.txt")));
    }

    #[test]
    fn helper_errors() {
        assert!(err("nope(1)").contains("unknown function"));
        assert!(err("upper()").contains("takes 1 argument"));
        assert!(err("number('abc')").contains("expects a number"));
        assert!(err("join('a')").contains("expects a list"));
        assert!(err("upper([1])").contains("expects text"));
        assert!(err("parse_json('{')").contains("parse_json()"));
    }

    #[test]
    fn string_literals_keep_windows_paths() {
        assert_eq!(ev(r"'C:\temp\new'"), json!(r"C:\temp\new"));
        assert_eq!(ev(r#""say \"hi\"""#), json!("say \"hi\""));
        assert_eq!(ev(r"'it\'s'"), json!("it's"));
        assert_eq!(ev(r"'a\\b'"), json!(r"a\b"));
    }

    #[test]
    fn syntax_errors_are_reported() {
        for source in [
            "", "1 +", "(1", "a b", "'open", "1 ? 2", "#", "a..b", "f(1,", "[1",
        ] {
            assert!(Expr::parse(source).is_err(), "`{source}` should not parse");
        }
        let deep = "(".repeat(200) + "1" + &")".repeat(200);
        assert!(
            Expr::parse(&deep)
                .expect_err("too deep")
                .message
                .contains("nested")
        );
        let long = "1+".repeat(MAX_SOURCE_LEN);
        assert!(
            Expr::parse(&long)
                .expect_err("too long")
                .message
                .contains("too long")
        );
    }

    #[test]
    fn templates_keep_types_for_single_placeholders() {
        let vars = json!({"count": 2, "name": "Abu", "list": [1, 2]});
        let scope = Scope::new().with("vars", &vars);
        assert_eq!(render("{{ vars.count }}", &scope), Ok(json!(2)));
        assert_eq!(render("{{vars.list}}", &scope), Ok(json!([1, 2])));
        assert_eq!(render("plain", &scope), Ok(json!("plain")));
        assert_eq!(
            render("Hi {{ vars.name }}, n={{ vars.count + 1 }}!", &scope),
            Ok(json!("Hi Abu, n=3!"))
        );
        assert_eq!(render(" {{ vars.count }}", &scope), Ok(json!(" 2")));
        assert_eq!(
            render("{{ vars.none }}|{{ vars.list }}", &scope),
            Ok(json!("|[1,2]"))
        );
        assert_eq!(render("{{ '}}' + \"{{\" }}", &scope), Ok(json!("}}{{")));
    }

    #[test]
    fn template_errors() {
        let scope = Scope::new();
        assert!(render("{{ 1 + }}", &scope).is_err());
        assert!(render("{{ 1", &scope).is_err());
        assert!(check("ok {{ vars.x }} {{ upper('a') }}").is_ok());
        assert!(check("{{ vars. }}").is_err());
        assert!(check_value(&json!({"a": ["{{ 1 }}", {"b": "{{ ( }}"}]})).is_err());
    }

    #[test]
    fn render_value_walks_nested_json() {
        let vars = json!({"n": 3});
        let scope = Scope::new().with("vars", &vars);
        let rendered = render_value(
            &json!({"a": "{{ vars.n }}", "b": ["x{{ vars.n }}", 1, null], "c": {"d": "{{ vars.n > 1 }}"}}),
            &scope,
        );
        assert_eq!(
            rendered,
            Ok(json!({"a": 3, "b": ["x3", 1, null], "c": {"d": true}}))
        );
    }

    #[test]
    fn conditions_accept_both_spellings() {
        let vars = json!({"n": 3});
        let scope = Scope::new().with("vars", &vars);
        assert_eq!(evaluate_condition("vars.n > 2", &scope), Ok(true));
        assert_eq!(evaluate_condition("{{ vars.n > 5 }}", &scope), Ok(false));
        assert_eq!(evaluate_condition("{{ vars.n }}", &scope), Ok(true));
    }

    #[test]
    fn later_scope_entries_shadow_earlier_ones() {
        let (a, b) = (json!(1), json!(2));
        let scope = Scope::new().with("item", &a).with("item", &b);
        assert_eq!(evaluate("item", &scope), Ok(json!(2)));
    }
}
