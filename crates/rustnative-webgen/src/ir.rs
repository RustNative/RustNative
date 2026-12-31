//! The intermediate step between Rust and JavaScript that keeps Rust's
//! evaluation order (L7-F20, L7-F29; redesign area 3).
//!
//! An expression lowers to a [`V`]: statements that run first, then one
//! JavaScript expression evaluated after them. Control flow in value
//! position (`if`, `match`, a block, a `loop`) and in-place mutations
//! (`String::pop`, `mem::take`) produce statements; most other expressions
//! produce none.
//!
//! Rust evaluates operands left to right. When a later operand has
//! statements, those statements would run before every earlier operand's
//! expression is read, so an earlier operand must be read first, into a
//! temporary. [`Seq`] is the only way to combine operands: each operand is
//! added in written order, and adding one with statements spills every
//! earlier operand that is not already a constant. `V`'s statements are
//! private to this module, so no translation site can concatenate them by
//! hand and reorder them.

use crate::items::Cx;
use crate::ty::Ty;

/// A translated expression: statements, then a JavaScript expression.
#[derive(Debug, Clone)]
pub struct V {
    pre: Vec<String>,
    pub js: String,
    pub ty: Ty,
    /// Set when the value is a `&mut` borrow: the place it borrows, a
    /// JavaScript expression that reads and writes the same location every
    /// time it is evaluated (only constants, variables, and field and index
    /// paths of them). `js` reads the place too.
    pub mutref: Option<String>,
}

impl V {
    /// An expression with no statements before it.
    pub fn new(js: impl Into<String>, ty: Ty) -> Self {
        Self { pre: Vec::new(), js: js.into(), ty, mutref: None }
    }

    /// A `&mut` borrow of `place` (see [`V::mutref`]).
    pub fn borrow(place: impl Into<String>, ty: Ty) -> Self {
        let place = place.into();
        Self { pre: Vec::new(), js: place.clone(), ty, mutref: Some(place) }
    }

    /// The same borrow after `pre`.
    #[must_use]
    pub fn borrowing(self, place: String) -> Self {
        Self { js: place.clone(), mutref: Some(place), ..self }
    }

    /// Statements `pre` (written here, not taken from another `V`), then
    /// `js`.
    pub fn with(pre: Vec<String>, js: impl Into<String>, ty: Ty) -> Self {
        Self { pre, js: js.into(), ty, mutref: None }
    }

    /// The same statements, with the expression rewritten (no longer a
    /// borrow).
    #[must_use]
    pub fn map(self, f: impl FnOnce(&str) -> String) -> Self {
        let js = f(&self.js);
        Self { js, mutref: None, ..self }
    }

    /// The same statements and expression, with another type.
    #[must_use]
    pub fn typed(self, ty: Ty) -> Self {
        Self { ty, ..self }
    }

    /// The same value as a `Vec` (`vec![..]` is an array literal's
    /// elements in a new vector).
    #[must_use]
    pub fn typed_vec(self) -> Self {
        let ty = self.ty.unarray();
        Self { ty, ..self }
    }

    /// Whether statements run before the expression.
    pub fn has_statements(&self) -> bool {
        !self.pre.is_empty()
    }
}

/// Whether reading `js` twice, or later than written, gives the same value
/// and does nothing else: a literal or a temporary (temporaries are
/// `const`).
fn constant(js: &str) -> bool {
    let js = js.trim();
    if js.strip_prefix("$t").is_some_and(|digits| digits.chars().all(|c| c.is_ascii_digit())) {
        return true;
    }
    if matches!(js, "true" | "false" | "null" | "undefined") {
        return true;
    }
    if js.parse::<f64>().is_ok() && !js.contains(['e', 'E', 'I', 'N']) {
        return true;
    }
    // A float literal whose type is not known yet (`Cx::number`).
    if js.strip_prefix("\u{1}n").is_some_and(|rest| rest.find('\u{1}') == Some(rest.len() - 1)) {
        return true;
    }
    // A string literal from `emit::string` (JSON).
    js.len() >= 2
        && js.starts_with('"')
        && js.ends_with('"')
        && serde_json::from_str::<String>(js).is_ok()
}

/// Whether evaluating `js` twice reads the same value and does nothing:
/// a constant, a variable, or a field path of one.
pub fn simple_read(js: &str) -> bool {
    constant(js)
        || (!js.is_empty()
            && !js.starts_with(|c: char| c.is_ascii_digit() || c == '.')
            && js.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == '.'))
}

/// The functions of the runtime that only read, and are written most.
const READING: &[&str] = &[
    "rn.add",
    "rn.at",
    "rn.castFloat",
    "rn.castInt",
    "rn.checked",
    "rn.clamp",
    "rn.clone",
    "$own",
    "rn.cmp",
    "rn.div",
    "rn.eq",
    "rn.fixed",
    "rn.float",
    "rn.idx",
    "rn.mul",
    "rn.neg",
    "rn.pad",
    "rn.pow",
    "rn.rem",
    "rn.saturating",
    "rn.sub",
    "rn.trim",
    "rn.unwrap",
];

/// Whether evaluating `js` certainly writes nothing: it calls only what is
/// known to read, and holds no function that may be called.
fn quiet(js: &str) -> bool {
    let mut parts: Vec<&str> = js.split('(').collect();
    // What follows the last bracket is not called.
    parts.pop();
    !js.contains("=>")
        && parts.iter().all(|before| {
            let called = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$' | '.');
            let rest = before.trim_end_matches(called);
            match before.strip_prefix(rest).unwrap_or(before) {
                "" => !before.ends_with([')', ']']),
                "String" | "Object.is" => true,
                name => name.starts_with("Math.") || READING.contains(&name),
            }
        })
}

/// Operands in Rust's order (see the module docs).
#[derive(Debug, Default)]
pub struct Seq {
    pre: Vec<String>,
    operands: Vec<String>,
}

impl Seq {
    pub fn new() -> Self {
        Self::default()
    }

    /// Reads every operand added so far into a temporary (unless it is a
    /// constant), so what runs next cannot change what they read.
    pub fn settle(&mut self, cx: &mut Cx<'_>) {
        for operand in &mut self.operands {
            if !constant(operand) {
                let temp = cx.temp();
                self.pre.push(format!("const {temp} = {operand};"));
                *operand = temp;
            }
        }
    }

    /// Adds `value`, evaluated after every operand added before it; returns
    /// its index.
    pub fn add(&mut self, cx: &mut Cx<'_>, value: V) -> usize {
        if value.has_statements() {
            self.settle(cx);
        }
        self.pre.extend(value.pre);
        self.operands.push(value.js);
        self.operands.len() - 1
    }

    /// Adds `value`, read once into a temporary unless it is a simple read,
    /// for an expression that uses it more than once.
    pub fn add_once(&mut self, cx: &mut Cx<'_>, value: V) -> usize {
        let index = self.add(cx, value);
        if !simple_read(&self.operands[index]) {
            let operand = self.operands.pop().unwrap_or_default();
            // Earlier operands are read before it, as written.
            self.settle(cx);
            let temp = cx.temp();
            self.pre.push(format!("const {temp} = {operand};"));
            self.operands.push(temp);
        }
        index
    }

    /// A statement that runs here, written from the operands as they read
    /// now: the operation the operands were gathered for (a mutation), so
    /// no operand is read again after it.
    pub fn statement(&mut self, statement: String) {
        self.pre.push(statement);
    }

    /// Adds `value` as the last operand an expression reads, and returns it
    /// as it reads (no statements). Nothing is added after it, so it stays
    /// what it reads. A value that is not a function is read once, where
    /// it is added: the expression may read it lazily (`a ? b : c`) or
    /// twice, where Rust evaluates an argument once, eagerly.
    pub fn operand(&mut self, cx: &mut Cx<'_>, value: V) -> V {
        let ty = value.ty.clone();
        let index =
            if matches!(ty, Ty::Fn(..)) { self.add(cx, value) } else { self.add_once(cx, value) };
        V::new(self.operands[index].clone(), ty)
    }

    /// Adds `value` read once into a constant (unless it is a literal), so
    /// it reads the same however many operands follow it: a by-value
    /// receiver.
    pub fn add_const(&mut self, cx: &mut Cx<'_>, value: V) -> usize {
        let index = self.add(cx, value);
        if !constant(&self.operands[index]) {
            let temp = cx.temp();
            let operand = std::mem::replace(&mut self.operands[index], temp.clone());
            self.pre.push(format!("const {temp} = {operand};"));
        }
        index
    }

    /// Adds the value that is written to `place`, which Rust computes before
    /// it finds the place: as its own constant, if it may write anything that
    /// is read to find it.
    pub fn add_written(&mut self, cx: &mut Cx<'_>, value: V, place: &V, updates: bool) -> usize {
        // JavaScript finds the object, then the value, then writes; into a
        // variable it writes at once.
        let found_first = updates || place.js.contains(['.', '[']);
        if found_first && !quiet(&value.js) {
            self.add_const(cx, value)
        } else {
            self.add(cx, value)
        }
    }

    /// Adds an assignable place, evaluated after every operand so far: its
    /// statements, and returns its JavaScript (not an operand: it is
    /// written to, not read into a temporary).
    pub fn place(&mut self, cx: &mut Cx<'_>, place: V) -> String {
        if place.has_statements() || !simple_read(&place.js) {
            self.settle(cx);
        }
        self.pre.extend(place.pre);
        place.js
    }

    /// The operand at `index`, as it reads now (it may become a temporary
    /// when a later operand is added, so read operands after the last add).
    pub fn get(&self, index: usize) -> &str {
        &self.operands[index]
    }

    /// The operands, in order.
    pub fn operands(&self) -> &[String] {
        &self.operands
    }

    /// Writes the statements where the writer is, and returns the
    /// operands, for a statement that uses them (a loop's header).
    pub fn write(self, cx: &mut Cx<'_>) -> Vec<String> {
        for statement in self.pre {
            cx.w.line(&statement, None);
        }
        self.operands
    }

    /// The statements and an expression over the operands.
    pub fn finish(self, js: impl Into<String>, ty: Ty) -> V {
        V { pre: self.pre, js: js.into(), ty, mutref: None }
    }

    /// The statements, then `statement` (written from the operands as they
    /// finally read), with no value.
    pub fn finish_statement(mut self, statement: impl FnOnce(&[String]) -> String) -> V {
        let statement = statement(&self.operands);
        self.pre.push(statement);
        V { pre: self.pre, js: "undefined".into(), ty: Ty::Unit, mutref: None }
    }
}

impl Cx<'_> {
    /// Writes `v`'s statements and returns its expression.
    pub fn flush(&mut self, v: V) -> String {
        for statement in v.pre {
            self.w.line(&statement, None);
        }
        v.js
    }
}
