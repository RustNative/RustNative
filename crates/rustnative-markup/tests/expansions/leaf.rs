fn expansion() -> ::rustnative_core::Node {
    match (title, SizeMode::Fixed(80)) {
        (__value0, __value1) => {
            let __layout = <::rustnative_core::LayoutStyle as ::core::default::Default>::default()
                .width(__value1);
            let __node = ::rustnative_core::Node::label_with_layout(
                "title",
                __value0,
                __layout,
            );
            let __node = __node.with_opacity(0.5);
            let __node = __node.disabled(true);
            __node
        }
    }
}
