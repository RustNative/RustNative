use rustnative_core::EdgeInsets;

/// Every macro that takes expressions.
fn each(left: i32) -> Vec<EdgeInsets> {
    assert_eq!(EdgeInsets::all(1).left, EdgeInsets { left: 1, ..EdgeInsets::all(1) }.right);
    println!("{}", EdgeInsets::all(1).right);
    vec![
        EdgeInsets { top: 0, left, bottom: 0, right: 2 }, // the first
        EdgeInsets { left: vec![EdgeInsets::all(3).left][0], ..EdgeInsets::all(0) },
    ]
}

fn repeated() -> Vec<EdgeInsets> {
    vec![EdgeInsets { top: 0, left: 1, bottom: 0, right: 2 }; 2]
}
