// Types in the two editors of `editors.js` as Safari's keyboard does, in the
// order each of `seeds` gives, and after every step compares their text with
// what was typed. `live`: a Live session has them; such a run needs a fresh
// page, or the session of the run before hears the editors too. `taps`: the
// presses are Safari's, with its end of a word in them (`tap`), and no event
// tells of the focus of an element that is removed (seed 68). A seed may be
// one such tap in its place: [what is tapped, when the word ends, how long
// Safari takes for it]. Gives the first failure, or nothing.
async (live, seeds, taps = false) => {
  const rn = await import("/rn.js");
  const characters = (text) => [...new Intl.Segmenter().segment(text)].map(({ segment }) => segment);
  const shorter = (text) => characters(text).slice(0, -1).join("");
  const later = () => new Promise((done) => setTimeout(done, 0));
  // After what the runtime does at once, and without a timer's least wait.
  const tick = () => new Promise((done) => { const { port1, port2 } = new MessageChannel(); port1.onmessage = () => done(); port2.postMessage(0); });

  // The time Safari takes between the focus it gives and the word it ends, in
  // milliseconds: told to what waits for a time, and not waited for.
  const DELAYS = [0, 60, 95, 105, 150, 400];
  let [now, waiting] = [0, []];
  const passes = async (time) => {
    now += time;
    for (const timer of waiting.filter(({ at }) => at <= now).sort((a, b) => a.at - b.at)) { waiting.splice(waiting.indexOf(timer), 1); timer.run(); }
    if (time) await later();
  };
  if (taps) {
    const [set, clear] = [setTimeout, clearTimeout];
    globalThis.setTimeout = (run, wait = 0, ...more) => {
      if (wait < 50) return set(run, wait, ...more);
      const timer = { at: now + wait, run: () => run(...more) };
      waiting.push(timer);
      return timer;
    };
    globalThis.clearTimeout = (timer) => { if (waiting.includes(timer)) waiting.splice(waiting.indexOf(timer), 1); else if (typeof timer !== "object") clear(timer); };
    let removing = false;
    const { remove } = Element.prototype;
    Element.prototype.remove = function () { removing = true; try { remove.call(this); } finally { removing = false; } };
    for (const type of ["blur", "focusout"]) addEventListener(type, (event) => { if (removing) event.stopImmediatePropagation(); }, true);
  }

  let host = rn.islands[0];
  // What a component is told waits while a word is open in a field the keyboard
  // has left. Every other time that is not waited for here, as after its limit.
  let turn = 0;
  const told = () => { if (turn++ % 2) host.release(); return !host.word; };
  let state = () => host.state;
  if (live) {
    host.end();
    const session = { text: ["", ""], composed: ["", ""], elsewhere: 0, heard: 0, focus: null };
    state = () => session;
    host = new ((await import("/rn-live.js")).default(rn))({ i: 0, s: null }, document.querySelector("[data-rn-i]"));
    host.socket = {
      readyState: 1, close() {},
      send(frame) {
        const { event, focused } = JSON.parse(frame);
        if (focused !== undefined) session.focus = focused;
        host.unacknowledged.length = 0;
        session.heard++;
        const index = /^e([01])$/.exec(event?.target ?? "")?.[1];
        if (index === undefined) return;
        const { text, composed } = session;
        if (event.event === "key_down" && event.key === "Backspace") text[index] = shorter(text[index]);
        if (event.event !== "composition") return;
        text[index] += event.composition.Committed?.text ?? "";
        composed[index] = event.composition.Updated?.text ?? "";
      },
    };
    host.receive({ frame: "welcome", session: "s", secret: "t" });
    host.listen();
  }

  const editor = (index) => document.getElementById(`i0-e${index}`);
  const button = document.getElementById("i0-b");
  const other = document.getElementById("i0-o");
  const fieldsOf = (index) => [...editor(index)?.shadowRoot?.querySelectorAll("textarea") ?? []];
  // The field the keyboard is in, and the editor that is of.
  const focused = () => { const field = document.activeElement?.shadowRoot?.activeElement; return field?.localName === "textarea" ? field : null; };
  // The element that has the focus, in whatever it is.
  const inner = () => focused() ?? document.activeElement;
  const indexOf = (field) => Number(field.getRootNode().host.id.slice(-1));
  // Whether the browser's own answer was prevented.
  const fire = (target, type, Kind = Event, more = {}) => {
    const event = new Kind(type, { bubbles: true, cancelable: true, composed: true, ...more });
    // Chromium's constructor drops the types that only Safari has.
    if (more.inputType) Object.defineProperty(event, "inputType", { value: more.inputType });
    target.dispatchEvent(event);
    return event.defaultPrevented;
  };
  const set = (field, value) => { field.value = value; field.setSelectionRange(value.length, value.length); };
  const input = (field, value) => { set(field, value); fire(field, "input", InputEvent); };
  const asks = (field, inputType) => fire(field, "beforeinput", InputEvent, { inputType });

  const run = async (seed) => {
    let bits = Math.imul(seed, 2654435761) >>> 0 || 1;
    const random = (below) => {
      if (typeof seed === "object") return 0;
      bits ^= bits << 13; bits ^= bits >>> 17; bits ^= bits << 5; bits >>>= 0; return bits % below; };
    const steps = [];
    const want = ["", ""];
    let elsewhere = 0;
    const gone = [false, false];
    // What is composed now, and what was in fields that the keyboard has left
    // and Safari has not ended: some of these it never does.
    let composing = null;
    const late = [];
    const left = () => {
      if (!composing || composing.field === focused()) return;
      if (!gone[composing.index]) want[composing.index] += composing.text;
      late.push({ ...composing, value: composing.field.value, wait: random(5) ? random(5) : Infinity });
      composing = null;
    };
    const must = (holds, what) => { if (!holds) throw new Error(`${what}: seed ${seed}: ${steps.join(" ")}: ${JSON.stringify([state().text, state().composed])}, typed ${JSON.stringify(want)}`); };
    const type = (field) => {
      const text = ["a", "b", " ", "한", "글", "e\u0301", "😀"][random(7)];
      steps.push(`type(${text})`);
      if (!fire(field, "keydown", KeyboardEvent, { key: text }) && !asks(field, "insertText")) {
        const at = field.selectionStart;
        field.setRangeText(text, at, at, "end");
        fire(field, "input", InputEvent);
      }
      want[indexOf(field)] += text;
    };
    const compose = (field) => {
      if (!composing) {
        steps.push("compose");
        fire(field, "keydown", KeyboardEvent, { key: "Process", keyCode: 229 });
        must(field.selectionStart > 0, "the caret is before the space when a word begins");
        composing = { field, index: indexOf(field), before: field.value, text: "" };
        fire(field, "compositionstart", CompositionEvent);
        must(focused() === field, "a word that begins moved the keyboard");
      }
      composing.text = ["に", "にほ", "日本", "x"][random(4)];
      steps.push(`update(${composing.text})`);
      set(field, composing.before + composing.text);
      fire(field, "input", InputEvent, { isComposing: true });
    };
    // As Safari ends a composition: at once, or with its text taken out and
    // put in again.
    const end = ({ field, before, text }) => {
      if (random(2)) {
        must(!asks(field, "deleteCompositionText"), "deleteCompositionText was refused");
        input(field, before);
        must(!asks(field, "insertFromComposition"), "insertFromComposition was refused");
        input(field, before + text);
      }
      fire(field, "compositionend", CompositionEvent);
    };
    const press = async (index) => {
      const click = random(4);
      steps.push(`${click ? "press" : "drag"}${index}`);
      const node = editor(index);
      fire(node, "pointerdown", PointerEvent, { pointerId: 1 });
      fire(node, "mousedown", MouseEvent);
      left();
      if (document.activeElement !== node) node.focus();
      left();
      must(focused() && !composing, "a press leaves the keyboard no field of its own");
      focused().setSelectionRange(0, 0);
      if (!click) return;
      if (random(2)) await tick();
      fire(node, "pointerup", PointerEvent, { pointerId: 1 });
      fire(node, "click", MouseEvent);
      must(focused().selectionStart > 0, "the caret is before the space after a click");
    };
    // Safari ends the word of a field the keyboard has left: the focus goes
    // back to that field for it, the word is taken out and put in again, where
    // the focus is by then, and the page's own jobs run in between, for as
    // long as it takes.
    const ended = async (old) => {
      const { field, before, text } = old;
      late.splice(late.indexOf(old), 1);
      steps.push("ended");
      must(field.isConnected, "a field that is composed in is gone");
      must(field.value === old.value, "a field that is composed in was changed");
      field.focus();
      const delay = typeof seed === "object" ? seed[2] ?? 0 : DELAYS[(seed + steps.length) % DELAYS.length];
      if (delay) steps.push(`after(${delay})`);
      await passes(delay);
      if (random(3) === 2) input(field, before + text);
      if (inner() === field) {
        must(!asks(field, "deleteCompositionText"), "deleteCompositionText was refused");
        input(field, before);
      }
      // An island may render between the two; a session's frame comes later.
      if (!random(2)) if (live) host.tellHost(); else host.deliver(() => {});
      for (let jobs = 5; jobs; jobs--) await null;
      const at = inner();
      // The person is in the middle of another word: Safari has one at a time,
      // and does not put this one into that.
      if (composing && at === composing.field) { fire(field, "compositionend", CompositionEvent); return; }
      if (at.localName !== "textarea" && at !== other) { fire(field, "compositionend", CompositionEvent); return; }
      if (!asks(at, "insertFromComposition")) {
        at.setRangeText(text, at.selectionStart, at.selectionEnd, "end");
        fire(at, "input", InputEvent, { inputType: "insertFromComposition" });
      }
      fire(at, "compositionend", CompositionEvent);
    };
    // The end of a word is nothing a person does: nobody hears of it, and the
    // focus is where it was. Another turn is for what waits for it.
    const quietly = async (end, time = 0) => {
      const [heard, at] = [host.word ? null : state().heard, inner()];
      await end();
      await passes(time);
      await later();
      await later();
      must(heard === null || state().heard === heard, "the end of a word was told");
      must(inner() === at, "the end of a word moved the focus");
    };
    // A tap in Safari on an editor (0, 1), the ordinary field or the button,
    // which it gives no focus. The word that is composed ends in the middle of
    // it, just before the focus moves or some time before that, or after all
    // of it, or later still (`late`); or its field gets the focus and the word
    // never ends.
    const tap = async (what = random(5), when = random(4)) => {
      const node = [editor(0), editor(1), other, button, button][what];
      if (!node) return;
      steps.push(`tap(${["0", "1", "field", "button", "button"][what]},${when})`);
      const word = composing;
      fire(node, "pointerdown", PointerEvent, { pointerId: 1 });
      left();
      const old = word && late.at(-1);
      must(!old || old.field === word.field, "a press leaves the keyboard in the field that is composed in");
      if (old && when < 2) {
        await tick();
        if (when) await quietly(() => ended(old)); else await ended(old);
      }
      fire(node, "pointerup", PointerEvent, { pointerId: 1 });
      fire(node, "mousedown", MouseEvent);
      if (node === button) document.activeElement?.blur();
      else if (document.activeElement !== node) node.focus();
      left();
      if (what < 2) focused().setSelectionRange(0, 0);
      fire(node, "mouseup", MouseEvent);
      fire(node, "click", MouseEvent);
      if (old && when === 2) {
        await tick();
        await quietly(() => ended(old));
      }
      if (old && when === 4) await quietly(() => old.field.focus(), 120);
      await later();
      await later();
      const at = inner();
      if (what > 1) must(at === (what === 2 ? other : document.body), "the focus is not where the person went");
      else must(at.getRootNode().host === node && at.tabIndex === 0 && at.selectionStart > 0, "the keyboard has no field of its own in the editor");
      const key = ["e0", "e1", "o", null, null][what];
      must(!told() || state().focus === key, `the component has the focus at ${state().focus}`);
      must(other.value === "", "a word came into the ordinary field");
    };
    const back = (field) => {
      steps.push("back");
      const index = indexOf(field);
      const held = field.value.length > 1;
      const last = characters(want[index]).at(-1);
      want[index] = shorter(want[index]);
      if (fire(field, "keydown", KeyboardEvent, { key: "Backspace" })) return;
      asks(field, "deleteContentBackward");
      const less = held && { 글: "그", 그: "ㄱ", "e\u0301": random(2) ? "e" : "" }[last] || "";
      want[index] += less;
      input(field, shorter(field.value) + less);
    };
    const leave = () => {
      steps.push("button");
      button.focus();
      left();
      if (live || random(2)) return;
      steps.push("back@button");
      fire(button, "keydown", KeyboardEvent, { key: "Backspace" });
      elsewhere++;
    };
    // The component's own doing: another text, or an editor less or more.
    const change = async (index) => {
      host.release();
      if (random(2)) {
        steps.push(`other${index}`);
        want[index] = "S";
        host.deliver((state) => { state.text[index] = "S"; });
        return;
      }
      const goes = gone[index] = !gone[index];
      steps.push(`${goes ? "gone" : "there"}${index}`);
      want[index] = "";
      if (composing?.index === index) composing = null;
      if (goes) for (const old of late.filter((old) => old.index === index)) late.splice(late.indexOf(old), 1);
      host.deliver((state) => { state.gone[index] = goes; state.text[index] = state.composed[index] = ""; });
      await tick();
      left();
    };

    if (typeof seed === "object") editor(0).focus();
    for (let count = typeof seed === "object" ? 4 : 3 + random(14); count; count--) {
      const field = focused();
      // One tap in its place: a word, the tap, and a letter and a Backspace
      // where it leaves the keyboard.
      const step = typeof seed === "object" ? [9, 0, 6, 3][count - 1] : random(12);
      const index = random(2);
      must(!late.some((old) => old.field === field), "the keyboard is in a field that is composed in");
      if (taps && step > 5 && step < 9) await tap(...typeof seed === "object" ? seed : []);
      else if (step < 3) { if (field && !composing) type(field); }
      else if (step < 5) { if (field) compose(field); }
      else if (step < 6) { if (composing) { steps.push("end"); const done = composing; want[done.index] += done.text; composing = null; end(done); } }
      else if (step < 8) { if (!gone[index]) await press(index); }
      else if (step < 9) leave();
      else if (step < 11) { if (field && !composing) back(field); }
      else if (!live) await change(index);
      await tick();
      for (const old of [...late]) if (old.wait-- <= 0) {
        if (taps && old.field.isConnected && random(2)) { await quietly(() => ended(old)); continue; }
        late.splice(late.indexOf(old), 1);
        steps.push("late");
        must(old.field.value === old.value, "a field that is composed in was changed");
        end(old);
        await tick();
      }
      await later();
      const all = told();
      for (const index of [0, 1]) {
        if (gone[index]) continue;
        must(!all || state().text[index] === want[index], "another text");
        must(!all || state().composed[index] === (composing?.index === index ? composing.text : ""), "another composed text");
        const fields = fieldsOf(index);
        const open = late.filter((old) => old.index === index).map((old) => old.field);
        must(fields.length <= 1 + open.length, "a field too many");
        must(fields.every((field) => field === focused() || open.includes(field) || !field.value), "text stays in a field without the focus");
      }
      must(live || !all || state().elsewhere === elsewhere, "a Backspace on the button");
    }
    host.release();
    for (const index of [0, 1]) must(gone[index] || state().text[index] === want[index], "another text in the end");

    // Nothing of it for the next.
    document.activeElement?.blur();
    for (const field of [0, 1].flatMap(fieldsOf)) fire(field, "compositionend", CompositionEvent);
    host.release();
    if (live) Object.assign(state(), { text: ["", ""], composed: ["", ""], focus: null });
    else host.deliver((state) => { Object.assign(state, { text: ["", ""], composed: ["", ""], gone: [false, false], elsewhere: 0, heard: 0, focus: null }); });
    await tick();
    await later();
  };

  for (const seed of seeds) try { await run(seed); } catch (error) { return String(error); }
  return "";
}
