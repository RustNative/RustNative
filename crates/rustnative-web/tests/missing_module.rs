//! What a subtree whose module nobody gave leaves in the error log (one test:
//! the log is the process's).
#![allow(clippy::unwrap_used, reason = "tests")]

use std::sync::{Mutex, PoisonError};

use rustnative_core::{Component, ComponentContext, Event, Node};
use rustnative_web::Head;
use rustnative_web::export::Site;
use rustnative_web::page::Page;
use rustnative_web::wasm::{WasmProps, WasmSubtree};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn write(line: &str) {
    LINES.lock().unwrap_or_else(PoisonError::into_inner).push(line.to_owned());
}

#[derive(Default)]
struct Drawing;

impl Component for Drawing {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn update(&mut self, _: Event) {}
    fn view(&self) -> Node {
        Node::label("drawing", "a drawing")
    }
}

struct Home;

impl Component for Home {
    type Props = ();
    type Message = ();
    fn new((): ()) -> Self {
        Self
    }
    fn props(&self) -> &() {
        &()
    }
    fn set_props(&mut self, (): ()) {}
    fn update(&mut self, _: Event) {}
    fn view(&self) -> Node {
        Node::column("page", [])
    }
    fn render(&mut self, context: &mut ComponentContext<'_, ()>) -> Node {
        let props = WasmProps::new("drawings", "drawing", ());
        context.child_with_props::<WasmSubtree<Drawing>, _>("drawing", props, WasmSubtree::new)
    }
}

/// The modules an export of `site` writes, and what the log says of it.
fn exported(name: &str, site: &Site) -> (Vec<String>, Vec<String>) {
    let folder = std::env::temp_dir().join(format!("rn-module-{name}-{}", std::process::id()));
    site.export(&folder).unwrap();
    let files = std::fs::read_dir(folder.join("_rn/w")).map_or_else(
        |_| Vec::new(),
        |files| files.map(|file| file.unwrap().file_name().into_string().unwrap()).collect(),
    );
    std::fs::remove_dir_all(folder).unwrap();
    (files, std::mem::take(&mut *LINES.lock().unwrap_or_else(PoisonError::into_inner)))
}

// The review of web-hosts-worker: the page asked for a module that was not
// there, and nobody was told.
#[test]
fn a_subtree_whose_module_nobody_gave_is_told_to_the_developer() {
    rustnative_core::log::set_error_log(write);
    let site = || {
        Site::new().page("/", || {
            Page::new::<Home>(Head::new("Drawings", "A page with a subtree, for its test."), ())
        })
    };
    let (files, lines) = exported("given", &site().wasm_module("drawings", b"module".to_vec()));
    assert_eq!((files.len(), lines), (1, vec![]), "{files:?}");

    let (files, lines) = exported("missing", &site());
    assert_eq!(files, [""; 0]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("\"drawings\"") && lines[0].contains("wasm_module"), "{lines:?}");
}
