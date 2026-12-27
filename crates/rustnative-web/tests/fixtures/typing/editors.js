// Two editors that draw their own text, an ordinary field and a button. Each shows what it is
// typed, then what is composed in it.
export default (rn) => {
  const editor = (state, index) => rn.withAccessibility(
    rn.column(`e${index}`, [rn.label(`t${index}`, state.text[index] + state.composed[index])]),
    Object.assign(rn.a11y("TextInput", true), { name: `Editor ${index}` }),
  );
  return {
    name: "editors", shape: "a", init: null, message: (state, change) => { change(state); },
    update(state, event) {
      state.heard++;
      if (event.type === "FocusGained") state.focus = event.target;
      if (event.type === "FocusLost") state.focus = null;
      const index = /^e([01])$/.exec(event.target ?? "")?.[1];
      const back = event.type === "KeyDown" && event.key === "Backspace";
      if (index === undefined) { if (back) state.elsewhere++; return; }
      if (back) state.text[index] = [...new Intl.Segmenter().segment(state.text[index])].slice(0, -1).map(({ segment }) => segment).join("");
      if (event.type === "TextInput") state.text[index] += event.text;
      if (event.type === "Composition") state.composed[index] = event.composition.Updated?.text ?? "";
    },
    view: (state) => rn.column("root", [...[0, 1].filter((index) => !state.gone[index]).map((index) => editor(state, index)), rn.textInput("o", ""), rn.button("b", "B")]),
  };
};
