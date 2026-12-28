// An editor that draws its own text, and says that it is a secret if `state.masked`. It shows a
// mark for each letter, and what it was typed is in the island's state alone.
export default (rn) => ({
  name: "secret", shape: "a", init: null, message: (state, change) => { change(state); },
  update(state, event) { if (event.type === "TextInput" && event.target === "e") state.anything += event.text; },
  view: (state) => rn.column("root", [rn.masked(rn.withAccessibility(
    rn.column("e", [rn.label("t", "•".repeat(state.anything.length))]),
    Object.assign(rn.a11y("TextInput", true), { name: "Recovery code", value: { text: state.anything } }),
  ), state.masked)]),
});
