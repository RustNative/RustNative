# The client subset (Web milestone A)

Client logic is ordinary Rust, in a module marked `#[rustnative_web::client]`.
When the crate is built, the macro translates the module to a JavaScript
module and leaves the Rust in place, so the same component runs natively and
in a browser. The translation happens once per build, never per request: the
output is a static, cacheable asset, and a strict content security policy
needs no nonces for it.

```rust
#[rustnative_web::client]
pub mod counter {
    use rustnative_core::{Event, Node, NodeId, rsx};
    use rustnative_web::Effects;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
    pub struct State { pub count: i32 }

    impl State {
        pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
            if let Event::Click { target } = event {
                if target == NodeId::from_key("add") { self.count += 1; }
            }
        }

        pub fn view(&self) -> Node {
            rsx! { <Button key="add" text={format!("{} clicks", self.count)} /> }
        }
    }
}
```

The module expands to:

- its own Rust, with integer arithmetic replaced by
  `rustnative_web::client::rt`'s checked arithmetic and `rsx!` by its builder
  expansion, so an overflow panics at the same step in both languages;
- `impl ClientLogic for State`, carrying the JavaScript, the CSS its class
  strings need, the server functions it calls, and a line table from each
  JavaScript line back to the Rust (the source map);
- `pub type Island = rustnative_web::Client<State>`, a component whose props
  are the initial state.

Natively, `Island` is a component like any other: effects are carried out
through `Services`. Under a server render it registers an island, and the
browser runtime (`rn.js`) runs the generated module against the same state,
serialized with serde's defaults.

## The module

| Item | Required | Signature |
|---|---|---|
| the state type | yes | a struct or enum deriving `Clone`, `PartialEq`, `Serialize`, `Deserialize` |
| `update` | yes | `fn update(&mut self, event: Event, fx: &mut Effects<M>)` |
| `view` | yes | `fn view(&self) -> Node` |
| `message` | no | `fn message(&mut self, message: M, fx: &mut Effects<M>)`, for effect replies |
| `init` | no | `fn init(&mut self, fx: &mut Effects<M>)`, once when the component mounts |

The state type is the one with both a `view` and an `update`; a module with
two such types is refused.

Other structs, enums, free functions and inherent methods in the module are
translated too, so helpers can be factored out as usual. A name means what
its path says: `super::Item` is not the module's own `Item`, and two server
functions of one name are told apart by their paths. The translator knows a
framework type by its name, and the module compiles only if each such name
(`Point`, `Color`) is the framework's type or one the module declares. `#[serde(rename)]`
and the other renaming attributes are refused, on a type, a field or a
variant: the generated code reads Rust field names. `#[cfg]` inside the module
is refused too, and so is a `#[cfg_attr]` that holds `serde`, `derive`,
`default` or `cfg`, as the module is translated before Rust decides whether
it holds.

## What is in the subset

**Values.** Every integer type, `f32`, `f64`, `bool`, `char`, `String`,
`&str`, `Vec<T>`, arrays `[T; N]`, `Option<T>`, `Result<T, E>`, tuples, the
module's own structs and enums, shared references `&T`, `&mut T` where
[References and copies](#references-and-copies) allows it, and the framework types a view uses (`Node`, `NodeId`,
`Event` and its payloads, `LayoutStyle`, `SizeMode`, `EdgeInsets`, `Margin`,
`Typography`, `AccessibilityInfo` and its roles, `InputInterest` and
`GesturePolicy` (`Node::with_input`), `KeyCode`, `CalendarDate`,
and the other types in `rustnative_core`'s view vocabulary).

**Statements and expressions.** `let` (with patterns and `else`), `if`,
`if let` and let chains, `match` with guards and every pattern shape the
types above allow — a constant the module declares and a number's `MAX` or
`MIN` among them —, `while`, `while let`, `loop` with `break` values,
`for` over ranges and iterators, `break` and `continue` with a loop's label (a
`break` with a value leaves the innermost `loop` only), `return`,
closures, method calls, struct literals and update syntax, indexing,
compound assignment, and `as` casts between numbers.

**Arithmetic.** Integer arithmetic is checked in both languages. Values of
the 64-bit types (`i64`, `u64`, `isize`, `usize`) must stay within
±(2⁵³ − 1), the range a JavaScript number holds exactly; beyond it is an
overflow, in Rust as well, so the two never disagree. Division truncates
toward zero; `%` keeps the dividend's sign; `as` wraps and saturates as Rust
does. Rust infers an operand's or argument's integer type as it does without
the translator — an unsuffixed literal, an untyped `let`, a block or an `if`
takes the type of the other operand, the receiver of `checked_*`,
`saturating_*` and `abs_diff`, or the result.

**Formatting.** `format!`, `println!` and the other print macros, with
width, fill, alignment, sign, `#`, zero padding, precision (rounded half to
even, exactly as Rust does), `{:x}`, `{:X}`, `{:b}`, `{:o}`, and `{:?}` of
strings, chars, integers and `bool` (not of floats, collections, options, or
the module's types: join a collection's items instead). Floats display as
Rust displays them (the shortest representation that round-trips), and an
`f32` is computed and displayed as an `f32`. A float literal is of the type
that what it meets decides, before or after it, and an `f64` where nothing
does; the Rust is compiled with that type written out, so a literal whose
type the translator got wrong (a field of a type from outside the module) is
a compile error: write it, as in `0.5_f32`.

**Strings.** Lengths are UTF-8 byte counts; comparison is by code point;
`trim` uses Rust's `White_Space`. The methods: `len`, `is_empty`, `trim`,
`trim_start`, `trim_end`, `to_uppercase`, `to_lowercase`, their ASCII forms,
`contains`, `starts_with`, `ends_with`, `replace` and `split` (each of a
`&str` or a `char`), `eq_ignore_ascii_case`, `repeat`, `split_whitespace`, `lines`, `chars`, `parse`,
`push_str`, `push`, `pop`, `clear`, `to_string`, and the `char`
classification methods (`is_alphabetic`, `is_ascii_digit`, `to_digit`, …).

**Numbers.** `abs`, `pow`, `min`, `max`, `clamp`, `signum`, the `checked_*`
and `saturating_*` families, `rem_euclid`, `abs_diff`, `is_power_of_two`;
for floats, the rounding functions, `sqrt`, the trigonometric and
exponential functions, `powi`, `powf`, `is_nan`, `is_finite`, and the usual
constants (`MAX`, `MIN`, `PI`, `E`, `EPSILON`, …).
Rust leaves the precision of the trigonometric and exponential functions, of
`powi`, `powf` and `hypot` open, so their last digits may differ between the
browser and the server, as they do between two systems.

**Collections.** `Vec`'s `push`, `pop`, `insert`, `remove`, `swap_remove`,
`truncate`, `clear`, `get`, `get_mut`, `first`, `first_mut`, `last`,
`last_mut`, `iter`, `iter_mut`, `sort` and its keyed and comparator forms
(stable, as Rust's), `reverse`, `retain`, `dedup`, `extend`, `swap`,
`drain(..)`; and
iterators with `map`, `filter`, `filter_map`, `flat_map`, `flatten`,
`enumerate`, `rev`, `skip`, `take`, `step_by`, `chain`, `zip`, `count`,
`sum`, `product`, `min`, `max`, `min_by_key`, `max_by_key`, `any`, `all`,
`find`, `position`, `nth`, `last`, `fold`, `for_each`, `cloned`, `copied`,
`by_ref`, `len`, `join`, and `collect` into a `Vec` or a `String`. Where one of these, a `for` loop or a
node's constructor takes any `IntoIterator`, an `Option` is a list of none or
one. An out-of-bounds index panics with Rust's message.

Iterators are lazy, as Rust's are: an adapter's closure runs on an item when
a consumer or a `for` loop pulls it, from the front or (after `rev`) from
the back, in the order Rust's adapters pull, and a consumer that stops early
(`find`, `any`, `take`, a `break`) leaves the rest unread. `sort_by_key` and
`sort_by` call the key function or comparator a different number of times,
and on different pairs, than Rust's sort does; the order is the same, and
one that changes anything but its own variables, or prints, would show the
difference. So only one that is seen to change nothing is translated: a closure
written there, or a function of the module by its name (or a `let` that holds
one of the two), which reads, writes its own variables, and calls only methods
of the subset that read and functions of the module that are the same. All
else is refused: a `&mut` handed on, and a function that is handed in,
returned by a call, or kept in a field, a tuple or a list, whatever its type.
`sort_by_cached_key` calls its key once per element, in order, and not at
all for fewer than two, as Rust does; it, `min_by_key`, `max_by_key`,
`retain` and the iterators' closures may write.

**Conversions.** `into`, `from` and `Into::<T>::into` between integers, from
a `bool` or a `char` to an integer, from a number to a float, from a `u8` to
a `char`, from a text or a `char` to a `String`, from an array to a `Vec`,
and from a value to an `Option` of it; `try_from` from an integer to an
integer. The type an `into` makes must be written or follow from where it is
put.

**`Option` and `Result`.** `is_some`, `is_none`, `unwrap`, `expect` (a
`Result`'s panic message shows its error as `{:?}` writes it, so its error
is a string, a number, a `char`, `bool`, `()`, or a parse error), the
`unwrap_or` family, `map`, `and_then`, `filter`, `map_or`, `ok_or`, `or`,
`xor`, `zip`, `as_ref`, `ok`, `err`, `map_err`, `is_ok_and`, and the rest of
the combinators a client needs.

**Views.** `rsx!` markup, the `Node` builders, the node modifiers
(`with_class`, `with_style`, `with_state_style`, `with_accessibility`,
`hidden`, `disabled`, …), and `classes!` and `styles!`, whose rules are
compiled at build time into the page's style sheet.

A value from outside the module is written by `{}` as it is serialized, so
one whose type has a `Display` of its own may read otherwise than in Rust:
send the text along.

**Panics.** `panic!`, `unreachable!`, `todo!`, `unimplemented!`, `assert!`
and its forms, with the messages Rust writes (`internal error: entered
unreachable code: ..`, `not yet implemented`). A panic in the browser stops
the island with the same message the native component would have given.
`debug_assert!` and its forms are always checked in the page, also where the
server is a release build.

## References and copies

In JavaScript an object assigned to a second variable is shared; in Rust a
`Copy` value is copied and a `&mut` writes through to the place it
borrows. The translation keeps Rust's meaning:

- A by-value read of a `Copy` value that is a JavaScript object — a `Copy`
  struct, enum or tuple, of the module or of the framework (`EdgeInsets`,
  `Point`), an array of `Copy` values, an `Option` of one, and any value
  whose type is from outside the module —
  copies it: assigning it, passing it, returning it, binding it in a
  pattern, putting it in a struct, or calling a `self` method on it.
- A constant makes a new value wherever it is named: after
  `self.draft = EMPTY;`, a write to `self.draft` leaves `EMPTY` as it was.
- A shared reference `&T` reads what it refers to; nothing changes it while
  it lives.
- A `&mut` is a borrow of a place. `&mut place` passed to a function or
  method taking `&mut T`, a `&mut self` method, `let r = &mut place;`, the
  `Some` of `get_mut`, `first_mut`, `last_mut`, `as_mut` and
  `as_deref_mut`, what `get_or_insert_with` gives, an `iter_mut` item, an
  `into_iter` item where that is called on a `&mut`, and
  `for x in &mut v` (a `Vec`, an array or an `Option`) read and write that
  place, and so does what a pattern
  binds in one (`Some(Point { x, .. })` of `get_mut`). So do
  `iter_mut().enumerate()` and `iter_mut().zip(..)` items bound by a
  pattern, and a `&mut` passed to a closure or `fn` value whose parameter is
  typed `&mut T` (`|x: &mut i32| *x += 1`, `let f: fn(&mut i32) = inc;`, an
  `impl Fn(&mut i32)` parameter), so `*r = ..`, `*self = ..`
  (an enum's state machine) and `r.field = ..` change the caller's value.
  Its index is read, and checked, when it is borrowed.
- A `&mut` is not stored: a `&mut` in a struct field, a return type, a
  `Vec`, a tuple or a `Some(..)`, given by an `if`, a `match`, a block or a
  closure, or captured by a `move` closure is refused, as is assigning a new
  borrow to a `&mut` variable. Bind it with `let` in each branch instead.
- `match`ing through a `&mut` (`match self { State::A { n } => *n += 1 }`)
  binds places in it.
- A `move` closure that counts in what it took with it (`let p = move || { n
  += 1; n };`) is `Copy` when all it took is, and each copy counts by itself:
  after `let q = p;`, and where `p` is handed to a function twice. `&mut p`
  is no copy, and counts in `p`. A `clone()` of a closure is refused in a module
  where one without `move` gives away what it took (`let mut w = v;`): write
  `move` before it, and each has its own.

`update`, `message` and `init` take the state as a `&mut self`; the
generated module returns the state after each call, so replacing all of it
(`*self = State::default()`) works.

## Effects

`fx` is how client logic reaches outside itself. Each effect is a value in a
queue, so the native and generated code request the same effects in the same
order and a test can compare them.

| Effect | What it does |
|---|---|
| `fx.call::<F>(input, reply)` | calls server function `F`; `reply` turns its answer into a message |
| `fx.after(duration, message)` | sends `message` after a delay |
| `fx.navigate(path)`, `fx.back()` | client-side navigation |
| `fx.focus(key)` | moves focus to a node |
| `fx.copy(text)` | writes the clipboard |
| `fx.store(key, value, reply)`, `fx.load(key, reply)` | local storage; the replies are `Result`s with a `CapabilityError`, so a full or refused storage reaches the logic. It stays when somebody else signs in at the browser: put the person in the key, or empty it at sign-out ([capabilities.md](capabilities.md#capabilities-e)) |
| `fx.notify(title, body)` | a notification of the system, if the person has permitted them (not an announcement to assistive technology) |
| `fx.publish(topic, value)`, `fx.subscribe(topic, reply)` | values shared between the islands of a page |
| `fx.download(name, text)` | offers a text file to save |
| `fx.js(module, function, args, reply)` | calls hand-written JavaScript |
| `fx.http_get`, `fx.share`, `fx.locate`, `fx.open_file`, `fx.db_put`, `fx.socket_open`, `fx.worker`, `fx.capture_pointer`, `fx.set_caret_area`, … | the platform capabilities (`docs/web/capabilities.md`) |

Natively, a native host performs each through `Services`; `fx.js` answers
`CapabilityError::Unavailable`, since there is no JavaScript.

## What is outside it, and why

Code outside the subset is a compile error at the construct, not a runtime
surprise. Every refusal names what was refused, why, and the three ways
forward.

| Refused | Why |
|---|---|
| the file system, threads, processes, the network outside `fx` | a browser has none of them |
| `unsafe`, raw pointers | nothing in JavaScript to translate them to |
| `?` | match on the `Option` or `Result`, so the early return reads the same in both languages |
| shifts and bitwise operators | JavaScript's are 32-bit, and would disagree with Rust's on every wider type |
| slicing, and slice patterns | byte offsets into a UTF-16 string would disagree; index one element at a time |
| literals and constants beyond ±(2⁵³ − 1) | a JavaScript number cannot hold them exactly |
| a constant whose computation, or a step of it, goes beyond ±(2⁵³ − 1), or of which the translator cannot say that it does not | the browser computes it as the page loads, and a panic there stops the whole module; write the number |
| `{:?}` of floats | Rust's `Debug` float form differs from `Display` in ways not worth mirroring |
| a pattern that names a constant or a variant of a type the module does not declare (`super::LIMIT`, `Self::LIMIT`, a bare `Enter`) | the translator does not see its value; declare the constant in the module, and name a variant with its enum (`KeyCode::Enter`) |
| items inside functions | move them to the module |
| generic types and functions | client data has one JSON shape, and each function one JavaScript body |
| `async fn`, `async` blocks | asynchronous work is an effect; its answer is a message |
| methods the tables above do not list | each translated method is written and tested against Rust; there is no general fallback |
| `<`, `sort`, `min`, `max`, and `cmp::min`/`max` on module types | a derived order is declaration order and field by field; the runtime orders numbers, strings, characters, booleans, and vectors, tuples, and options of them |
| `<`, `sort`, `partial_cmp` of floats inside a vector, tuple, or option | a NaN there has no order, and Rust's answer to every comparison with one is `false`; compare the floats themselves |
| `==`, `eq`, `contains`, `dedup`, `assert_eq!` on a type from outside the module, or on one that holds such a value | the runtime compares field by field, and the type's `PartialEq` may be written by hand; see [Comparing outside values](#comparing-outside-values) |
| an `impl` of a trait (`PartialEq`, `Clone`, `Display`, operators, …), whatever name `use` gives it; not `Default`, `ServerFn`, `ApiSchema`, and the traits the module declares | the translated operators and methods would not call it; derive the trait, write methods of the type itself, or put an `impl` that only the server uses outside the module |
| a method whose name a trait of the module has too (`trait Copied { fn clone(&self) -> Self; }` and any `.clone()`) | Rust may take the trait's, also before a built-in one; a trait's methods are not translated, so write them in an `impl` of the type, under names of their own |
| a copy (`clone`, `cloned`, `to_vec`, `extend_from_slice`, `vec![x; n]`) or a comparison (`==`, `contains`, …) of a module type that does not derive `Clone` or `PartialEq` by that name | its `impl` is written by hand elsewhere, and the browser would not call it; derive it |
| a comparison of a module type with another type (`n == 3`), and an `impl` for another name of a type (`type M = N; impl M { .. }`) | the first is an `impl` written by hand outside the module: compare the fields; write the second for `N` |
| a macro called among the items of the module (`own!();`) | nobody sees what it makes, which may be an `impl` or a function; write that out, or move it out of the module |
| a value of a module type where a `String` or another known type is taken (`String::from(n)`, `Node::label("x", n)`) | the `impl From<N> for String` stands elsewhere; write a method, and call it |
| a type that is `Copy` without `#[derive(Copy)]` by that name (`use std::marker::Copy as K;`, an `impl` outside the module) | the browser would share what Rust copies; rustc says it, not the translator |
| a type's own `default()` beside its `Default` | they are two functions; give the type's own another name |
| an `Option` of `()` or of an `Option` (`Option<()>`, `Option<Option<T>>`, `Vec<Option<T>>::get`, `.map(\|_\| None)`) | `Some(x)` is `x` in JavaScript, so `Some(None)` would read as `None`; use an enum |
| a `&mut` stored, returned, nested, or captured by a `move` closure; assigning a new borrow to a `&mut` variable; writing through `*` anything but a `&mut` | a `&mut` is translated as the place it borrows (see [References and copies](#references-and-copies)) |
| `unwrap` and `expect` of a `Result` whose error is not a string, number, `char`, `bool`, `()` or parse error (the answer of a server function or a capability is one) | the panic message writes the error with `{:?}`; match on the `Result` |
| a `sort_by_key` key function or `sort_by` comparator that is not seen to change nothing but its own variables | the browser's sort calls it a different number of times, on other elements, than Rust's; use `sort_by_cached_key`, or record outside the sort; write a function that is handed in, returned or kept in a value as a closure there |
| `contains`, `starts_with`, `ends_with`, `split` or `replace` of a closure, a function or an array | JavaScript searches for the text it would be written as; ask the characters (`text.chars().any(\|c\| c.is_ascii_digit())`), or do it once for each |
| `drain` of a part (`drain(..2)`) | the browser takes everything out; write `drain(..)`, or take a part with `remove`, `truncate` or `retain` |
| `collect` into anything but a `Vec` or a `String`, or into a type the translator does not see | a `HashSet` or `BTreeMap` would be a list, with what is there twice; `sort` the `Vec` and `dedup` it, and write the type, as in `collect::<Vec<_>>()` |
| a range of anything but integers (`'a'..='e'`), or to a value from outside the module | the browser counts integers; go over a text's `chars()`, and give the outside value its type first |
| a value of an unknown type where a list is taken (`extend`, `chain`, `zip`, `flat_map`, a `for` loop) | it may be an `Option`, or a map; give it its type first, `let tags: Vec<String> = post.tags.clone();` |
| `sum` and `product` of `Option`s or `Result`s, or of numbers whose type the translator does not see | take the values out first; write the type, as in `sum::<u32>()` |
| an `into` whose type the translator does not see, or a conversion that [Conversions](#what-is-in-the-subset) does not list (`text.into()` to a `Vec<u8>`, `u8::try_from('a')`) | the value would stay what it was; write `u32::from(flag)`, or build the value |
| the text (`{x}`, `to_string`) of a value whose type nothing before it says, and a float in a pattern for one (`let mut last = None;`, a closure's `\|x\|`) | an `f32` would be written, and compared, as an `f64`; write the type where the variable is made, `let mut last: Option<f32> = None;` |
| `Default::default()` whose type the translator does not see | write it: `let count: i32 = Default::default();` |
| a width, a fill, a sign or a precision (`{:>8}`, `{:.2}`) for a value from outside the module, or for one that is no text, number, `bool` or parse error | each type's own `Display` decides whether it heeds them; give the value its type first, or `format!` it and pad that |
| `with_state_style` of `ControlState::Normal`, or of a state in a variable | `Normal` is the node's own style: write `.with_style(..)` |
| a block with a label, and a label again inside its own loop | JavaScript does not load a file with the second; use a function that returns, and another name |
| a `Result` where a list is taken (`extend`, `chain`, `zip`, `flat_map`, a `for` loop) | take its `.ok()`, an `Option`, or match on it |
| `.eq()` and `.ne()` of an iterator | collect both and compare the vectors with `==` |
| `.clone()` of an iterator | an iterator is pulled once; collect it, or build it twice |
| `zip` on an iterator that runs a `map` closure — `a.iter().map(f).zip(b)`, or the mapped iterator bound to a variable, returned from a block, or adapted (`enumerate`, `rev`, `skip`, ..) before `zip` | Rust's `Zip` of two random-access iterators does not pull the receiver's extra item, so `f` runs once fewer than the generic order calls it; `zip` first and map the pairs. The `map` is part of the iterator's type, so the refusal also covers the cases where Rust's count happens to agree (`chars().map(f)`, `map(f).skip(1)`); a `map` on `zip`'s argument is in the subset |
| a `&mut` passed to a closure or function value whose parameter types the translator does not know | the call must know the parameter is `&mut T` to pass the place; type the closure's parameter |
| byte string and C string literals | client data is text and numbers (`b'0'` is a `u8`) |
| a `move` closure capturing a loop's borrowed element | the closure takes copies of what it captures; copy the element into a variable first |
| a field or variant named `__proto__` | as an object key it sets the object's prototype |

### Comparing outside values

The translator sees a type from outside the module by its name only, and a
field of one not even by its type. So `item.id == wanted.id`, where both are
such fields, is refused, and the message prints the line to write:

> `item.id == wanted.id` is outside the client subset: the browser cannot
> know what `==` means for a type it has not seen. Write the type of
> `item.id` first, `let id: String = item.id.clone();`, with the type it has
> if that is not `String`, and compare `id`.

One typed side is enough:

```rust
let id: String = item.id.clone();
if id == wanted.id { /* … */ }
```

`item.id == "home"` and `item.id == self.chosen`, where `chosen: String` is a
field of the module's own state, need nothing: one side has a known type. For
two whole values of an outside type (`item == wanted`) the message says to
compare the field that decides, or to define the type in the module.

The ways forward:

1. **`#[server]`.** Mark the function `#[server]` to run it on the server, and
   call it from the client with `fx.call::<F>(..)`. Full Rust, any crate.
2. **A WebAssembly subtree** (`rustnative_web::wasm_subtree!`). The logic runs
   as full Rust compiled to WebAssembly, in the browser, for work that must be
   local and fast.
3. **`fx.js(..)`.** Hand-written JavaScript for a browser API the framework
   does not cover.

## How it is checked

`crates/rustnative-web/tests/client_subset.rs` runs each client module in
both languages, the Rust natively and the JavaScript in Node with the
browser runtime, through the same events. After every step the two must
hold the same state, realize the same elements and rules, request the same
effects, and panic at the same step with the same message.
`crates/rustnative-web/tests/client_subset_generated.rs` generates
programs in the subset (integer arithmetic of four widths at their
boundaries, floats, strings with multi-byte characters, vectors, a struct,
side effects inside operands, `move` closures, struct update, format
flags, `&mut` parameters and borrows, `Copy` structs, arrays, an enum
state machine replacing `*self`, `f32`, panic macros and `unwrap`/`expect`
messages, lazy iterator chains whose closures have side effects, and locals
named like module functions), runs each natively and in Node, and requires
the same output or the same panic message: 256 programs in every test run,
10 000 nightly with a new seed each night (`RUSTNATIVE_SUBSET_CASES`;
`RUSTNATIVE_SUBSET_SEED`, which every run prints, reproduces a run).
`crates/rustnative-web/tests/client_subset/rows.rs` is a table of what those
programs do not write, a line or two each: conversions, orders of
evaluation, variables whose type is known later, names the translator might
use itself. Its rows run in both languages too, and the rows the browser
would run otherwise are held to their refusal. A program that means
something else in the browser belongs there first.
`crates/rustnative-webgen/tests/refusals.rs` holds each refusal to its
construct and its message, with one test per expression, statement, and
pattern form the translator does not handle.

The translation keeps Rust's evaluation order: every operand that runs
statements (a `match`, a block, `v.pop()`) is evaluated in written order,
and the operands before it are read into temporaries first, so a later
side effect never changes an earlier operand. Struct fields are evaluated
before `..base`, an assignment's value before its place, and a compound
assignment of numbers its right side before the place it updates (`self.n +=
self.bump()` reads `self.n` after `bump`); an index is computed once and an
array is read after all of its indexes; an argument the browser has no use for
(`Vec::with_capacity(self.next())`) is still computed; and a `Copy` receiver
is read before the arguments. `String
+=` is `AddAssign::add_assign(&mut place, ..)`, a call, so it borrows (and
indexes) the place first, then evaluates the right side.

## The style file

`classes!` and `styles!` in client logic compile against the stylesheet the
server uses: `rustnative.toml`'s `[style] file`, or `app.css` beside the
crate. The translator reads `rustnative.toml` with the `toml` crate, as
`rustnative-build` and `rustnative-macros` do, and
`crates/rustnative-webgen/src/style_config.rs` holds the readers to the
same answer. A `rustnative.toml` that does not parse, a `style` that is not
a table, a `file` that is not a string, or one naming no file is a compile
error, never a fall back to the default classes.

## Migration notes

Code that compiled before the reference and copy model (L7-F12) may now be
refused, or mean what Rust means where it did not before:

- **Refused now.** An `Option` of `()` or of an `Option` anywhere — a
  declared type, `Vec<Option<T>>::get`/`first`/`last`/`find`, `.map(|_|
  None)` — is a compile error; use an enum (`enum Seen { No, Yes(T) }`). A
  `&mut` in a struct field, a return type or a collection, a `move` closure
  capturing a `&mut` variable, and reassigning a `&mut` variable are
  refused. `unwrap`/`expect` of a `Result` whose error type the subset
  cannot write with `{:?}` is refused; `match` on it. `.clone()` of an
  iterator is refused, and so is a `sort_by_key` key function or `sort_by`
  comparator that is not seen to change nothing (count calls with `sort_by_cached_key`,
  which calls its key once per element). `zip` on an iterator that runs a
  `map` closure is refused, however the iterator reaches it (`zip` first,
  then map the pairs). A `&mut` passed to a closure or function value whose
  parameter types the translator does not know (an untyped closure that
  forwards to a `&mut` function) is refused; type its parameter.
- **Refused now, since the web review.** A pattern that names a variant of
  an enum from outside the module (`Status::Open` of a server's type): its
  serialized name was guessed. Declare the enum in the module, or give the
  page a `bool` or a number. A `#[cfg]` or `#[cfg_attr(test, derive(..))]`
  inside the module, a block with a label, a `break` that gives an outer loop
  its value, and a second type with a `view` and an `update`.
- **Accepted now.** A short-circuiting consumer after a closure adapter
  (`.map(f).find(g)`, `.filter(f).take(n)`), which was refused while
  iterators were eager; `&mut` parameters, `&mut self` methods that assign
  `*self`, `get_mut`, `iter_mut` over any element type, and with
  `enumerate()` and `zip(..)` in a `for` pattern or closure (a collection of
  those items is still refused); closures and `fn` values with a typed
  `&mut` parameter; operands and `checked_*`/`saturating_*`/`abs_diff`
  arguments whose integer type Rust infers (an unsuffixed literal, an
  untyped `let`, a block, an `if`, a `match`, a closure call, a tuple
  field) on any integer type; `b'0'`.
- **Different results, now Rust's.** A `&mut` argument writes back to the
  caller; a `Copy` struct, array or tuple read from a place is a copy; a
  local named like a module function no longer throws a `ReferenceError`;
  `f32` sums, products and constants are `f32`'s; `Result::expect` and
  `unwrap`'s messages show the error's `{:?}`, `unreachable!(..)`'s and
  `todo!()`'s use Rust's prefixes; `abs_diff` beyond 2⁵³ is an overflow in both languages, where JavaScript
  rounded.
- **Refused now (layer-solidity L7-F12, 2026-12).** `==` and what uses it on
  a type from outside the module, `<` of floats inside a vector, tuple or
  option, `partial_cmp` of a float, and a sort key of an unknown type: see
  [What is outside it](#what-is-outside-it-and-why). Give a field of outside
  data its type first (`let id: u32 = item.id;`).
- **Different results, now Rust's (2026-12).** A copy of a framework's `Copy`
  value, or of a value from outside the module, is its own; a builder method
  (`base.width(..)`) gives a new value and leaves `base` as it was; a value
  that holds a NaN does not equal itself.
- **Different results, now Rust's (2026-12): a variable named as the
  translator's own.** `list.contains(&x)` was always `true` in the browser,
  and a sort whose key function read a variable `k`, `keyed` or `i` read the
  translator's: the names it writes hold a `$` now, which no Rust name has.
- **Different results, now Rust's (2026-12): what is done once, and when.**
  `self.n += self.bump()` lost what `bump` did to `n`, and `self.part.b =
  self.reset()` wrote into the part that `reset` had taken out; an index that
  does something (`counts[queue.pop().unwrap()] += 1`) did it twice, on the
  server too; `EdgeInsets::all(self.side())` called `side` four times, and
  `Vec::with_capacity(self.next())` never; `self.chosen.unwrap_or(self.drop())`
  read `chosen` after `drop`; `for cell in self.cells` over an array saw what
  the loop wrote to it, and `grid[self.row()][self.column()]` the array from
  before an index wrote another; `[1, 2].map(f)` gave no array. A `match` directly
  inside another through a `&mut` was a module the browser did not load.
- **Different results, now Rust's (2026-12): a copy of a closure that counts.**
  After `let mut n = 0; let p = move || { n += 1; n }; let mut a = p; let mut
  b = p;` the two counted together in the browser, and `Some(1).map(p)`, done
  twice, went on from the first.
- **Different results, now Rust's (2026-12): `into_iter()`, with items that are
  a `Copy` structure.** On a `&mut` to a `Vec`, an array or an `Option` its items
  could be copies, and `for item in list.into_iter() { item.n = 9; }` changed nothing.
  Of an `Option` that is a value it gave the value itself, and a later write to
  the `Option` showed in what was collected from it. `iter_mut().flatten()` of
  nested lists stopped with a TypeError, and goes through them now.
- **Refused now, though it was right (2026-12).** An item that `into_iter()` of
  a `&mut` gives is a `&mut`, so it is not stored (`collect()` into a `Vec`,
  `Some(item)`, a tuple), not handed to a function value whose parameter is a
  `&T`, and has no `max()` or `min()`, as with `iter_mut()`. Use `iter()` where
  the items are only read, or `f(&*item)`.
- **Refused now, and wrong in the browser before, in silence (2026-12).**
  - `text.contains(|c: char| ..)`, `starts_with(['a', 'b'])`, `split`,
    `replace` and `ends_with` of a function or an array looked for its source
    text, and found nothing.
  - `list.drain(..2)` took everything out.
  - `collect()` into a `HashSet`, a `BTreeMap` or any other collection gave a
    list, unsorted and with what was there twice.
  - `for c in 'a'..='e'` ran once or never, and a range to a number from
    outside the module counted without its type.
  - `a.max(b)` of two vectors gave the greatest element of `a`.
  - `sum::<Option<i32>>()` gave a number.
  - A `sort_by_key` function that wrote through a method (`log.retain(..)`,
    `had.take()`, a closure that counts) was not refused as one that assigns
    is, nor was one that wrote through a second name (`let g = f;`), through a
    `&mut` it handed on (`inc(k)`), through a function that was handed in,
    returned by another or kept in a field, or under a name that an inner block
    declares again.
  - An `Option` or a text from outside the module in `extend`, `chain`, `zip`,
    `flat_map` or `for` was gone over as a list.
  - `Default::default()` without a type in sight was `()`.
  - `{:>8}` and `{:.2}` of a value from outside the module padded it as a text
    and left the precision out.
  - `format!("{x}")` and `x.to_string()` of a value whose type only a later
    line says (`let mut last = None; .. last = Some(0.1_f32);`) wrote an `f32`
    as `0.10000000149011612`, and a pattern `0.1` did not match it. Integers
    and texts were right, and need their type now too.
  - `with_state_style(ControlState::Normal, ..)` set no style.
  - A block with a label in a `match` arm, and a label again inside its own
    loop, made a module the browser did not load.
- **Refused now, and wrong in the browser before: a conversion the subset
  does not know (2026-12).** `let bytes: Vec<u8> = text.into();` left a text,
  and `u8::try_from('a')` was an `Err`.
- **Different results, now Rust's (2026-12): conversions and numbers' types.**
  `let one: u32 = flag.into();` stayed `true` and `'a'.into()` a text;
  `list = array.into()` shared the array. An `f32` in a variable written
  without its type (`let x; x = 0.1_f32;`, `let mut v = vec![];
  v.push(0.1_f32);`), or out of `zip`, printed as
  `0.10000000149011612`. `1.0_f64.powf(f64::NAN)` was `NaN`, `-0` of an
  integer printed `-0` as a float, `{:.2}` of a `bool` or a parse error did
  not cut it, and `Ok(())` was not equal to `Ok(f())` of an `f` that returns
  nothing.
- **Accepted again (2026-12).** A float literal beside an `f32` in `map_or`,
  `or`, `or_else`, `xor`, `unwrap_or_else`, `get_or_insert_with` or
  `sum::<f32>()` is an `f32` without its suffix.
- **Refused now, and a page that did not start before (2026-12).** `const LIMIT: u64
  = 1_000_000_000 * 86_400 * 365;`: Rust computes it as it compiles, and the
  browser panicked with an overflow as it loaded the module.
- **`parse` is stricter than Rust (layer-solidity U41).** `parse` of an
  `i64`, `u64`, `isize` or `usize` past ±(2⁵³ − 1) is an `Err` ("number too
  large to fit in target type", or "too small") in both languages: the
  browser cannot hold the number exactly, and it may be what a person typed.
- **Style configuration.** `rustnative.toml` is read with the `toml`
  crate: a file that is not valid TOML, a `[[style]]` array, `[style.file]`,
  or a non-string `file` is a compile error in the client module, where the
  old reader silently fell back to the default classes; dotted keys
  (`style.file = ".."`) and every other TOML form are read as the server
  reads them.
