// Nodes that a render takes away, replaces or moves (`state.nodes`, by key),
// and what the component hears of the focus and of what is composed.
export default (rn) => {
  const editor = (key) => rn.withAccessibility(rn.column(key, [rn.label("text", "")]), Object.assign(rn.a11y("TextInput", true), { name: key }));
  const kinds = {
    button: (key) => rn.button(key, "B"), input: (key) => rn.textInput(key, ""), label: (key) => rn.label(key, "L"), editor,
    // One that takes no text now.
    still: (key) => rn.disabled(editor(key), true),
    // With the editor `e` somewhere below it.
    group: (key) => rn.column(key, [rn.column("inner", [rn.label("above", "L"), editor("e")])]),
  };
  return {
    name: "removed", shape: "a", init: null, message: (state, change) => { change(state); },
    update(state, event) {
      if (event.type.startsWith("Focus")) state.heard.push(`${event.type} ${event.target}`);
      if (event.type === "Composition") state.heard.push(Object.keys(event.composition)[0] === "0" ? event.composition : Object.keys(event.composition)[0]);
    },
    view: (state) => rn.column(state.root, state.nodes.map(([key, kind]) => kinds[kind](key))),
  };
};
