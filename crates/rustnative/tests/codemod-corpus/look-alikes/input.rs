use rustnative_core::EdgeInsets;
use rustnative_core::EdgeInsets as Insets;

/// The application's own type of the same name.
mod geo {
    pub struct EdgeInsets {
        pub left: i32,
        pub right: i32,
    }

    pub fn wide() -> EdgeInsets {
        EdgeInsets { left: 9, right: 9 }
    }
}

fn own() -> geo::EdgeInsets {
    geo::EdgeInsets { left: 1, right: 2 }
}

fn framework() -> Insets {
    Insets { top: 0, left: 1, bottom: 0, right: 2 }
}

fn plain() -> EdgeInsets {
    EdgeInsets { top: 0, left: 1, bottom: 0, right: 2 }
}

fn both() -> i32 {
    let geo::EdgeInsets { left, right } = geo::wide();
    left + right
}

/// Another one, of a function's own.
fn local() -> i32 {
    struct EdgeInsets {
        left: i32,
    }
    let own = EdgeInsets { left: 3 };
    let EdgeInsets { left } = own;
    left
}

mod nested {
    use super::*;

    struct EdgeInsets {
        right: i32,
    }

    pub fn own() -> i32 {
        let EdgeInsets { right } = EdgeInsets { right: 4 };
        right
    }
}
