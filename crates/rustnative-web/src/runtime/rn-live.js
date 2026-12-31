// The browser runtime's part for live subtrees (Web milestone H): a subtree
// held on the server, its connection, and what waits for an answer. A file
// of its own, beside `rn.js`, for only a page that has such a subtree needs
// it.
//
// It imports nothing: like a generated client module, it is called with the
// runtime's own namespace, so both have the same `Host`.

const { min: minOf } = Math;
const json = JSON.stringify;
/** @param {string} id @returns {any} */
const byId = (id) => document.getElementById(id);
/** @param {string} name */
const has = (name) => name in globalThis;

/** @param {typeof import("./rn.js")} rn */
export default (rn) => {
  const { local, traits, onTraits, placed, Host, Island, config, decoded, prefetched, tell, mark, said, place, mismatch, fillSecrets, applySheet, hasSecret, inFocus, typedIn, isText, getAttr, ticks } = rn;

  /// A subtree held on the server (`C33`): its events go there over a
  /// WebSocket (`rustnative-sync`'s frames), and the trees it renders come
  /// back and are patched in. A dropped connection reconnects with the
  /// session id and secret (only the connection that started a session may
  /// resume it), resending what was not acknowledged, and offers the sealed
  /// state the server last sent, which only the server can open; in `Auto`
  /// mode, the client module takes over from the session's last state once
  /// loaded.
  class LiveIsland extends Host {
    /** @param {any} spec @param {HTMLElement} root */
    constructor(spec, root) {
      super(spec.i, "live", root, spec.flow);
      this.spec = spec;
      // What a client module that takes over starts from: the page's state
      // until the session sends a tree, then what its server hands over.
      this.snapshot = spec.s ?? null;
      /** @type {any} */
      this.session = null;
      /** @type {any} */
      this.secret = null;
      /** @type {any} */
      this.sealed = null;
      this.sequence = 0;
      // `dispatch` has what is sent wait for a word by itself (`key`).
      this.orders = true;
      // Whether a control was let go: what it shows is the server's to say
      // again.
      this.owed = false;
      /** @type {any[]} */
      this.unacknowledged = [];
      /** @type {any} */
      this.socket = null;
      // The last value of each control past `KEPT`, until there is
      // room.
      /** @type {Map<string, any>} */
      this.waiting = new Map();
      // The last frame's root element, as the server sent it.
      /** @type {any} */
      this.shown = null;
      // Lets the client module take over, once it has loaded.
      /** @type {any} */
      this.ready = null;
      // The number of the last event any connection was given, and the host
      // facts for the next one, each with the number of the event it follows.
      this.told = 0;
      /** @type {any[]} */
      this.moves = [];
      // 1000: its session is done with too.
      this.hold(() => this.socket?.close(1000));
      this.retries = 0;
      this.frames = 0;
      this.welcomed = false;
      // Since when servers have said that they do not speak this page's
      // version; `Infinity` once the page was told.
      /** @type {number | null} */
      this.outdated = null;
    }

    /// Takes its place on the page.
    begin() {
      this.listen();
      onTraits(this, () => this.reportHost());
      // A keyboard on a phone makes only the visible part of the page smaller.
      for (const target of [globalThis, globalThis.visualViewport]) if (target) this.on("resize", () => this.reportHost(), {}, target);
      this.connect();
      if (this.spec.m) this.handoff(2000);
    }

    connect() {
      if (this.ended) return;
      // What was not acknowledged would be sent again, as whoever is there.
      if (config.told) { config.told.then(() => this.connect()); return; }
      const url = local(this.spec.url);
      url.protocol = url.protocol.replace("http", "ws");
      const socket = new WebSocket(url);
      this.socket = socket;
      this.welcomed = false;
      socket.onopen = () => {
        socket.send(json({ frame: "hello", protocol: PROTOCOL, session: this.session, secret: this.secret, sealed: this.sealed, dom: { scope: this.scope, flow: this.flow }, env: placed(this.spec.env) }));
      };
      // Once a word that is waited for is told, which the page does not know
      // of either: it would undo that. The end too, after the last frame: that
      // may say where to go on, or that nothing of this is to stay.
      socket.onmessage = (message) => {
        const frame = decoded(message.data), hear = () => { if (this.socket === socket && !this.ended) this.receive(frame); };
        // What the person may not see goes at once: nobody takes the word now.
        if (frame.frame === "denied") hear(); else this.inTurn(hear);
      };
      socket.onclose = () => this.inTurn(() => {
        if (this.socket !== socket || this.ended) return;
        this.socket = null;
        tell("rn:live-disconnected", { island: this.index });
        this.retry();
      });
    }

    /// Connects again after `wait`, or else later each time since a server last
    /// had this.
    retry(wait = minOf(5000, 100 * 2 ** minOf(this.retries++, 6))) { this.later(() => this.connect(), wait); }

    /// The server has done what the client did up to `sequence`: there is room
    /// for what waited. Of those in `refused` nothing came, and nothing on the
    /// screen says so.
    /** @param {any} frame */
    acknowledge({ acknowledged: sequence, refused = [], sealed }) {
      if (sealed) this.sealed = sealed;
      if (this.unacknowledged.some(([, sent]) => sent <= sequence)) prefetched.clear();
      const before = this.unanswered();
      for (const [event, sent] of this.unacknowledged) if (refused.includes(sent)) this.refuse(event);
      this.unacknowledged = this.unacknowledged.filter(([, sent]) => sent > sequence);
      for (const [control, event] of this.waiting) {
        if (this.unacknowledged.length >= KEPT) break;
        this.waiting.delete(control);
        this.push(event);
      }
      const now = this.unanswered();
      if ([...before].some((id) => !now.has(id))) this.owed = true;
    }

    /// The ids of the controls whose value the person knows and the server
    /// does not yet: a frame leaves what they show alone, as `LiveClient`'s
    /// echoes do.
    unanswered() {
      const ids = new Set(this.undone().filter((event) => VALUES.includes(event.event)).map((event) => this.scope + event.target));
      // A tick in one radio unticks the others of its group.
      for (const id of [...ids]) {
        const control = byId(id);
        if (control?.type === "radio") for (const radio of document.getElementsByName(control.name)) ids.add(radio.id);
      }
      const composed = this.composed();
      if (composed) ids.add(composed.element.id);
      const active = this.root.contains(document.activeElement) ? document.activeElement : null;
      if (active && said(active) === null) ids.add(active.id);
      return ids;
    }

    putBack() { if (this.shown) this.show(); }

    /// Says that nothing came of `event`.
    /** @param {any} event */
    refuse({ event, target }) { tell("rn:live-refused", { island: this.index, event, target }); }

    /// What was done and the server has not answered.
    undone() { return [...this.unacknowledged.map(([event]) => event), ...this.waiting.values()]; }

    /// Shows the last frame, but for the values the server has not answered.
    show() {
      if (this.tree === null && !mismatch(this.root, this.shown)) {
        // The server's markup is the session's first tree unless the session
        // started from somewhere else.
        this.tree = this.shown;
        // One that the person emptied stays empty.
        fillSecrets(this.root, echo(this.shown, this.unanswered()));
        if (!this.owed) return;
      }
      this.owed = false;
      const element = echo(this.shown, this.unanswered());
      this.draw(element);
      // A value the server refused is in no attribute that changed.
      this.sync(this.root, element);
    }

    /** @param {string} [text] @param {any} [left] */
    finish(text, left) {
      const at = this.composing;
      super.finish(text, left);
      // What a frame said meanwhile, once the text's own event is sent.
      if (at) this.inTurn(() => this.later(() => { this.putBack(); this.takeOver(); }, 0));
    }

    /// The control an input method is composing in, if it is still there.
    composed() { return this.composing?.element.isConnected ? this.composing : null; }

    /** @param {any} frame */
    receive(frame) {
      switch (frame.frame) {
        case "welcome":
          // Another session is a fresh start: what was done in the one before
          // is not done to it (L7-F16).
          if (this.session !== null && this.session !== frame.session) {
            this.unacknowledged = [];
            this.waiting.clear();
            this.moves = [];
            // What is shown is that one's until this one has sent its own.
            this.owed = this.old = true;
          }
          this.session = frame.session;
          this.welcomed = true;
          // A move of the focus comes after the event it followed.
          for (const [event, sequence] of [...this.unacknowledged, ...this.moves.splice(0)].sort((a, b) => a[1] - b[1])) this.post(event, sequence);
          this.secret = frame.secret;
          this.retries = 0;
          this.outdated = null;
          /** @type {any} */
          this.lastHost = null;
          this.reportHost();
          break;
        // The server speaks another version of these frames, and closes the
        // connection. What was done is kept, and it is asked again as after any
        // lost connection. Servers of an earlier build are what a rolling deploy
        // has for a while: that is told once it has lasted.
        case "outdated":
          this.outdated ??= Date.now();
          if (frame.protocol > PROTOCOL || Date.now() - this.outdated >= 60000) {
            if (this.outdated === Infinity) break;
            this.outdated = Infinity;
            mark("data-rn-update");
            tell("rn:live-outdated", { island: this.index });
          }
          break;
        // The person may not see this, or not any more, and signing in is the
        // application's to offer. Nothing of it stays, not even on its root
        // element; what else is on the page does, with the text typed there.
        case "denied": {
          this.end();
          const nothing = document.createElement("div");
          nothing.setAttribute("data-rn-denied", frame.status);
          this.root.replaceWith(nothing);
          this.shown = this.tree = this.snapshot = this.sealed = null;
          tell("rn:live-denied", { island: this.index, status: frame.status });
          break;
        }
        case "watch":
          this.watched = frame.keys || [];
          this.observe();
          break;
        case "dom": {
          this.acknowledge(frame);
          this.snapshot = frame.snapshot ?? null;
          applySheet({ entries: () => frame.rules || [] });
          this.shown = frame.element;
          this.old = false;
          this.masked ||= hasSecret(this.shown);
          this.show();
          this.frames++;
          // A patch may have replaced a watched element.
          this.observe();
          tell("rn:live", { island: this.index, frames: this.frames });
          this.takeOver();
          break;
        }
        // Events the session has taken that changed nothing it shows, or a
        // frame of a later build that says so among other things.
        default:
          if (frame.acknowledged === undefined) break;
          this.snapshot = frame.snapshot ?? null;
          // A value it refused was left on the screen until now.
          this.acknowledge(frame);
          if (this.owed) this.putBack();
          this.takeOver();
          break;
        case "caret":
          this.caret(frame.target, frame.area);
          break;
        case "focus":
          this.goTo(frame.target, frame.from);
          break;
        case "shortcuts":
          this.shortcuts = frame.keys;
          this.given = frame.given;
          break;
        case "drain":
          // The session and secret stay: the sealed state opens only with them.
          this.acknowledge(frame);
          // They, and what is shown, are for the page's own server: it goes to
          // no other, by the scheme it has. A part of a page stays at its
          // page's address.
          const to = local(frame.to);
          to.protocol = local(this.spec.url).protocol;
          if (to.host !== location.host) this.welcomed = false;
          else if (frame.to && !/_rn_live=/.test(this.spec.url)) this.spec.url = to;
          this.socket?.close();
          this.socket = null;
          // One that never had this only sends it on, perhaps in a circle.
          this.retry(this.welcomed ? frame.after_ms : undefined);
          break;
      }
    }

    /// Watches the elements of the nodes the session reads the size of.
    observe() {
      if (!has("ResizeObserver")) return;
      if (!this.resizer) {
        const resizer = new ResizeObserver(() => this.reportHost());
        this.resizer = resizer;
        this.hold(() => resizer.disconnect());
      }
      this.resizer.disconnect();
      for (const key of this.watched || []) {
        const element = byId(this.scope + key);
        if (element) this.resizer.observe(element);
      }
      this.reportHost();
    }

    /// Sends `event`, or the host facts that followed it (`frame`), if there
    /// is a session to send it to.
    /** @param {any} event @param {number} sequence */
    post(event, sequence) {
      if (!this.welcomed || this.socket?.readyState !== 1) return false;
      this.told = sequence;
      if (!event.frame) prefetched.clear();
      this.socket.send(json(event.frame ? event : { frame: "event", event, sequence }));
      return true;
    }

    /// Sends the host facts once per frame.
    reportHost() {
      if (this.hostScheduled || !has("requestAnimationFrame")) return;
      this.hostScheduled = true;
      requestAnimationFrame(() => { this.hostScheduled = false; this.tellHost(); });
    }

    /// Sends the page's host facts — the viewport, the safe area, the
    /// watched nodes' sizes, which node has the focus, and what the person's
    /// system is set to — if they changed;
    /// again to each session it is welcomed to, whose tree may be a new one.
    /// With no connection they wait among the events, in their place.
    tellHost() {
      if (this.ended || !has("getComputedStyle")) return;
      if (this.word) return this.inTurn(() => this.tellHost());
      if (!this.safeProbe) {
        const probe = document.createElement("div");
        probe.setAttribute("aria-hidden", "true");
        // Not fixed: with such an element on a page Safari takes back what it
        // scrolled to show a field over an iPhone's keyboard.
        probe.style.cssText = "display:none;padding:env(safe-area-inset-top,0px) env(safe-area-inset-right,0px) env(safe-area-inset-bottom,0px) env(safe-area-inset-left,0px)";
        document.body.appendChild(probe);
        this.safeProbe = probe;
        this.hold(() => probe.remove());
      }
      const inset = getComputedStyle(this.safeProbe);
      /** @param {any} value */
      const px = (value) => Math.round(parseFloat(value) || 0);
      const [left, right] = [px(inset.paddingLeft), px(inset.paddingRight)];
      const rtl = getComputedStyle(this.root).direction === "rtl";
      const sizes = (this.watched || []).flatMap((/** @type {string} */ key) => {
        const element = byId(this.scope + key);
        if (!element) return [];
        const box = element.getBoundingClientRect();
        return [[key, Math.round(box.width), Math.round(box.height)]];
      });
      // What a keyboard leaves of the page, but not less for a zoomed one.
      const { height = Infinity, scale = 1 } = globalThis.visualViewport ?? {};
      /** @type {Record<string, any>} */
      const facts = {
        frame: "host",
        viewport: [Math.round(innerWidth), Math.round(Math.min(innerHeight, height * scale))],
        safe_area: [px(inset.paddingTop), rtl ? left : right, px(inset.paddingBottom), rtl ? right : left],
        sizes,
        focused: this.keyOf(inFocus(document))?.key ?? null,
        traits: traits(),
      };
      const text = json(facts);
      if (text === this.lastHost) return;
      this.lastHost = text;
      if (this.post(facts, this.sequence)) return;
      // A change that moves no focus is told with the last move: sizes have no
      // place among the events, and would push out the moves that are kept.
      const last = this.moves.at(-1);
      if (last?.[0].focused === facts.focused) { last[0] = facts; return; }
      if (this.moves.length > 63) this.moves.pop();
      this.moves.push([facts, this.sequence]);
    }

    /// Sends the server `event` (`WireEvent`'s names are the framework's).
    /// Whether it is a key, `from` the keyboard, that was not sent.
    /** @param {any} arg0 @param {any} [from] @returns {any} */
    dispatch({ type, range, ...event }, from) {
      // Text typed without composing it is a composition of one step: the
      // session's core makes the `TextInput` of both.
      if (type === "TextInput") return this.say("Composition", event.target, { composition: { Committed: { text: event.text } } });
      if (type === "KeyDown" && from) {
        // Only a key the session's commands answer: kept from the browser's
        // own default (Ctrl+S saving the page) and routed to the command on
        // the server, from the focused node.
        /** @param {any} modifiers */
        const held = (modifiers) => Object.keys(event.modifiers).every((name) => Boolean(modifiers[name]) === event.modifiers[name]);
        const is = (/** @type {any} */ [key, modifiers]) => json(key).toLowerCase() === json(event.key).toLowerCase() && held(modifiers);
        const at = from.target;
        const enter = event.key === "Enter" && !/:t/.test(json(event.modifiers));
        // Whether the dialog on top, if there is one, has what is pressed.
        const top = enter && ([...this.root.querySelectorAll("dialog,[role=dialog]")].filter((node) => !node.closest("[hidden]")).pop() ?? this.root).contains(at);
        if (!this.shortcuts?.some(is)) {
          // Enter does nothing under a dialog.
          if (enter && !top) return from.preventDefault();
          if (!from.row) return true;
          // Held down it would fill the queue of a slow line.
          if (from.repeat && this.unacknowledged.length) return;
        }
        if (this.given?.some(is)) {
          // As core's `enter_of`: a control in the dialog on top, or in a page
          // without one, that answers Enter keeps it. (Held on it presses no
          // button: `Host.listen`.) And a key that is held on answers no dialog.
          if (top && !at.matches("input:not([type=date],[role=combobox]),textarea[readonly]")) return true;
          if (from.repeat) return from.preventDefault();
        }
        from.preventDefault();
      }
      const sent = { event: type.replace(/\B[A-Z]/g, "_$&").toLowerCase(), ...event, ...range };
      asDone.set(sent, { type, ...event, ...(range && { range }) });
      this.inTurn(() => this.send(sent));
    }

    /** @param {any} event */
    send(event) {
      if (this.ended) return;
      // Done on the screen of a session that is over: it is not the next one's.
      // But what a list shows (from its `first` on) that one has to know.
      if (this.old && event.first == null) return this.refuse(event);
      // The whole new value of a control: one right after another for the
      // same control replaces it in the resend queue, which so stays short.
      const whole = event.event === "visible_range_changed" || VALUES.includes(event.event);
      const { composition, target } = event;
      const queue = this.unacknowledged;
      // What the event `back` from the end says of composing in the same node,
      // if no connection was given it.
      /** @param {number} back */
      const unsent = (back) => { const [last, at] = queue.at(-back) ?? []; return at > this.told && last.target === target && last.composition; };
      // Of a composition a session has not heard begin it is told only what
      // came of it, and of one that goes on only how it is now.
      const open = unsent(1)?.Updated ? 1 : 0;
      if (composition?.Updated) queue.length -= open;
      else if (composition && unsent(open + 1) === "Started") {
        queue.length -= open + 1;
        if (composition === "Cancelled") return;
      }
      // Text after text is one, if no move of the focus parts them.
      const before = unsent(1)?.Committed;
      const text = composition?.Committed?.text;
      const last = queue.at(-1);
      if (before && text && before.text.length + text.length < 4096 && !this.moves.some(([facts, after]) => after >= last[1] && facts.focused !== target)) { before.text += text; return; }
      if (whole && last?.[0].event === event.event && last[0].target === target) queue.pop();
      if (queue.length < KEPT) { this.push(event); return; }
      // Past the bound a control's value waits, the last one only, and what
      // else is done is not sent: the page has to say so.
      if (whole) {
        const control = `${event.event} ${event.target}`;
        this.waiting.delete(control);
        this.waiting.set(control, event);
      } else {
        this.refuse(event);
        if (config.dev) console.warn(`rn: island ${this.index} refused ${event.event} on ${event.target}: the server has not answered ${KEPT} events`);
      }
    }

    /** @param {any} event */
    push(event) {
      const sequence = ++this.sequence;
      this.unacknowledged.push([event, sequence]);
      this.post(event, sequence);
    }

    listen() {
      super.listen();
      // The session hears where the focus is, in its place among the events.
      for (const type of ["focusin", "focusout"]) this.on(type, () => this.tellHost());
      // An island hears a paste as `Clipboard`, which a session is not sent.
      // In parts, which each fit a frame.
      this.on("paste", (/** @type {any} */ event) => {
        if (!typedIn(event.target)) return;
        event.preventDefault();
        this.fill();
        const target = this.keyOf(event.target)?.key;
        for (const text of event.clipboardData.getData("text/plain").match(/[^]{1,40000}/gu) ?? []) this.say("TextInput", target, { text });
      });
      // An image that did not come is asked for again, nine times in 25
      // minutes: no frame names it anew, and a server that was away has it
      // once its session is back (L7-F17).
      this.on("error", (/** @type {any} */ { target: it }) => {
        if (!it.matches("img,image")) return;
        const wait = it.wait = it.at === (it.at = it.src ?? it.href.baseVal) ? it.wait * 2 : 3000;
        // WebKit asks again only for an address that was taken away.
        if (wait < 1e6) this.later(() => {
          if (it.wait === wait && it.isConnected) for (const a of [...it.attributes]) if (/src|href/.test(a.name)) it.setAttributeNode(it.removeAttributeNode(a));
        }, wait);
      }, { capture: true });
    }

    /// `Auto` mode: loads the client module, which takes over from the
    /// session's last state; a load that fails is tried again after `delay`.
    /** @param {number} delay */
    async handoff(delay) {
      try {
        await this.load();
      } catch (error) {
        if (this.ended) return;
        console.error("rn: the client module did not load; the subtree stays on the server", error);
        if (delay <= 60000) this.later(() => this.handoff(delay * 2), delay);
      }
    }

    async load() {
      // A browser remembers a module that failed to load under its URL: a
      // retry asks under another.
      const attempt = this.attempts = (this.attempts ?? 0) + 1;
      const loaded = await import(attempt === 1 ? this.spec.m : `${this.spec.m}?retry=${attempt}`);
      const module = loaded.default(rn, this.spec.fns ?? {});
      this.ready = (/** @type {any[]} */ undone) => {
        if (this.frames > 0 && this.snapshot === null) {
          console.error(`rn: island ${this.index} stays on the server, which hands over no state (LiveApp::handoff)`);
          return;
        }
        const island = new Island(this.index, module, this.snapshot, this.root, this.flow);
        island.masked = this.masked;
        if (!place(island, rn.page)) return;
        // A client-only page has no markup before the first frame.
        island.attach(this.spec.fresh && !this.tree);
        // With no session yet no server has what was done, and none will.
        // Text is typed text to it, as core has a commit of no composition.
        if (this.session === null) for (const event of undone) {
          const text = event.composition?.Committed?.text;
          if (text) island.say("TextInput", event.target, { text }); else island.dispatch(asDone.get(event));
        }
        tell("rn:handoff", { island: this.index });
      };
      this.takeOver();
    }

    /// Hands over to the client module, once it has loaded and the last state
    /// has all that the person did: what is under way would be lost with the
    /// connection.
    takeOver() {
      const undone = this.undone();
      if (this.ended || !this.ready || this.word || this.composed() || (this.session !== null && undone.length > 0)) return;
      const ready = this.ready;
      this.ready = null;
      ready(undone);
    }
  }

  /// The framework's event of each event sent to the server.
  /** @type {WeakMap<object, any>} */
  const asDone = new WeakMap();

  /// `LIVE_PROTOCOL`: the version of the frames this runtime speaks.
  const PROTOCOL = 1;

  /// `MAX_UNACKNOWLEDGED`: what the server takes at once after a reconnect.
  const KEPT = 128;

  /// The events that are the whole new value of a control: only the last one of
  /// a control counts, and it shows on the screen at once. `WireEvent::value_of`
  /// has the same ones.
  const VALUES = ["text_changed", "value_changed", "toggled", "selection_changed", "tab_selected", "date_changed"];

  /// `element` with what the controls of `ids` show now in place of their
  /// value.
  /** @param {any} element @param {Set<string>} ids @returns {any} */
  function echo(element, ids) {
    if (isText(element) || ids.size === 0) return element;
    const id = getAttr(element, "id");
    const control = ids.has(id) ? byId(id) : null;
    /** @param {any} of @param {string} name @param {string | null} value */
    const having = (of, name, value) => ({ ...of, a: [...(of.a || []).filter((/** @type {any} */ [other]) => other !== name), ...(value === null ? [] : [[name, value]])] });
    if (control && element.t === "textarea") return { ...element, c: [control.value] };
    if (control && element.t === "input") {
      const tick = ticks(control.type);
      return tick ? having(element, "checked", control.checked ? "" : null) : having(element, "value", control.value);
    }
    // The choice may be one the server's options no longer have.
    if (control && element.t === "select" && element.c?.some((/** @type {any} */ option) => getAttr(option, "value") === control.value)) {
      return { ...element, c: element.c.map((/** @type {any} */ option) => having(option, "selected", getAttr(option, "value") === control.value ? "" : null)) };
    }
    return element.c ? { ...element, c: element.c.map((/** @type {unknown} */ child) => echo(child, ids)) } : element;
  }

  return LiveIsland;
};
