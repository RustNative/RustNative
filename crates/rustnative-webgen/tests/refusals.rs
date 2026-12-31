//! Code outside the client subset is a compile error at the construct,
//! naming the three ways forward (`PLAN.md` Web milestone A).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    reason = "tests"
)]

use quote::quote;

fn refusals(body: proc_macro2::TokenStream) -> Vec<String> {
    let module = quote! {
        mod sample {
            use rustnative_core::{Event, Node};
            use rustnative_web::Effects;
            #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State { pub count: i32, pub text: String, pub big: i64, pub items: Vec<i32> }
            impl State {
                pub fn update(&mut self, event: Event, fx: &mut Effects<()>) { #body }
                pub fn view(&self) -> Node { Node::label("x", "x") }
            }
            fn bump(k: &mut i32) -> i32 { *k += 1; *k }
            fn total(of: &Vec<i32>) -> i32 { of.iter().sum() }
            fn twice(x: i32) -> i32 { x * 2 }
            fn own_text(x: i32) -> String { let mut own = String::new(); own.push_str("x"); format!("{own}{x}") }
            fn twice_of(x: &i32) -> i32 { *x * 2 }
            fn said(x: i32) -> i32 { println!("{x}"); x }
            fn said_by(x: &i32) -> i32 { said(*x) }
        }
    };
    let mut module: syn::ItemMod = syn::parse2(module).unwrap();
    match rustnative_webgen::translate(&mut module) {
        Ok(_) => Vec::new(),
        Err(errors) => errors.iter().map(ToString::to_string).collect(),
    }
}

fn refused(body: proc_macro2::TokenStream, what: &str) {
    let errors = refusals(body.clone());
    assert!(!errors.is_empty(), "`{body}` was accepted");
    let first = &errors[0];
    assert!(first.contains(what), "`{body}`: expected a refusal about {what}, got: {first}");
    assert!(
        first.contains("#[server]")
            && first.contains("WebAssembly subtree")
            && first.contains("fx.js"),
        "the refusal names the three ways forward: {first}"
    );
}

#[test]
fn the_subset_accepts_ordinary_client_logic() {
    let errors = refusals(quote! {
        let _ = fx;
        if let Event::Click { target } = event {
            if target == rustnative_core::NodeId::from_key("add") {
                self.count += 1;
                self.items.push(self.count * 2);
                self.text = format!("{} items, {} next", self.items.len(), self.items.len() + 1);
            }
        }
    });
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn an_operator_inside_a_macros_arguments_names_its_type() {
    let module = quote! {
        mod sample {
            use rustnative_core::{Event, Node};
            use rustnative_web::Effects;
            #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State { pub text: String, pub items: Vec<i32> }
            impl State {
                pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {
                    self.text = format!("{}", self.items.len() + 1);
                }
                pub fn view(&self) -> Node { Node::label("x", "x") }
            }
        }
    };
    let mut module: syn::ItemMod = syn::parse2(module).unwrap();
    rustnative_webgen::translate(&mut module).unwrap();
    let rust = quote!(#module).to_string();
    assert!(!rust.contains("__rn_int"), "{rust}");
    assert!(rust.contains("add :: < usize >"), "{rust}");
}

#[test]
fn each_construct_outside_the_subset_is_refused() {
    refused(quote! { let _ = std::fs::read_to_string("x"); }, "`fs::read_to_string`");
    refused(quote! { let x = Some(1)?; }, "`?` operator");
    refused(quote! { let _ = self.count << 2; }, "`<<`");
    refused(quote! { let _ = &self.text[0..2]; }, "slicing");
    refused(quote! { let _ = self.text.find("a"); }, "`.find()` on String");
    refused(quote! { let _ = 9_007_199_254_740_993_i64; }, "this literal");
    refused(quote! { let _ = i64::MAX; }, "`i64::MAX`");
    refused(quote! { let _ = async { 1 }; }, "asynchronous code");
    refused(quote! { unsafe { let _ = 1; } }, "`unsafe`");
    refused(quote! { fn inner() {} }, "an item inside a function");
    refused(quote! { let _ = std::thread::spawn(|| ()); }, "`thread::spawn`");
    refused(quote! { let _ = format!("{:?}", 1.5_f64); }, "`{:?}` of f64");
}

#[test]
fn serde_renames_are_refused_because_the_generated_code_reads_rust_names() {
    let module = quote! {
        mod sample {
            use rustnative_core::{Event, Node};
            use rustnative_web::Effects;
            #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State { #[serde(rename = "c")] pub count: i32 }
            impl State {
                pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {}
                pub fn view(&self) -> Node { Node::label("x", "x") }
            }
        }
    };
    let mut module: syn::ItemMod = syn::parse2(module).unwrap();
    let errors = rustnative_webgen::translate(&mut module).expect_err("refused");
    assert!(errors[0].to_string().contains("serde(rename)"), "{}", errors[0]);
}

#[test]
fn a_module_without_view_and_update_is_explained() {
    let mut module: syn::ItemMod = syn::parse2(quote! { mod empty { pub struct State; } }).unwrap();
    let errors = rustnative_webgen::translate(&mut module).expect_err("refused");
    assert!(errors[0].to_string().contains("fn view(&self) -> Node"), "{}", errors[0]);
}

/// Translates a view that sizes a label from `field`, a field of type `ty`.
fn fixed_from(ty: proc_macro2::TokenStream) -> Result<String, Vec<String>> {
    let module = quote! {
        mod sample {
            use rustnative_core::{Event, LayoutStyle, Node, SizeMode};
            use rustnative_web::Effects;
            #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State { pub field: #ty }
            impl State {
                pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {}
                pub fn view(&self) -> Node {
                    Node::label_with_layout(
                        "x",
                        "x",
                        LayoutStyle::new().width(SizeMode::Fixed(self.field - 50)),
                    )
                }
            }
        }
    };
    let mut module: syn::ItemMod = syn::parse2(module).unwrap();
    rustnative_webgen::translate(&mut module)
        .map(|translation| translation.js)
        .map_err(|errors| errors.iter().map(ToString::to_string).collect())
}

#[test]
fn a_fixed_size_takes_a_u32_and_refuses_any_other_integer() {
    // L0-F4 (U30): `SizeMode::Fixed` holds a `u32`, so `field - 50` is
    // checked as u32 arithmetic and a negative size throws where it is made.
    let js = fixed_from(quote!(u32)).unwrap();
    assert!(js.contains("rn.sub(self.field, 50, \"u32\")"), "{js}");
    for ty in [quote!(i32), quote!(i64), quote!(u16)] {
        let errors = fixed_from(ty.clone()).expect_err("a mismatched argument is refused");
        assert!(errors[0].contains("u32"), "`{ty}`: {}", errors[0]);
    }
}

/// A module of `items` beside the usual state, translated.
fn module_refusals(items: proc_macro2::TokenStream) -> Vec<String> {
    let module = quote! {
        mod sample {
            use rustnative_core::{Event, Node};
            use rustnative_web::Effects;
            #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State { pub count: i32 }
            impl State {
                pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {}
                pub fn view(&self) -> Node { Node::label("x", "x") }
            }
            #items
        }
    };
    let mut module: syn::ItemMod = syn::parse2(module).unwrap();
    match rustnative_webgen::translate(&mut module) {
        Ok(_) => Vec::new(),
        Err(errors) => errors.iter().map(ToString::to_string).collect(),
    }
}

// Every `syn::Expr`, `syn::Stmt`, and `syn::Pat` variant the translator
// does not handle is refused at the construct, with the ways forward: one
// test per variant (plan task 5.2). The list is by hand, from syn 2.0.119: a
// variant that a later syn adds is refused by the last arm, and nothing here
// asks for its test.
macro_rules! refuses {
    ($($name:ident: { $($body:tt)* } => $what:literal;)*) => {$(
        #[test]
        fn $name() {
            refused(quote! { let _ = &event; let _ = &fx; $($body)* }, $what);
        }
    )*};
}

refuses! {
    expr_async_block_is_refused: { let _f = async { 1 }; } => "asynchronous code";
    expr_await_is_refused: { let _v = self.count.await; } => "asynchronous code";
    expr_const_block_is_refused: { let _v = const { 1 }; } => "this expression";
    expr_infer_is_refused: { let _v: i32 = _; } => "this expression";
    expr_let_outside_a_condition_is_refused: { let _v = (let Some(_x) = Some(1)); } => "`let` outside";
    expr_raw_address_is_refused: { let _p = &raw const self.count; } => "this expression";
    expr_try_operator_is_refused: { let _v = Some(1)?; } => "the `?` operator";
    expr_unsafe_block_is_refused: { let _v = unsafe { 1 }; } => "`unsafe`";
    expr_yield_is_refused: { let _v = yield 1; } => "this expression";
    stmt_item_is_refused: { fn inner() {} inner(); } => "item";
    pat_slice_is_refused: { match self.text.as_str() { [..] => {} } } => "a slice pattern";
    pat_const_block_is_refused: { match self.count { const { 1 } => {} _ => {} } } => "this pattern";
    pat_macro_is_refused: { match self.count { m!() => {} _ => {} } } => "this pattern";
    expr_try_block_is_refused: { let _v: Option<i32> = try { 1 }; } => "this expression";
    expr_verbatim_is_refused: { let _v = become 1; } => "this expression";
    pat_verbatim_is_refused: { match self.count { box _v => {} } } => "this pattern";
}

#[test]
fn ordering_a_module_type_is_refused() {
    // L7-F12 (1, 2): a derived order is declaration order and field-wise;
    // the runtime compared variant names, or objects as equal.
    let errors = module_refusals(quote! {
        #[derive(Clone, Copy, PartialEq, PartialOrd)]
        pub enum Level { High, Low }
        pub fn lower(a: Level, b: Level) -> bool { a < b }
        pub fn sorted(mut v: Vec<Level>) -> Vec<Level> { v.sort(); v }
    });
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors.iter().all(|error| error.contains("derived order")), "{errors:?}");
}

#[test]
fn ordering_floats_inside_another_value_is_refused() {
    // L7-F12: the runtime's order answers equal for a NaN, which has none, so
    // `(NaN, 1) <= (0.0, 1)` was true.
    for body in [
        quote! { a < b },
        quote! { a >= b },
        quote! { vec![a.0] < vec![b.0] },
        quote! { Some(a.0) <= Some(b.0) },
        quote! { a.0.partial_cmp(&b.0).is_some() },
    ] {
        let errors = module_refusals(quote! {
            pub fn asked(a: (f64, i32), b: (f64, i32)) -> bool { #body }
        });
        assert_eq!(errors.len(), 1, "{body}: {errors:?}");
        assert!(errors[0].contains("no floats inside those"), "{body}: {errors:?}");
    }
    for body in [quote! { a.0 < b.0 }, quote! { a.1 < b.1 }, quote! { (a.1, "x") < (b.1, "y") }] {
        let errors = module_refusals(quote! {
            pub fn asked(a: (f64, i32), b: (f64, i32)) -> bool { #body }
        });
        assert_eq!(errors, Vec::<String>::new(), "{body}");
    }
}

#[test]
fn comparing_a_type_from_outside_the_module_is_refused() {
    // L7-F12: `==` was field by field whatever the type's `PartialEq` says.
    let asked = |body: proc_macro2::TokenStream| {
        module_refusals(quote! {
            use crate::shop::{Money, Sums};
            #[derive(Clone, PartialEq)]
            pub struct Line { pub id: u32, pub price: Money, pub next: Vec<Line>, pub sums: Sums }
            #[derive(Clone, PartialEq)]
            pub enum Sum { None, Of(Money) }
            #[derive(Clone, PartialEq)]
            pub struct Tree { pub id: u32, pub under: Vec<Tree> }
            pub fn asked(a: &Money, b: &Money, l: &Line, m: &Line, s: &Sum, t: &Tree, v: Vec<Money>) -> bool {
                let mut v = v;
                #body
            }
        })
    };
    // The message names the expression, says why, and prints the line to
    // write, in the names of the expression.
    let unseen = "is outside the client subset: the browser cannot know what `==` means for a type it has not seen";
    let field = "Write the type of `a.unit` first, `let unit: String = a.unit.clone();`, with the type it has if \
                 that is not `String`, and compare `unit`";
    let whole = "Compare the field of `Money` that decides, with its type written first, as in \
                 `let id: String = a.id.clone();` and then `id == b.id`, or define `Money` in this module";
    let held = "Compare the field of `Money` that decides, with its type written first, as in \
                `let id: String = item.id.clone();`, or define `Money` in this module";
    for (body, expression, instead) in [
        (quote! { a.unit == b.unit }, "a.unit == b.unit", format!(". {field}")),
        (quote! { (a.unit) != b.unit }, "(a.unit) != b.unit", format!(". {field}")),
        (quote! { a.unit.eq(&b.unit) }, "a.unit.eq(&b.unit)", format!(". {field}")),
        (quote! { { assert_eq!(a.unit, b.unit); true } }, "assert_eq!(a.unit, b.unit)", format!(". {field}")),
        (quote! { a == b }, "a == b", format!(". {whole}")),
        (
            quote! { *a == l.sums.first },
            "*a == l.sums.first",
            whole.replace("b.id", "l.sums.first.id"),
        ),
        (quote! { *a != *b }, "*a != *b", format!(". {whole}")),
        (quote! { a.eq(b) }, "a.eq(b)", format!(". {whole}")),
        (quote! { { assert_eq!(a, b, "same"); true } }, "assert_eq!(a, b)", format!(". {whole}")),
        (quote! { l == m }, "l == m", format!(", and `Line` holds a `Money`. {held}")),
        (quote! { l.ne(m) }, "l.ne(m)", format!(", and `Line` holds a `Money`. {held}")),
        (quote! { s == s }, "s == s", format!(", and `Sum` holds a `Money`. {held}")),
        (
            quote! { (1, a.clone()) == (1, b.clone()) },
            "(1, a.clone()) == (1, b.clone())",
            format!("Money)` holds a `Money`. {held}"),
        ),
        (
            quote! { Some(a.clone()) == Some(b.clone()) },
            "Some(a.clone()) == Some(b.clone())",
            format!("Option<Money>` holds a `Money`. {held}"),
        ),
        (
            quote! { v.contains(a) },
            "v.contains(a)",
            ". Compare the field of `Money` that decides, with its type written first, as in \
             `v.iter().any(|item| { let id: String = item.id.clone(); id == a.id })`, or define `Money` in \
             this module"
                .to_owned(),
        ),
        (quote! { { v.dedup(); true } }, "v.dedup()", format!(". {held}")),
        // As it was written, not as the translation rewrites it.
        (quote! { v[l.id as usize + 1] == *a }, "v[l.id as usize + 1] == *a", String::new()),
    ] {
        let errors = asked(body);
        assert_eq!(errors.len(), 1, "{expression}: {errors:#?}");
        assert!(errors[0].starts_with(&format!("`{expression}` {unseen}")), "{errors:#?}");
        assert!(errors[0].contains(&instead), "{instead}\n{errors:#?}");
    }
    // What the messages print is in the subset, written as printed.
    for body in [
        quote! { { let unit: String = a.unit.clone(); unit == b.unit } },
        quote! { { let id: String = a.id.clone(); id == b.id } },
        quote! { v.iter().any(|item| { let id: String = item.id.clone(); id == a.id }) },
        quote! { a.cents == 5 },
        quote! { a.unit == "EUR" },
        quote! { { let x: i64 = a.cents; let y: i64 = b.cents; x == y } },
        quote! { l.id == m.id },
        quote! { t == t },
    ] {
        assert_eq!(asked(body.clone()), Vec::<String>::new(), "{body}");
    }
    // Nor is an order known: a variant's name, or an object, has none here.
    let errors = asked(quote! { { v.sort_by_key(|money| money.unit); true } });
    assert_eq!(errors.len(), 1, "{errors:#?}");
    for part in [
        "`.sort_by_key()` by a value whose type is not written in this module",
        "derived order",
        "`let unit: String = item.unit.clone();`",
    ] {
        assert!(errors[0].contains(part), "{part}: {errors:#?}");
    }
}

#[test]
fn a_hand_written_standard_trait_impl_is_refused() {
    // L7-F12 (3): `==` stayed structural while the impl was skipped.
    let errors = module_refusals(quote! {
        #[derive(Clone)]
        pub struct Loose { pub value: i32 }
        impl PartialEq for Loose {
            fn eq(&self, _other: &Self) -> bool { true }
        }
    });
    assert!(errors.iter().any(|error| error.contains("`impl PartialEq for Loose`")), "{errors:?}");
}

#[test]
fn an_option_of_unit_is_refused() {
    // L7-F12 (5): `Some(())` and `None` were both `null`.
    refused(quote! { let _ = (&event, &fx); let _seen = Some(()); }, "`Option<()>`");
}

#[test]
fn an_option_that_would_read_some_none_as_none_is_refused() {
    // L7-F12: `Some(x)` is `x`, so `Some(None)` was `None`.
    refused(
        quote! { let _ = (&event, &fx); let _o: Option<Option<i32>> = Some(None); },
        "`Option<Option<i32>>`",
    );
    refused(
        quote! { let _ = (&event, &fx); let v: Vec<Option<i32>> = vec![None]; let _g = v.get(0); },
        "`Option<Option<i32>>`",
    );
    refused(
        quote! { let _ = (&event, &fx); let _m = Some(1).map(|_| None::<i32>); },
        "`Option<Option<i32>>`",
    );
    let errors = module_refusals(quote! { pub fn nested() -> Option<Option<i32>> { None } });
    assert!(errors.iter().any(|error| error.contains("Option<Option<i32>>")), "{errors:?}");
}

#[test]
fn a_mut_reference_is_refused_where_it_is_not_a_place() {
    // L7-F12: a `&mut` is a cell over a place; it is not stored.
    let errors = module_refusals(quote! { pub struct Holder<'a> { pub r: &'a mut i32 } });
    assert!(errors.iter().any(|error| error.contains("&mut i32")), "{errors:?}");
    let errors =
        module_refusals(quote! { pub fn pick(v: &mut Vec<i32>) -> &mut i32 { &mut v[0] } });
    assert!(errors.iter().any(|error| error.contains("&mut i32")), "{errors:?}");
    refused(
        quote! { let _ = (&event, &fx); let mut a = 1; let r = &mut a; let f = move || *r; let _ = f(); },
        "a `move` closure capturing a `&mut`",
    );
    refused(
        quote! { let _ = (&event, &fx); let mut a = 1; let mut b = 2; let mut r = &mut a; r = &mut b; *r += 1; },
        "reassigning a `&mut` variable",
    );
}

#[test]
fn a_mut_reference_may_be_discarded() {
    // The way to say that an argument is not used; the tuple keeps nothing.
    let errors = refusals(quote! { let _ = (event, fx); });
    assert!(errors.is_empty(), "{errors:?}");
    refused(quote! { let _ = &event; let _kept = (1, fx); }, "a `&mut Effects<()>`");
}

// L7-F12: the browser threw at the first two, and the last was never equal.
#[test]
fn what_is_no_list_in_the_browser_is_refused_where_one_is_taken() {
    let result = "a `Result` taken as a list";
    refused(
        quote! { let _ = (event, fx); let one: Result<i32, i32> = Ok(4); self.items.extend(one); },
        result,
    );
    refused(
        quote! { let _ = (event, fx);
        self.items = vec![1, 2].into_iter().flat_map(|n| if n == 1 { Ok(n) } else { Err(n) }).collect(); },
        result,
    );
    refused(
        quote! { let _ = (event, fx); if self.items.iter().eq(vec![1].iter()) { self.count = 1; } },
        "`.eq()` of an iterator",
    );
}

#[test]
fn iterators_are_lazy_so_a_short_circuiting_consumer_after_an_adapter_is_in_the_subset() {
    // L7-F12 (6): iterators were eager arrays; they are pulled lazily now.
    let errors = refusals(
        quote! { let _ = (&event, &fx); let _first: i32 = self.items.iter().map(|x| 10 / x).take(1).sum(); },
    );
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn a_module_type_shadows_the_framework_type_of_its_name() {
    // L7-F12: the type reader resolved framework names first, so a module
    // `Point` with `i64` fields was read as the framework's `i32` one.
    let module = quote! {
        mod sample {
            use rustnative_core::{Event, Node};
            use rustnative_web::Effects;
            #[derive(Clone, Copy, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct Point { pub x: i64 }
            #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State { pub at: Point }
            impl State {
                pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) { self.at.x = self.at.x * 3; }
                pub fn view(&self) -> Node { Node::label("x", "x") }
            }
        }
    };
    let mut module: syn::ItemMod = syn::parse2(module).unwrap();
    let js = rustnative_webgen::translate(&mut module).map_or_else(
        |e| panic!("{:?}", e.iter().map(ToString::to_string).collect::<Vec<_>>()),
        |t| t.js,
    );
    assert!(js.contains("\"i64\""), "{js}");
}

#[test]
fn a_proto_field_is_refused() {
    // L7-F10: `{ __proto__: v }` sets the prototype.
    let errors = module_refusals(quote! {
        #[derive(Clone, PartialEq)]
        pub struct Odd { pub __proto__: i32 }
    });
    assert!(errors.iter().any(|error| error.contains("`__proto__`")), "{errors:?}");
}

#[test]
fn a_move_closure_capturing_a_borrowed_element_is_refused() {
    // L7-F21: an alias of a place cannot be copied into the closure.
    refused(
        quote! {
            let _ = (&event, &fx);
            for x in self.items.iter_mut() {
                let f = move |y: i32| *x + y;
                let _ = f(1);
            }
        },
        "a `move` closure capturing a `&mut`",
    );
}

#[test]
fn a_zip_of_an_iterator_that_runs_a_map_closure_is_refused_however_it_arrives() {
    // U40 re-review N3 and re-review 2: Rust's `Zip` of random-access
    // iterators skips the receiver's extra item, so its `map` closure runs
    // once fewer. The `map` is in the iterator's type, so a binding, a
    // block, an adapter after it, or a `for` loop does not hide it.
    let zipped = "a `zip` of an iterator that runs a `map` closure";
    refused(
        quote! { let _ = (&event, &fx); let b = vec![1]; let _n = self.items.iter().map(|x| x * 2).zip(b.iter()).count(); },
        zipped,
    );
    refused(
        quote! { let _ = (&event, &fx); let b = vec![1]; let m = self.items.iter().map(|x| x * 2); let _n = m.zip(b.iter()).count(); },
        zipped,
    );
    refused(
        quote! { let _ = (&event, &fx); let b = vec![1]; let m = self.items.iter().map(|x| x * 2).enumerate(); let _n = m.zip(b.iter()).count(); },
        zipped,
    );
    refused(
        quote! { let _ = (&event, &fx); let b = vec![1]; let m = self.items.iter().map(|x| x * 2); for (x, y) in m.zip(b.iter()) { self.count += x + y; } },
        zipped,
    );
    refused(
        quote! { let _ = (&event, &fx); let b = vec![1]; let _n = { self.items.iter().map(|x| x * 2) }.zip(b.iter()).count(); },
        zipped,
    );
    refused(
        quote! { let _ = (&event, &fx); let b = vec![1]; let m = self.items.iter().map(|x| x * 2).rev().skip(1); let _n = m.zip(b.iter()).count(); },
        zipped,
    );
    refused(
        quote! { let _ = (&event, &fx); let b = vec![1]; let m = b.iter().map(|x| x * 2); let _n = self.items.iter().zip(m).zip(b.iter()).count(); },
        zipped,
    );
    // A `map` on the argument's side, and a `filter` before `zip`, run their
    // closures as Rust does.
    let errors = refusals(quote! {
        let _ = (&event, &fx);
        let b = vec![1];
        let m = b.iter().map(|x| x * 2);
        let _n = self.items.iter().zip(m).count();
        let f = self.items.iter().filter(|x| **x > 0);
        let _k = f.zip(b.iter()).count();
        let _j = self.items.iter().zip(b.iter()).map(|(x, y)| x + y).count();
    });
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn arithmetic_names_its_integer_type_so_rust_infers_untyped_operands() {
    // U40 re-review 2, N2: the checked functions were generic over their
    // operands, so an operand whose type Rust infers (`let step = 1`) fell
    // back to `i32`. The rewritten Rust names the type the translator
    // resolved, and `Checked`'s methods take the receiver's type.
    let module = quote! {
        mod sample {
            use rustnative_core::{Event, Node};
            use rustnative_web::Effects;
            #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State { pub small: u8, pub big: i64 }
            impl State {
                pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) {
                    let step = 1;
                    self.small = self.small.saturating_sub(step);
                    let d = 3;
                    let e = d % 2;
                    self.big = self.big + e / 1;
                    self.small = self.small.checked_add(if self.big > 0 { 1 } else { 2 }).unwrap_or(0);
                }
                pub fn view(&self) -> Node { Node::label("x", "x") }
            }
        }
    };
    let mut module: syn::ItemMod = syn::parse2(module).unwrap();
    rustnative_webgen::translate(&mut module).unwrap();
    let rust = quote!(#module).to_string();
    assert!(!rust.contains("__rn_int"), "{rust}");
    assert!(rust.contains("rem :: < i64 >"), "{rust}");
    assert!(rust.contains("div :: < i64 >"), "{rust}");
    assert!(rust.contains("add :: < i64 >"), "{rust}");
    assert!(rust.contains(". saturating_sub (step)"), "{rust}");
}

#[test]
fn iter_mut_with_enumerate_and_zip_is_in_the_subset_but_not_stored() {
    // U40 re-review N4: the items are cells, bound by a pattern; a
    // collection of them is refused, and the refusal reads as English.
    let errors = refusals(quote! {
        let _ = (&event, &fx);
        let b = vec![1, 2];
        for (i, r) in self.items.iter_mut().enumerate() { *r += i as i32; }
        for (r, e) in self.items.iter_mut().zip(b.iter()) { *r += *e; }
    });
    assert!(errors.is_empty(), "{errors:?}");
    let errors = refusals(quote! {
        let _ = (&event, &fx);
        let _p: Vec<(usize, &mut i32)> = self.items.iter_mut().enumerate().collect();
    });
    assert!(errors.iter().any(|error| error.contains("&mut i32")), "{errors:?}");
    assert!(
        errors.iter().all(|error| !error.contains("an `an") && !error.contains("a `an")),
        "{errors:?}"
    );
}

#[test]
fn a_closure_or_fn_value_with_a_mut_parameter_is_called_with_a_cell() {
    // U40 re-review N1: an indirect call lowered its arguments with no
    // parameter types, so `&mut place` arrived as the bare value.
    let errors = refusals(quote! {
        let _ = (&event, &fx);
        let inc = |x: &mut i32| *x += 1;
        inc(&mut self.count);
        let f: fn(&mut i32) = |x| *x += 2;
        f(&mut self.count);
    });
    assert!(errors.is_empty(), "{errors:?}");
}

// L7-F16: what a browser kept is read back only by a module whose state has
// the same shape, so the shape follows the state's fields and nothing else.
#[test]
fn a_states_shape_follows_its_fields_only() {
    let shape = |item: proc_macro2::TokenStream, step: proc_macro2::TokenStream| {
        let mut module: syn::ItemMod = syn::parse2(quote! {
            mod sample {
                use rustnative_core::{Event, Node};
                use rustnative_web::Effects;
                #item
                #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
                pub struct State { pub items: Vec<Item>, pub count: i32 }
                impl State {
                    pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) { #step }
                    pub fn view(&self) -> Node { Node::label("x", "x") }
                }
            }
        })
        .unwrap();
        let js = rustnative_webgen::translate(&mut module).unwrap().js;
        let at = js.find("shape: ").expect("the module says its state's shape");
        js.get(at..).unwrap().split(',').next().unwrap().to_owned()
    };
    let one = quote! { self.count += 1; };
    let derives = quote! {
        #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
    };
    let first = shape(quote! { #derives pub struct Item { pub name: String } }, one.clone());
    let documented = quote! { #derives #[doc = "One."] pub struct Item { pub name: String } };
    assert_eq!(shape(documented, quote! { self.count += 2; }), first);
    let changed = quote! { #derives pub struct Item { pub name: i32 } };
    assert_ne!(shape(changed, one.clone()), first, "a field of a type inside the state");
    let more = quote! { #derives pub struct Item { pub name: String, pub done: bool } };
    assert_ne!(shape(more, one), first);
}

#[test]
fn a_constant_the_module_does_not_declare_is_no_pattern() {
    let capital = "a name with a capital is a constant or a variant";
    refused(
        quote!(match self.count {
            LIMIT => {}
            _ => {}
        }),
        capital,
    );
    refused(quote!(if let Some(super::LIMIT) = Some(self.count) {}), "`super::LIMIT`");
    refused(quote!(let (Enter, _) = (1, 2);), capital);
    refused(quote!(let _ = matches!(self.count, State::LIMIT | 1);), "`State::LIMIT`");
    refused(
        quote!(match self.count {
            outside::Kind::Empty => {}
            _ => {}
        }),
        "`outside::Kind::Empty`",
    );
    refused(
        quote!(match self.count {
            i64::MAX => {}
            _ => {}
        }),
        "beyond",
    );
    // Of a type from outside, whose `==` the browser does not know.
    let errors = module_refusals(quote! {
        const HOME: Spot = Spot { x: 1 };
        fn home(spot: &Spot) -> bool { matches!(*spot, HOME) }
    });
    assert!(errors[0].contains("a pattern that compares with a constant of `Spot`"), "{errors:?}");
}

/// A name in lower case may be a constant too, which a `use` brought in:
/// rustc refuses `limit @ _` where it is one.
#[test]
fn a_name_a_pattern_binds_can_be_no_constant() {
    let mut module: syn::ItemMod = syn::parse_quote! {
        mod sample {
            use super::limit;
            pub struct State { pub count: i32 }
            impl State {
                pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
                    match self.count { limit => {} }
                    if let Event::Click { target } = event {}
                    let Some(a) = Some(1) else { return };
                    let _ = matches!(self.count, b if b > 1);
                    let State { count } = self;
                }
                pub fn view(&self) -> Node { Node::label("x", "x") }
            }
        }
    };
    rustnative_webgen::translate(&mut module).unwrap();
    let rust = quote!(#module).to_string();
    for written in ["limit @ _ =>", "{ target : target @ _ }", "Some (a @ _)", ", b @ _ if"] {
        assert!(rust.contains(written), "no `{written}` in {rust}");
    }
    assert!(rust.contains("let State { count } = self"), "{rust}");
}

#[test]
fn a_rest_pattern_before_an_element_needs_to_know_how_many_there_are() {
    let uncounted = "`..` before an element of this value";
    let errors = module_refusals(quote! {
        fn last(item: &super::Item) -> i32 { let (.., last) = item.pair; last }
    });
    assert!(errors[0].contains(uncounted), "{errors:?}");
    let errors = module_refusals(quote! {
        fn first(item: &super::Item) -> i32 { let (first, ..) = item.pair; first }
    });
    assert!(errors.is_empty(), "{errors:?}");
}

/// Web review 3: an item is found by its path, not by its last name alone.
#[test]
fn a_path_to_another_module_is_not_an_item_of_this_one() {
    let kind = quote!(
        #[derive(Clone, PartialEq)]
        pub enum Kind {
            Empty,
            Full { by: i32 },
            Of(i32),
        }
    );
    let other = |function: proc_macro2::TokenStream, what: &str| {
        let errors = module_refusals(quote!(#kind #function));
        assert!(errors.iter().any(|error| error.contains(what)), "`{what}` in {errors:?}");
    };
    other(
        quote!(
            fn f() {
                let _ = super::Kind::Empty;
            }
        ),
        "`super::Kind::Empty`",
    );
    other(
        quote!(
            fn f() {
                let _ = super::Kind::Of(1);
            }
        ),
        "`Kind::Of`",
    );
    other(
        quote!(
            fn f() {
                let _ = super::Kind::Full { by: 1 };
            }
        ),
        "`Kind::Full { .. }`",
    );
    other(
        quote!(
            fn f(k: &Kind) -> bool {
                matches!(k, super::Kind::Empty)
            }
        ),
        "`super::Kind::Empty`",
    );
    other(
        quote!(
            fn f(k: &Kind) -> bool {
                matches!(k, super::Kind::Of(1))
            }
        ),
        "`Of(..)`",
    );
    other(
        quote!(
            fn f(k: &Kind) -> bool {
                matches!(k, super::Kind::Full { .. })
            }
        ),
        "`Full { .. }`",
    );
    let errors = module_refusals(quote! {
        #kind
        fn f(k: &self::Kind) -> bool { matches!(k, self::Kind::Empty | self::Kind::Of(1)) }
    });
    assert!(errors.is_empty(), "{errors:?}");
}

/// Web review 3: a type with the name of a framework type is read as that
/// type, so the module holds the name to it.
#[test]
fn a_name_the_framework_has_is_held_to_the_frameworks_type() {
    let module = quote! {
        mod sample {
            use super::Point;
            pub struct Cursor;
            pub struct State { pub at: Point, pub cursor: Cursor, pub to: crate::map::Color }
            impl State {
                pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {}
                pub fn view(&self) -> Node { rustnative_core::Node::label("x", "x") }
            }
        }
    };
    let rust = rustnative_webgen::client(quote!(), module).to_string().replace(' ', "");
    let held = |path: &str, name: &str| {
        rust.contains(&format!("framework_type::<{path},::rustnative_core::{name}>()"))
    };
    assert!(held("Point", "Point") && held("crate::map::Color", "Color"), "{rust}");
    assert!(held("Event", "Event") && held("Node", "Node"), "{rust}");
    assert_eq!(rust.matches("framework_type").count(), 4, "{rust}");
}

/// Web review 8: Rust is told the type the browser computes with, so a type
/// the translator got wrong is a compile error and no other number.
#[test]
fn a_float_literal_is_written_with_the_type_the_browser_computes_with() {
    let mut module: syn::ItemMod = syn::parse_quote! {
        mod sample {
            pub struct State { pub scale: f32 }
            impl State {
                pub fn update(&mut self, event: Event, fx: &mut Effects<()>) {
                    let early = 0.25;
                    self.scale = 0.5 * early;
                    let free = 0.75;
                    let text = format!("{}", 1.5 + self.scale);
                    let outside = super::Item { ratio: 2.5 };
                }
                pub fn view(&self) -> Node { Node::label("x", "x") }
            }
        }
    };
    rustnative_webgen::translate(&mut module).unwrap();
    let rust = quote!(#module).to_string();
    for written in ["0.25f32", "0.5f32", "0.75f64", "1.5f32", "2.5f64"] {
        assert!(rust.contains(written), "no `{written}` in {rust}");
    }
}

#[test]
fn a_float_constant_of_a_type_the_subset_cannot_see_is_refused() {
    let unseen = |items| module_refusals(items).concat();
    let refusal = "a float in a constant whose type the subset cannot see";
    assert!(
        unseen(quote!(
            const ITEM: super::Item = super::Item { ratio: 0.1 };
        ))
        .contains(refusal)
    );
    assert_eq!(
        unseen(quote!(
            const ITEM: super::Item = super::Item { ratio: 0.1_f32 };
        )),
        ""
    );
    assert_eq!(
        unseen(quote!(
            const HALF: f32 = 0.5;
        )),
        ""
    );
    assert!(
        unseen(quote!(
            fn f() -> f64 {
                consts::PI
            }
        ))
        .contains("`consts::PI`")
    );
}

/// Web review 14: the state type was any one that has a `view`, another at
/// each build, and the message type that of the last `update`.
#[test]
fn the_state_type_is_the_one_with_a_view_and_an_update() {
    let part = quote! {
        pub struct Row;
        impl Row { fn view(&self) -> Node { Node::label("x", "x") } }
        pub struct Title;
        impl Title { fn update(&mut self, text: &str, other: &Kept<Row>) {} }
    };
    let state = |items: proc_macro2::TokenStream| {
        let module = quote! {
            mod sample {
                pub struct State;
                impl State { pub fn view(&self) -> Node { Node::label("x", "x") } }
                impl State { pub fn update(&mut self, event: Event, fx: &mut Effects<Msg>) {} }
                #items
            }
        };
        let translated = rustnative_webgen::translate(&mut syn::parse2(module).unwrap());
        match translated {
            Ok(it) => format!("{} {}", it.state, quote::ToTokens::to_token_stream(&it.message)),
            Err(errors) => errors[0].to_string(),
        }
    };
    for _ in 0..16 {
        assert_eq!(state(part.clone()), "State Msg");
    }
    let two = state(quote! {
        #part
        impl Row { fn update(&mut self, event: Event, fx: &mut Effects<()>) {} }
    });
    assert!(two.contains("`State` and `Row` each have a `view` and an `update`"), "{two}");
}

/// Web review 17: `serde` on a variant's field was not looked at, and a
/// `#[cfg]` nowhere, so the browser had what the program had not.
#[test]
fn an_attribute_that_changes_the_program_is_refused_wherever_it_stands() {
    for (items, refusal) in [
        (
            quote!(
                pub enum Kind {
                    Full {
                        #[serde(rename = "kind")]
                        ty: i32,
                    },
                }
            ),
            "`#[serde(rename)]`",
        ),
        (
            quote!(
                pub enum Kind {
                    Full(#[serde(with = "other")] i32),
                }
            ),
            "`#[serde(with)]`",
        ),
        (
            quote!(
                pub enum Kind {
                    #[serde(rename = "x")]
                    Full,
                }
            ),
            "`#[serde(rename)]`",
        ),
        (
            quote!(
                pub struct Kind {
                    #[serde(skip)]
                    ty: i32,
                }
            ),
            "`#[serde(skip)]`",
        ),
        (
            quote!(
                #[cfg_attr(feature = "short", serde(rename_all = "lowercase"))]
                pub struct Kind;
            ),
            "`#[cfg_attr(.., serde)]`",
        ),
        (
            quote!(
                #[cfg_attr(test, derive(Default))]
                pub struct Kind;
            ),
            "`#[cfg_attr(.., derive)]`",
        ),
        (
            quote!(
                #[cfg(unix)]
                const LIMIT: i32 = 1;
            ),
            "`#[cfg(..)]`",
        ),
        (
            quote!(
                pub enum Kind {
                    #[cfg(test)]
                    Full,
                }
            ),
            "`#[cfg(..)]`",
        ),
        (
            quote!(
                fn f() {
                    #[cfg(debug_assertions)]
                    g();
                }
            ),
            "`#[cfg(..)]`",
        ),
        (
            quote!(
                fn f(x: i32) -> i32 {
                    match x {
                        #[cfg(unix)]
                        1 => 2,
                        _ => 3,
                    }
                }
            ),
            "`#[cfg(..)]`",
        ),
        (quote!(impl Serialize for Kind { fn serialize(&self) {} }), "`impl Serialize for Kind`"),
    ] {
        let errors = module_refusals(items).concat();
        assert!(errors.contains(refusal), "{refusal}: {errors}");
    }
    let same = module_refusals(quote! {
        #[cfg(test)]
        use std::fmt;
        #[cfg_attr(docsrs, doc = "Kept.")]
        #[serde(deny_unknown_fields)]
        pub struct Kind { #[serde(default)] ty: i32 }
    });
    assert!(same.is_empty(), "{same:?}");
}

/// Found beside web review 8: the label of a block was left out, so the
/// module did not load, and a value was given to the innermost loop.
#[test]
fn a_break_that_leaves_more_than_a_loop_is_refused() {
    refused(
        quote!('a: {
            if self.count > 1 {
                break 'a;
            }
            self.count = 2;
        }),
        "a block with a label",
    );
    refused(
        quote!(self.count = 'a: { if self.count > 1 { break 'a 3; } 2 };),
        "a block with a label",
    );
    refused(
        quote!(self.count = 'a: loop { let _x: i32 = loop { break 'a 3; }; };),
        "a `break` that gives an outer loop its value",
    );
}

/// Refuses each of `bodies` with a message that holds `what` and `instead`.
fn each_refused(bodies: Vec<proc_macro2::TokenStream>, what: &str, instead: &str) {
    for body in bodies {
        refused(body.clone(), what);
        let errors = refusals(body.clone());
        assert!(errors[0].contains(instead), "`{body}` does not say {instead}: {}", errors[0]);
        assert_eq!(errors.len(), 1, "`{body}`: {errors:#?}");
    }
}

fn accepted(bodies: Vec<proc_macro2::TokenStream>) {
    for body in bodies {
        assert_eq!(refusals(body.clone()), Vec::<String>::new(), "`{body}`");
    }
}

/// It took everything, whatever the range said.
#[test]
fn draining_a_part_of_a_vector_is_refused() {
    each_refused(
        vec![
            quote! { let _gone: Vec<i32> = self.items.drain(..2).collect(); },
            quote! { self.items.drain(1..); },
            quote! { self.items.drain(0..self.items.len()); },
        ],
        "`.drain()` of a part",
        "`drain(..)`",
    );
    accepted(vec![quote! { let _all: Vec<i32> = self.items.drain(..).collect(); }]);
}

/// A function or an array was searched for as a text.
#[test]
fn a_text_is_searched_for_a_text_or_a_character_only() {
    each_refused(
        vec![
            quote! { let _x = self.text.contains(|c: char| c.is_ascii_digit()); },
            quote! { let _x = self.text.contains(['a', 'b']); },
            quote! { let _x = self.text.contains(&['a', 'b']); },
            quote! { let digit = |c: char| c.is_ascii_digit(); let _x = self.text.contains(digit); },
            quote! { let marks = vec!['a']; let _x = self.text.contains(&marks); },
        ],
        "`.contains()`",
        ".chars().any(",
    );
    each_refused(
        vec![
            quote! { let _x = self.text.starts_with(|c: char| c.is_ascii_digit()); },
            quote! { let _x = self.text.starts_with(['a', 'b']); },
        ],
        "`.starts_with()`",
        ".chars().take(1).any(",
    );
    each_refused(
        vec![quote! { let _x = self.text.ends_with(char_of); }],
        "`char_of`",
        "not a variable",
    );
    each_refused(
        vec![quote! { let _x = self.text.ends_with(['a', 'b']); }],
        "`.ends_with()`",
        ".chars().last().is_some_and(",
    );
    each_refused(
        vec![
            quote! { let _x: Vec<&str> = self.text.split([',', ';']).collect(); },
            quote! { let _x: Vec<&str> = self.text.split(|c| c == ',').collect(); },
        ],
        "`.split()`",
        ".replace(';', \",\")",
    );
    each_refused(
        vec![quote! { self.text = self.text.replace([',', ';'], ""); }],
        "`.replace()`",
        "once for each",
    );
    accepted(vec![quote! {
        let word = "a".to_owned();
        let _x = self.text.contains('a') && self.text.starts_with("a") && self.text.ends_with(&word);
        let _y: Vec<&str> = self.text.split(',').collect();
        self.text = self.text.replace(' ', "");
    }]);
}

/// Every other collection was a vector: with what was there twice, and in
/// the order it came.
#[test]
fn collecting_into_anything_but_a_vector_or_a_string_is_refused() {
    let items = quote!(self.items.iter().copied());
    each_refused(
        vec![
            quote! { let _x = #items.collect::<HashSet<i32>>().len(); },
            quote! { let _x: std::collections::HashSet<_> = #items.collect(); },
            quote! { let _x: BTreeSet<i32> = #items.collect(); },
            quote! { let _x: BTreeMap<usize, i32> = self.items.iter().copied().enumerate().collect(); },
            quote! { let _x = #items.collect::<BinaryHeap<_>>(); },
            quote! { let _x = #items.collect::<LinkedList<_>>(); },
            quote! { let _x = #items.collect::<crate::Bag>(); },
        ],
        "collecting into a",
        "`Vec`",
    );
    each_refused(
        vec![quote! { let _x = #items.collect(); }],
        "a `collect()`",
        "collect::<Vec<_>>()",
    );
    accepted(vec![quote! {
        let _x: VecDeque<i32> = #items.collect();
        let _y = #items.collect::<Vec<_>>();
        let _z: String = self.text.chars().rev().collect();
        self.items = #items.collect();
    }]);
}

/// A label in a match arm was left out, and the module did not load.
#[test]
fn a_block_with_a_label_is_refused_as_a_match_arm_too() {
    each_refused(
        vec![
            quote! { match self.count { 0 => 'a: { if self.big > 1 { break 'a; } self.count = 2; } _ => {} } },
            quote! { let _x = match self.count { 0 => 'a: { if self.big > 1 { break 'a 3; } 2 } _ => 1 }; },
        ],
        "a block with a label",
        "a function that returns",
    );
}

/// The value stayed what it was, whatever it was to become.
#[test]
fn an_into_the_subset_cannot_make_is_refused() {
    each_refused(
        vec![
            quote! { let _x: Vec<u8> = self.text.clone().into(); },
            quote! { let _x: HashSet<i32> = [1, 2].into(); },
            quote! { let _x: crate::Name = self.text.clone().into(); },
            quote! { let _x: Vec<u8> = Into::into(self.text.clone()); },
        ],
        "`into` from ",
        "does not know",
    );
    each_refused(
        vec![
            quote! { let _x = self.count.into(); },
            quote! { let _x = crate::Name { text: "a".into() }; },
        ],
        "an `into`",
        "`u32::from(flag)`",
    );
    // Of what comes from outside nothing is known.
    for body in [
        quote! { let _x: u32 = o.flag.into(); },
        quote! { let _x = u32::from(o.flag); },
        quote! { let _x = u8::try_from(o.flag); },
        quote! { let _x = u8::try_from('a'); },
    ] {
        let errors = module_refusals(quote! {
            use crate::Outside;
            pub fn asked(o: &Outside) { #body }
        });
        assert_eq!(errors.len(), 1, "{body}: {errors:?}");
        assert!(errors[0].contains("outside the client subset"), "{body}: {errors:?}");
    }
}

/// A range of characters was counted as one of numbers: once, or as NaN.
#[test]
fn a_range_counts_integers_only() {
    each_refused(
        vec![
            quote! { for _c in 'a'..='e' { self.count += 1; } },
            quote! { let last = 'e'; for _c in 'a'..last { self.count += 1; } },
            quote! { for (_i, _c) in ('a'..='e').enumerate() { self.count += 1; } },
            quote! { let _x: Vec<char> = ('a'..='e').collect(); },
        ],
        "a range of `char`",
        "`\"abc\".chars()`",
    );
    accepted(vec![quote! {
        for _b in b'a'..=b'e' { self.count += 1; }
        for i in 0..self.items.len() { self.count += self.items[i]; }
        let _x: Vec<usize> = (1..self.items.len() + 1).rev().collect();
    }]);
}

/// The page computes a constant as it loads, and stopped there.
#[test]
fn a_constant_computed_beyond_what_the_browser_counts_is_refused() {
    for (item, expected) in [
        (quote! { pub const N: u64 = 1_000_000_000 * 86_400 * 365; }, "beyond ±(2^53 − 1)"),
        (quote! { pub const N: i64 = -1_000_000_000 * 86_400_000; }, "beyond ±(2^53 − 1)"),
        // On its way there.
        (
            quote! { pub const N: u64 = 1_000_000_000 * 1_000_000_000 / 1_000_000_000; },
            "beyond ±(2^53 − 1)",
        ),
        (
            quote! { pub const DAY: u64 = 86_400; pub const N: u64 = DAY * 1_000_000_000_000; },
            "beyond ±(2^53 − 1)",
        ),
        (
            quote! { pub const N: (u64, u8) = (1_000_000_000 * 1_000_000_000, 1); },
            "beyond ±(2^53 − 1)",
        ),
        (quote! { pub const N: u64 = 2_u64.pow(60); }, "beyond ±(2^53 − 1)"),
        (
            quote! { pub const N: usize = LIST[0] * 2; pub const LIST: [usize; 1] = [4]; },
            "write the number",
        ),
    ] {
        let errors = module_refusals(item.clone());
        assert_eq!(errors.len(), 1, "{item}: {errors:?}");
        assert!(errors[0].contains(expected), "{item}: {errors:?}");
    }
    let errors = module_refusals(quote! {
        pub const DAY: u64 = 60 * 60 * 24;
        pub const YEAR: u64 = DAY * 365 + (DAY / 4);
        pub const LAST: usize = 8 - 1;
        pub const LEAST: i64 = -(3 * 4) % 5;
        pub const TOP: u64 = u32::MAX as u64 * 2;
        pub const POWER: u64 = 2_u64.pow(53) - 1;
        pub const HALF: f64 = 1.0 / 2.0;
        pub const FEW: i32 = 60 * 60;
    });
    assert_eq!(errors.len(), 1, "2^53 itself is beyond: {errors:?}");
}

/// What the translator would pass over is refused: an argument it does not
/// read, a type it takes for another.
#[test]
fn nothing_is_passed_over_in_silence() {
    // `Ord::max` of two vectors was the greatest element of the first.
    refused(quote! { let _x = self.items.clone().max(vec![1]); }, "`.max()` on Vec<i32>");
    refused(quote! { let _x = vec![vec![1], vec![2]].join(&0); }, "`.join()` on Vec<Vec<i32>>");
    let errors = |body: proc_macro2::TokenStream| {
        module_refusals(quote! {
            use crate::Outside;
            pub fn asked(o: &Outside, mut texts: Vec<String>) { #body }
        })
    };
    // Its overflow, and its type, were an `f64`'s.
    let sum = errors(quote! { let _x = [1, 2].iter().map(|_| o.price).sum(); });
    assert!(sum[0].contains("`.sum()` of"), "{sum:?}");
    let typed = errors(quote! { let _x = [1, 2].iter().map(|_| o.price).sum::<u32>(); });
    assert_eq!(typed, Vec::<String>::new());
    // An `Option` of a text was a list of its characters.
    for body in [
        quote! { let _x: Vec<String> = texts.iter().flat_map(|_| o.title).collect(); },
        quote! { texts.extend(o.title); },
        quote! { for _x in texts.iter().chain(o.title) {} },
        quote! { for _x in texts.iter().zip(o.title) {} },
    ] {
        let errors = errors(body.clone());
        assert_eq!(errors.len(), 1, "{body}: {errors:?}");
        assert!(errors[0].contains("a list"), "{body}: {errors:?}");
    }
}

/// What a sort's function wrote was seen only where it was an assignment.
#[test]
fn a_sort_function_that_writes_in_any_way_is_refused() {
    each_refused(
        vec![
            quote! { let mut log = vec![0]; self.items.sort_by_key(|x| { log.push(*x); *x }); },
            quote! { let mut log = vec![0]; self.items.sort_by_key(|x| { log.retain(|_| false); *x }); },
            quote! { let mut had = Some(1); self.items.sort_by_key(|x| had.take().unwrap_or(*x)); },
            quote! { let mut had = 1; self.items.sort_by_key(|x| std::mem::take(&mut had) + *x); },
            quote! { let mut k = 0; let mut next = || { k += 1; k }; self.items.sort_by_key(|x| next() + *x); },
            quote! { self.items.sort_by_key(|x| { self.count += 1; *x }); },
            // The name is the closure's own in the inner block alone.
            quote! { let mut k = 0; self.items.sort_by_key(|x| { { let k = 1; let _j = k; } k += 1; *x }); },
            quote! { let mut k = 0; self.items.sort_by_key(|x| { if let Some(k) = Some(1) { let _j = k; } k += 1; *x }); },
            quote! { let mut k = 0; self.items.sort_by_key(|x| { let k = { k += 1; k }; k + *x }); },
            // By another name, and by one that cannot be followed.
            quote! { let mut k = 0; let f = |x: &i32| { k += 1; *x }; let g = f; self.items.sort_by_key(g); },
            quote! { let mut k = 0; let (f, _) = (|x: &i32| { k += 1; *x }, 1); self.items.sort_by_key(f); },
            quote! { let mut k = 0; let r = &mut k; self.items.sort_by_key(|x| { bump(r); *x }); },
            quote! { let mut k = 0; let r = &mut k; self.items.sort_by_key(|x| { let q = &mut *r; *q += 1; *x }); },
            quote! { let mut k = Some(1); let r = &mut k; self.items.sort_by_key(|x| { if let Some(q) = r { *q += 1; } *x }); },
            quote! { let mut k = vec![1]; let r = &mut k; self.items.sort_by_key(|x| { for q in r { *q += 1; } *x }); },
            // Each call is a line on the console.
            quote! { self.items.sort_by_key(|x| { println!("{x}"); *x }); },
            quote! { self.items.sort_by_key(|x| said(*x)); },
            quote! { self.items.sort_by_key(said_by); },
            // Another function under the name of a harmless one.
            quote! { let mut f: fn(&i32) -> i32 = twice_of; f = said_by; self.items.sort_by_key(f); },
            quote! { let g: fn(&i32) -> i32 = twice_of; let mut f = g; f = said_by; self.items.sort_by_key(|x| f(x)); },
            quote! { let mut f: fn(&i32) -> i32 = |x| *x; f = said_by; self.items.sort_by_key(f); },
            quote! { self.items.sort_by_key(|x| { let mut f: fn(&i32) -> i32 = twice_of; f = said_by; f(x) }); },
            // An assignment, where a format has a name.
            quote! { let mut k = 0; self.items.sort_by_key(|x| { let _u = vec![k = k + 1]; *x }); },
            // Inside a macro's arguments.
            quote! { let mut k = 0; self.items.sort_by_key(|x| format!("{}{x}", { k += 1; k })); },
            quote! { let mut k = 0; let r = &mut k; self.items.sort_by_key(|x| vec![bump(r), *x]); },
        ],
        "key function that may change something outside itself",
        "before or after sorting",
    );
    // A function that keeps what it counts beside itself: each call finds it as
    // the one before left it.
    for sort in [
        quote! { v.sort_by_key({ let mut n = 0; move |x: &i32| { n += 1; *x * n } }); },
        quote! { let f = { let mut n = 0; move |x: &i32| { n += 1; *x * n } }; v.sort_by_key(f); },
        quote! { v.sort_by_key(make()); },
        quote! { let f = make(); v.sort_by_key(f); },
        quote! { let mut f = make(); v.sort_by_key(|x| f(x)); },
        quote! { let f = make(); let g = f; v.sort_by_key(g); },
        quote! { let mut w = W { f: Box::new(|| 1) }; v.sort_by_key(|x| (w.f)() * *x); },
        quote! { let w = W { f: Box::new(|| 1) }; let mut f = w.f; v.sort_by_key(|x| f() * *x); },
        quote! { let mut all = vec![make()]; v.sort_by_key(|x| (all[0])(x)); },
        quote! { v.sort_by_key(if v.is_empty() { make() } else { make() }); },
    ] {
        let errors = module_refusals(quote! {
            struct W { f: Box<dyn FnMut() -> i32> }
            fn make() -> impl FnMut(&i32) -> i32 { let mut n = 0; move |x: &i32| { n += 1; *x * n } }
            pub fn sorted(v: &mut Vec<i32>) { #sort }
        });
        assert!(
            errors.iter().any(|it| it.contains("that may change something outside itself")),
            "{sort}: {errors:?}"
        );
    }
    // Not seen to count, and not looked for: one that is computed or kept in a
    // value could hold a counter.
    for sort in [
        quote! { v.sort_by_key(give(2)); },
        quote! { let f = give(2); v.sort_by_key(|x| f(x)); },
        quote! { let (f, _) = (|x: &i32| 0 - *x, 1); v.sort_by_key(f); },
        quote! { for f in [|x: &i32| *x, |x: &i32| 0 - *x] { v.sort_by_key(f); } },
        quote! { v.sort_by_key({ |x: &i32| 0 - *x }); },
    ] {
        let errors = module_refusals(quote! {
            fn give(by: i32) -> impl Fn(&i32) -> i32 { move |x: &i32| *x * by }
            pub fn sorted(v: &mut Vec<i32>) { #sort }
        });
        assert!(
            errors.len() == 1 && errors[0].contains("write the closure there"),
            "{sort}: {errors:?}"
        );
    }
    // Who hands a function in may count in it, or print, whatever its type.
    for f in [
        quote! { mut f: impl FnMut(&i32) -> i32 },
        quote! { f: impl Fn(&i32) -> i32 },
        quote! { f: &dyn Fn(&i32) -> i32 },
        quote! { f: Box<dyn Fn(&i32) -> i32> },
        quote! { f: fn(&i32) -> i32 },
    ] {
        for sort in [quote! { sort_by_key(|x| f(x)) }, quote! { sort_unstable_by_key(f) }] {
            let errors =
                module_refusals(quote! { pub fn sorted(#f, v: &mut Vec<i32>) { v.#sort; } });
            assert_eq!(errors.len(), 1, "{f}, {sort}: {errors:?}");
            assert!(errors[0].contains("(`f`)"), "{errors:?}");
        }
    }
    // A function of the module that is not harmless, though its caller is.
    for (sort, name) in [
        (quote! { sort_by_key(|x| twice_said(*x)) }, "twice_said"),
        (quote! { sort_by_key(|x| Kept::said(*x)) }, "Kept::said"),
        (quote! { sort_by_key(|x| kept.shown() + *x) }, "shown"),
        (quote! { sort_by_key(|x| kept.count() + *x) }, "kept"),
        (quote! { sort_by_key(|x| apply(&|y| y + 1, *x)) }, "apply"),
    ] {
        let errors = module_refusals(quote! {
            pub struct Kept { n: i32 }
            impl Kept {
                fn said(x: i32) -> i32 { println!("{x}"); x }
                fn shown(&self) -> i32 { Self::said(self.n) }
                fn count(&mut self) -> i32 { self.n += 1; self.n }
            }
            fn said(x: i32) -> i32 { println!("{x}"); x }
            fn twice_said(x: i32) -> i32 { said(said(x)) }
            fn apply(f: &dyn Fn(i32) -> i32, x: i32) -> i32 { f(x) }
            pub fn sorted(kept: &mut Kept, v: &mut Vec<i32>) { v.#sort; }
        });
        let what = format!("something outside itself (`{name}`)");
        assert!(errors.iter().any(|it| it.contains(&what)), "{sort}: {errors:?}");
    }
    for sort in [quote! { sort_by }, quote! { sort_unstable_by }] {
        each_refused(
            vec![
                quote! { let mut k = 0; let r = &mut k; self.items.#sort(|a, b| { bump(r); a.cmp(b) }); },
                quote! { let mut k = 0; let f = |a: &i32, b: &i32| { k += 1; a.cmp(b) }; let g = f; self.items.#sort(g); },
            ],
            "comparator that may change something outside itself",
            "before or after sorting",
        );
    }
    // A method that nobody has looked at for this.
    refused(
        quote! { let n = Node::label("a", "b"); self.items.sort_by_key(|x| { let _n = n.clone().disabled(true); *x }); },
        "something outside itself (`disabled`)",
    );
    // What the subset does not have is refused as that.
    refused(
        quote! { self.items.sort_by(|a, b| a.cmp(b).then(b.cmp(a))); },
        "`.then()` on data from outside the module",
    );
    accepted(vec![
        // As the migration notes say to choose between two.
        quote! { let down = true; self.items.sort_by_key(|x| match down { true => 0 - *x, false => *x }); },
    ]);
    // Whatever else calls a function as often as it likes is not in the subset.
    each_refused(
        vec![
            quote! { let _m = self.items.iter().min_by(|a, b| a.cmp(b)); },
            quote! { let _m = self.items.iter().max_by(|a, b| a.cmp(b)); },
            quote! { let _m = self.items.binary_search_by(|x| x.cmp(&1)); },
            quote! { let _m = self.items.binary_search_by_key(&1, |x| *x); },
            quote! { let _m = self.items.partition_point(|x| *x < 1); },
            quote! { let _m = self.items.is_sorted_by_key(|x| *x); },
            quote! { self.items.dedup_by_key(|x| *x); },
            quote! { self.items.dedup_by(|a, b| a == b); },
            quote! { self.items.select_nth_unstable_by_key(0, |x| *x); },
        ],
        "is outside the client subset",
        "",
    );
    accepted(vec![
        quote! { self.items.sort_by_key(|x| { let mut own = vec![*x]; own.push(1); own.len() }); },
        quote! { let last = self.items.len(); self.items.sort_by_key(|x| (*x == 3, last)); },
        quote! { let far = |x: i32| x * 2; self.items.sort_by_key(|x| far(*x)); },
        quote! { let far = |x: i32| x * 2; let g = far; self.items.sort_by_key(|x| g(*x)); },
        // Its own, under the name of one outside.
        quote! { let k = 5; self.items.sort_by_key(|x| { let mut k = *x; k += 1; k }); self.count = k; },
        quote! { self.items.sort_by_key(|x| { let mut n = 0; let mut f = || { n += 1; n }; f() + *x }); },
        // Through a `&mut`, and only read.
        quote! { let mut k = 2; let r = &mut k; self.items.sort_by_key(|x| *x % *r); },
        quote! { let mut k = vec![2]; let r = &mut k; self.items.sort_by_key(|x| (r.contains(x), r.len(), r[0])); },
        quote! { let mut k = vec![2]; let r = &mut k; self.items.sort_by_key(|x| total(r) + total(&*r) + *x); },
        quote! { let mut k = 2; let r = &mut k; self.items.sort_by_key(|x| format!("{}{x}", r)); },
        quote! { self.items.sort_by_key(|x| (self.count, twice(*x))); },
        quote! { self.items.sort_by_key(twice_of); },
        quote! { let f = twice_of; self.items.sort_by_key(f); },
        quote! { self.items.sort_by_key(|x| self.count.max(*x).pow(2)); },
        quote! { let own = self.items.clone(); self.items.sort_by_key(|x| own.iter().filter(|y| *y == x).count()); },
        quote! { self.items.sort_by_key(|x| own_text(*x).len()); },
        quote! { self.items.sort_by_key(|x| { let mut n = *x; bump(&mut n); let f = |y: i32| y * 2; f(n) }); },
        quote! { self.items.sort_by_key(|x| matches!(Some(*x), Some(n) if n > 1)); },
        quote! { self.items.sort_by_key(|x| Some(*x).map(twice).unwrap_or(i32::MAX)); },
        // The key is asked once for each, in order.
        quote! { let mut k = 0; self.items.sort_by_cached_key(|x| { k += 1; *x }); },
        quote! { let mut k = 0; self.items.retain(|x| { k += 1; *x > k }); },
    ]);
}

/// By a method that hides a built-in one, and by a `Default` nobody calls by
/// its name.
#[test]
fn a_sort_function_is_held_to_what_the_module_writes_itself() {
    // The name of a built-in method, which calls the function it is given or
    // writes, is one of the module's too.
    for sort in [
        quote! { |x| Some(*x).map(p).unwrap_or(0) },
        quote! { |x| vec![*x].into_iter().map(p).sum::<i32>() },
        quote! { |x| vec![*x].into_iter().filter(|y| *y > 1).fold(0, |a, y| p(a + y)) },
        quote! { |x| { let own = vec![*x]; own.iter().zip(all.iter_mut()).map(|(y, _)| *y).sum::<i32>() } },
        quote! { |x| all.iter().position(|y| p(*y) == *x) },
        quote! { |x| { let mut own = vec![*x]; own.extend(r); own.len() } },
    ] {
        let errors = module_refusals(quote! {
            pub struct Q { a: i32 }
            impl Q {
                fn map(&self, x: i32) -> i32 { x }
                fn fold(&self, x: i32) -> i32 { x }
                fn position(&self, x: i32) -> i32 { x }
                fn zip(&self, x: &Vec<i32>) -> i32 { x[0] }
                fn extend(&self, x: &Vec<i32>) -> i32 { x[0] }
            }
            pub fn sorted(p: fn(i32) -> i32, all: &mut Vec<i32>, r: &mut Vec<i32>, v: &mut Vec<i32>) {
                v.sort_by_key(#sort);
            }
        });
        assert!(
            errors.iter().any(|it| it.contains("that may change something outside itself")),
            "{sort}: {errors:?}"
        );
    }
    // Known to be the module's: the built-in one is not meant.
    let errors = module_refusals(quote! {
        pub struct Q { a: i32 }
        impl Q {
            fn map(&self, x: i32) -> i32 { x + self.position(x) }
            fn position(&self, x: i32) -> i32 { x + self.a }
        }
        pub fn sorted(q: &mut Q, v: &mut Vec<i32>) { v.sort_by_key(|x| q.map(*x) + q.position(*x)); }
    });
    assert!(errors.is_empty(), "{errors:?}");
    // `Default` is the one standard trait a module may write by hand.
    for (says, is_refused) in [(quote! { println!("x"); }, true), (quote! {}, false)] {
        for sort in [
            quote! { |x| { let o: Option<Q> = None; o.unwrap_or_default().a + *x } },
            quote! { |x| { let o: Result<Q, i32> = Err(1); o.unwrap_or_default().a + *x } },
            quote! { |x| { let mut q = Q { a: *x }; std::mem::take(&mut q).a } },
            quote! { |x| P::default().b + *x },
            quote! { |x| Q::default().a + *x },
            quote! { |x| given(*x) },
        ] {
            let errors = module_refusals(quote! {
                pub struct Q { a: i32 }
                impl Default for Q { fn default() -> Self { #says Self { a: 1 } } }
                #[derive(Default)]
                pub struct P { q: Q, b: i32 }
                fn given(x: i32) -> i32 { let o: Option<Q> = None; o.unwrap_or_default().a + x }
                pub fn sorted(v: &mut Vec<i32>) { v.sort_by_key(#sort); }
            });
            assert_eq!(!errors.is_empty(), is_refused, "{sort}: {errors:?}");
        }
    }
}

/// Each of these ran, and gave another value than Rust's.
#[test]
fn a_value_whose_type_is_not_seen_or_not_known_is_refused() {
    each_refused(
        vec![
            quote! { let _x = vec![Some(1), None].into_iter().sum::<Option<i32>>(); },
            quote! { let _x: Option<i32> = vec![Some(1), None].into_iter().product(); },
        ],
        "of an `Option<i32>`",
        ".flatten()",
    );
    each_refused(
        vec![quote! { let _x = Default::default(); }],
        "a `Default::default()`",
        "`let count: i32 = Default::default();`",
    );
    accepted(vec![quote! {
        let x: i32 = Default::default();
        self.items.push(Default::default());
        self.count = Default::default();
        self.count += x;
    }]);
    // How wide it is, and how exact, only Rust's own `Display` of it tells.
    for body in [
        quote! { let _x = format!("{:>8}", o.name); },
        quote! { let _x = format!("{:.2}", o.price); },
    ] {
        let errors = module_refusals(quote! {
            use crate::Outside;
            pub fn asked(o: &Outside) { #body }
        });
        assert_eq!(errors.len(), 1, "{body}: {errors:?}");
        assert!(errors[0].contains("a width, a fill, a sign or a precision"), "{errors:?}");
    }
}

/// The browser does not load a file with such a loop.
#[test]
fn a_label_again_inside_its_own_loop_is_refused() {
    each_refused(
        vec![
            quote! { 'a: for _i in 0..3 { 'a: for _j in 0..3 { break 'a; } } },
            quote! { 'a: loop { while self.count > 1 { 'a: while self.count > 2 { break 'a; } } break 'a; } },
        ],
        "the label `'a`",
        "another name",
    );
    accepted(vec![quote! {
        'a: for _i in 0..3 { 'b: for _j in 0..3 { continue 'a; } }
        'a: for _i in 0..3 { continue 'a; }
    }]);
}

/// The page never read the style of `Normal`.
#[test]
fn a_state_style_of_the_normal_state_is_refused() {
    let view = |state: proc_macro2::TokenStream| {
        module_refusals(quote! {
            use rustnative_core::{Color, ControlState, Node, VisualStyle};
            pub fn styled(on: bool) -> Node {
                let state = if on { ControlState::Hovered } else { ControlState::Normal };
                let style = VisualStyle::new().background(Color::rgb(1, 2, 3));
                Node::label("a", "a").with_state_style(#state, style)
            }
        })
    };
    for state in [quote!(ControlState::Normal), quote!((ControlState::Normal)), quote!(state)] {
        let errors = view(state.clone());
        assert_eq!(errors.len(), 1, "{state}: {errors:?}");
        assert!(errors[0].contains("`.with_style(..)`"), "{state}: {errors:?}");
    }
    assert_eq!(view(quote!(ControlState::Hovered)), Vec::<String>::new());
}

/// An `f32` was written as an `f64`: `0.10000000149011612`.
#[test]
fn a_text_of_a_value_whose_type_is_not_known_yet_is_refused() {
    each_refused(
        vec![
            quote! {
                let mut last = None;
                for _i in 0..2 {
                    if let Some(x) = last { self.text = format!("{x}"); }
                    last = Some(0.1_f32);
                }
            },
            quote! {
                let mut all = vec![];
                for x in &all { self.text = x.to_string(); }
                all.push(0.1_f32);
            },
            quote! { let mut all = Vec::new(); let r = &mut all; r.push(0.1_f32); self.text = format!("{:>4}", all[0]); },
            quote! { let show = |x| format!("{x}"); self.text = show(0.1_f32); },
        ],
        "the text of a value whose type the translator does not see",
        "`let mut last: Option<f32> = None;`",
    );
    each_refused(
        vec![
            quote! { let mut all = vec![]; let r = &mut all; r.push(0.1_f32); let _x = match all[0] { 0.1 => 1, _ => 2 }; },
            quote! { let mut all = vec![]; let r = &mut all; r.push(0.1_f32); let _x = matches!(all[0], 0.1..=0.5); },
        ],
        "a float in a pattern",
        "`let mut last: Option<f32> = None;`",
    );
    accepted(vec![quote! {
        let mut last: Option<f32> = None;
        for _i in 0..2 {
            if let Some(x) = last { self.text = format!("{x}"); }
            last = Some(0.1_f32);
        }
        let show = |x: f32| match x { 0.1 => 0.1.to_string(), x => x.to_string() };
        self.text = show(0.1);
    }]);
    // What comes from outside is written as it is, also out of an `Option`.
    let errors = module_refusals(quote! {
        use crate::Outside;
        pub fn told(o: &Outside) -> String {
            let (a, b) = &o.pair;
            if let Some(title) = &o.title { format!("{title} {a} {b}") } else { o.name.to_string() }
        }
    });
    assert_eq!(errors, Vec::<String>::new());
}

/// The way a message shows is one the subset has.
#[test]
fn what_a_refusal_says_to_write_is_accepted() {
    accepted(vec![quote! {
        let text = self.text.clone();
        let flag = text.is_empty();
        let _any = text.chars().any(|c| c.is_ascii_digit());
        let _first = text.chars().take(1).any(|c| c.is_ascii_digit());
        let _last = text.chars().last().is_some_and(|c| c.is_ascii_digit());
        let _parts: Vec<String> = text.replace(';', ",").split(',').map(|part| part.to_string()).collect();
        for _c in "abc".chars() { self.count += 1; }
        let values = vec![Some(1), None];
        for value in values.iter().flatten() { self.count += value; }
        let mut once = self.items.iter().copied().collect::<Vec<_>>();
        once.sort();
        once.dedup();
        let _sum = once.iter().copied().sum::<i32>();
        let _all: Vec<i32> = once.drain(..).collect();
        let _count: i32 = Default::default();
        let _one = u32::from(flag);
        let _name: String = "a".into();
    }]);
}

/// By ways that only the look into a sort's function tells apart: what it calls
/// and hands on, and under whose name.
#[test]
fn a_sort_function_is_refused_for_what_it_writes_and_for_nothing_else() {
    let sorted = |sort: &proc_macro2::TokenStream| {
        module_refusals(quote! {
            pub struct Kept { n: i32 }
            impl Kept {
                fn twice(x: i32) -> i32 { x * 2 }
                fn count(&mut self) -> i32 { self.n += 1; self.n }
                fn most(&self, of: &Vec<i32>) -> i32 { of[0] + self.n }
            }
            fn twice(x: i32) -> i32 { x * 2 }
            fn twice_of(x: &i32) -> i32 { *x * 2 }
            fn total(of: &Vec<i32>) -> i32 { of.iter().sum() }
            pub fn sorted(
                kept: &mut Kept, r: &mut Vec<i32>, o: &mut Option<i32>,
                p: fn(i32) -> i32, p0: fn() -> i32, v: &mut Vec<i32>,
            ) {
                v.sort_by_key(#sort);
            }
        })
    };
    for (sort, name) in [
        (quote! { |x| { (&mut *r).push(*x); *x } }, "r"),
        (quote! { |x| { r.insert(0, *x); *x } }, "r"),
        (quote! { |x| o.replace(*x).unwrap_or(0) }, "o"),
        (quote! { |x| { while r.len() < 3 { r.push(1); } *x } }, "r"),
        (quote! { |x| if let None = r.pop() { 0 } else { *x } }, "r"),
        (quote! { |x| match *x { 1 => { r.push(1); 1 } _ => 0 } }, "r"),
        // The closure's own function, not the module's of that name.
        (quote! { |x| { let total = |of: &mut Vec<i32>| of.push(1); total(r); *x } }, "r"),
        (quote! { |x| Kept::count(kept) + *x }, "kept"),
        // Who hands a function in may count in it.
        (quote! { |x| Some(*x).map_or_else(p0, |y| y) }, "p0"),
        (quote! { |x| { let f = p; f(*x) } }, "f"),
    ] {
        let errors = sorted(&sort);
        let what = format!("something outside itself (`{name}`)");
        assert!(errors.iter().any(|it| it.contains(&what)), "{sort}: {errors:?}");
    }
    for sort in [
        quote! { |x| { let mut own = vec![*x]; own[0] += 1; own[0] } },
        quote! { |x| { let mut own = *x; own = own + 1; own } },
        quote! { |x| { let own = &mut (*x, 1); own.0 += 1; own.0 } },
        quote! { |x| { let own = &mut [*x, 1]; own[0] += 1; own[0] } },
        quote! { |x| { let f = twice; let g = Kept::twice; f(*x) + g(*x) } },
        quote! { &twice_of },
        quote! { |x| i64::from(*x) },
        quote! { |x| { let own = Kept { n: *x }; own.most(r) } },
        quote! { |x| format!("{a}{x}", a = 9) },
        quote! { |x| { let y = *x; format!("{}", y == 1) } },
    ] {
        let errors = sorted(&sort);
        assert!(errors.is_empty(), "{sort}: {errors:?}");
    }
    // In a method, a variable is not taken for a `Self`, whose `push` reads.
    let errors = module_refusals(quote! {
        pub struct Kept { n: i32 }
        impl Kept {
            fn push(&self, x: i32) -> i32 { x + self.n }
            pub fn sorted(&self, r: &mut Vec<i32>, v: &mut Vec<i32>) {
                v.sort_by_key(|x| { r.push(*x); *x });
            }
        }
    });
    assert!(errors.iter().any(|it| it.contains("something outside itself (`r`)")), "{errors:?}");
}

/// A copy of a closure that counts is another function, which takes some more
/// JavaScript: a module that has none is written without it.
#[test]
fn only_a_module_whose_closures_count_pays_for_their_copies() {
    let copies = |body: proc_macro2::TokenStream| {
        let mut module: syn::ItemMod = syn::parse2(quote! {
            mod sample {
                use rustnative_core::{Event, Node};
                use rustnative_web::Effects;
                #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
                pub struct State { pub count: i32 }
                impl State {
                    pub fn update(&mut self, _event: Event, _fx: &mut Effects<()>) { #body }
                    pub fn view(&self) -> Node { Node::label("x", "x") }
                }
            }
        })
        .unwrap();
        rustnative_webgen::translate(&mut module).unwrap().js.contains("$copy")
    };
    for counts in [
        quote! { let mut n = 0; let mut f = move || { n += 1; n }; f(); },
        quote! { let mut v = vec![1]; let mut f = move || v.push(1); f(); },
        quote! { let mut n = 0; let _all = vec![move || { n += 1; n }]; },
        quote! { let mut n = 0; assert!((move || { n += 1; n })() == 1); },
        quote! { let mut n = 0; let f = move || { let mut g = || n += 1; g(); n }; let _g = f; },
        quote! { let v = vec![1]; let f = move || { let mut w = v; w.push(1); w.len() }; f(); },
        quote! { let v = vec![1]; let f = move || { println!("{}", { let mut w = v; w.push(1); w.len() }); }; f(); },
    ] {
        assert!(copies(counts.clone()), "{counts}");
    }
    for none in [
        quote! { let mut n = 0; let mut f = || { n += 1; n }; f(); },
        quote! { let n = self.count; let f = move |x: i32| x + n; self.count = f(1); },
        quote! { let f = move |x: i32| { let mut n = x; n += 1; n }; self.count = f(1); },
        quote! { let n = self.count; let f = move || -n; self.count = f(); },
        quote! { let v = vec![1]; let f = move || v.iter().map(|x| x + 1).sum::<i32>(); self.count = f(); },
        quote! { let v = vec![1]; let f = || { let mut w = v; w.push(1); w.len() }; f(); },
        quote! { let n = 1; let f = move |x: i32| if x > n { Some(x) } else { None }; self.count = f(2).unwrap_or(0); },
    ] {
        assert!(!copies(none.clone()), "{none}");
    }
}

/// The clone of a closure without `move` that gives away what it took would
/// share that in the browser, also where a value holds the closure.
#[test]
fn a_closure_that_gives_away_is_cloned_in_no_value_that_holds_it() {
    let cloned = |body: proc_macro2::TokenStream| {
        module_refusals(quote! {
            pub fn run(v: Vec<i32>, u: Vec<i32>) {
                let f = || { let mut w = v; w.push(1); w.len() };
                #body
            }
        })
    };
    for held in [
        quote! { let _g = (f, 1).clone(); },
        quote! { let held: Result<_, i32> = Ok(f); let _g = held.clone(); },
        // Another that gives away takes nothing back.
        quote! { let g = || { let mut w = u; w.push(1); w.len() }; let _h = f.clone(); g(); },
    ] {
        let errors = cloned(held.clone());
        assert!(errors.iter().any(|it| it.contains("of a function")), "{held}: {errors:?}");
    }
    let errors = cloned(quote! { let _all = u.clone(); f(); });
    assert!(errors.is_empty(), "no closure is cloned: {errors:?}");
}

#[test]
fn what_a_type_does_not_derive_is_refused_in_a_result_too() {
    let errors = module_refusals(quote! {
        pub struct Kept { n: i32 }
        pub fn run(ok: Result<Kept, i32>, err: Result<i32, Kept>) {
            let _a = ok.clone();
            let _b = err.clone();
        }
    });
    let told = errors.iter().filter(|it| it.contains("`Kept` does not derive `Clone`"));
    assert_eq!(told.count(), 2, "{errors:?}");
}

/// `K::default()` is the type's own function only if there is no other.
#[test]
fn an_enum_has_a_default_of_its_own_or_a_derived_one() {
    let beside = |items: proc_macro2::TokenStream| {
        let errors = module_refusals(quote! {
            #items
            impl Kind { pub fn default() -> Kind { Kind::Other } }
            pub fn run() -> Kind { Kind::default() }
        });
        assert!(
            errors.iter().all(|it| it.contains("beside the `Default` of `Kind`")),
            "{errors:?}"
        );
        !errors.is_empty()
    };
    assert!(beside(quote! { #[derive(Default)] pub enum Kind { #[default] First, Other } }));
    assert!(!beside(quote! { pub enum Kind { First, Other } }));
    assert!(!beside(quote! {
        #[derive(Default)] pub enum Another { #[default] Only }
        pub enum Kind { First, Other }
    }));
}

#[test]
fn a_macro_that_is_only_declared_is_not_refused() {
    let errors = module_refusals(quote! { macro_rules! nothing { () => {} } });
    assert!(errors.is_empty(), "{errors:?}");
}

/// The translator knows a `Copy` by its name alone; of every other type rustc
/// is asked, as the browser would share what Rust copies.
#[test]
fn rustc_is_asked_whether_a_type_is_copy_where_it_does_not_say_so() {
    let module = quote! {
        mod sample {
            use std::marker::Copy as K;
            #[derive(Clone, K)] pub struct Spot { pub x: i32 }
            #[derive(Clone, K)] pub enum Way { Up, Down }
            #[derive(Clone, Copy)] pub struct Near { pub x: i32 }
            #[derive(Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
            pub struct State { pub count: i32 }
            impl State {
                pub fn update(&mut self, _event: rustnative_core::Event, _fx: &mut rustnative_web::Effects<()>) {}
                pub fn view(&self) -> rustnative_core::Node { rustnative_core::Node::label("x", "x") }
            }
        }
    };
    let rust = rustnative_webgen::client(quote!(), module).to_string().replace(' ', "");
    for (name, asked) in [("Spot", true), ("Way", true), ("State", true), ("Near", false)] {
        assert_eq!(rust.contains(&format!("Is::<{name}>::MOVED")), asked, "{name}: {rust}");
    }
}
