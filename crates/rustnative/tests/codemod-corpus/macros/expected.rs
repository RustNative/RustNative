use rustnative_core::EdgeInsets;

/// Every macro that takes expressions.
fn each(left: i32) -> Vec<EdgeInsets> {
    assert_eq!(EdgeInsets::all(1).start, EdgeInsets { start: 1, ..EdgeInsets::all(1) }.end);
    println!("{}", EdgeInsets::all(1).end);
    vec![
        EdgeInsets { top: 0, start: left, bottom: 0, end: 2 }, // the first
        EdgeInsets { start: vec![EdgeInsets::all(3).start][0], ..EdgeInsets::all(0) },
    ]
}

fn repeated() -> Vec<EdgeInsets> {
    vec![EdgeInsets { top: 0, start: 1, bottom: 0, end: 2 }; 2]
}
