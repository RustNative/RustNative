// The browser runtime's part for WebAssembly subtrees (Web milestones A, F):
// loading a module, its services, and its islands on the page's main thread
// and in a Web Worker. A file of its own, beside `rn.js`, for only a page
// that has such a subtree needs it.
//
// It imports nothing: like a generated client module, it is called with the
// runtime's own namespace, so both have the same `Island`.

const { max: maxOf, min: minOf } = Math;
const json = JSON.stringify;

/** @param {typeof import("./rn.js")} rn */
export default (rn) => {
  const { local, mismatch, applySheet, Island, config, csrfToken, decoded, errorOf, prefetched, traits, onTraits, placed } = rn;

  /// In a worker, the address of the page it works for: its own is its
  /// script's.
  /** @type {string | undefined} */
  let page;

  /// What was fetched ahead of a write is old (`answerOf` in `rn.js`): a
  /// worker has its page know.
  let wrote = () => prefetched.clear();

  /** @type {Record<string, any>} */
  const utf8 = { encoder: new TextEncoder(), decoder: new TextDecoder() };
  /// Bytes as text and back, one character (U+0000 to U+00FF) to a byte: how
  /// a body or a stored value crosses to a module and is kept, unchanged
  /// whatever it holds (L7-F14).
  /** @param {Uint8Array} bytes */
  const bytesText = (bytes) => { let text = ""; for (const byte of bytes) text += String.fromCharCode(byte); return text; };
  /** @param {string} text */
  const textBytes = (text) => Uint8Array.from(text, (character) => character.charCodeAt(0));

  /// `response`'s body, refused past `limit` bytes without buffering the rest
  /// (L3-F36): a `Content-Length` over it fails at once, and otherwise the
  /// stream is read with a running total and cancelled once it passes.
  /** @param {Response} response @param {number | null | undefined} limit */
  async function readLimited(response, limit) {
    const tooLarge = () => new Error(`the response is larger than the request's limit of ${limit} bytes`);
    if (limit == null) return new Uint8Array(await response.arrayBuffer());
    if (Number(response.headers.get("content-length")) > limit) {
      if (response.body) await response.body.cancel().catch(() => {});
      throw tooLarge();
    }
    if (!response.body) return new Uint8Array(0);
    const reader = response.body.getReader();
    /** @type {any[]} */
    const chunks = [];
    let total = 0;
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.byteLength;
      if (total > limit) {
        await reader.cancel().catch(() => {});
        throw tooLarge();
      }
      chunks.push(value);
    }
    const out = new Uint8Array(total);
    let at = 0;
    for (const chunk of chunks) { out.set(chunk, at); at += chunk.byteLength; }
    return out;
  }

  /// Carries out a WebAssembly subtree's service request (its HTTP, storage,
  /// and clipboard services); the answer goes back as JSON.
  /** @param {any} request */
  async function serviceRequest(request) {
    try {
      switch (request.kind) {
        case "fetch": {
          const target = new URL(request.url, page ?? location.href);
          const headers = Object.fromEntries(request.headers);
          const reads = ["GET", "HEAD"].includes(request.method);
          const token = !reads && target.origin === location.origin && csrfToken();
          if (token) headers["x-csrf-token"] = token;
          const body = reads ? undefined : textBytes(request.body);
          // The request's limits (L3-F36): one deadline, a body cap, and
          // whether redirects are followed (the browser's own limit is 20;
          // with "manual" the answer is the opaque redirect: status 0).
          const signal = request.timeout ? AbortSignal.timeout(minOf(request.timeout, 2147483647)) : undefined;
          if (!reads) wrote();
          try {
            const response = await fetch(target, { method: request.method, headers, body, credentials: "same-origin", signal, redirect: request.redirect });
            return { status: response.status, headers: [...response.headers], body: bytesText(await readLimited(response, request.limit)) };
          } finally {
            if (!reads) wrote();
          }
        }
        // `rn:w:` held text, before values were kept byte for byte (migration,
        // 2026-12): it is read until the key is written again.
        case "storage_get": {
          const old = localStorage.getItem(`rn:w:${request.key}`);
          return { value: localStorage.getItem(`rn:b:${request.key}`) ?? (old === null ? null : bytesText(utf8.encoder.encode(old))) };
        }
        case "storage_set": localStorage.setItem(`rn:b:${request.key}`, request.value); localStorage.removeItem(`rn:w:${request.key}`); return {};
        case "storage_remove": for (const kept of ["b", "w"]) localStorage.removeItem(`rn:${kept}:${request.key}`); return {};
        case "clipboard_read": return { text: await navigator.clipboard.readText() };
        case "clipboard_write": await navigator.clipboard.writeText(request.text); return {};
        default: return { error: `no such service: ${request.kind}` };
      }
    } catch (error) {
      return { error: errorOf(error) };
    }
  }

  /// Loads a subtree's module and wraps its exports; `wake(delay)` is called
  /// when the module asks to be pumped, `failed(error)` when an answer to it
  /// ended it.
  /** @param {string} url @param {(delay: number) => void} wake @param {(error: unknown) => void} failed */
  async function loadSubtree(url, wake, failed) {
    /** @type {any} */
    let exports = null;
    /** @param {any} pointer @param {number} length */
    const read = (pointer, length) => utf8.decoder.decode(new Uint8Array(exports.memory.buffer, pointer, length));
    /** @param {unknown} value */
    const write = (value) => {
      const bytes = utf8.encoder.encode(json(value));
      const pointer = exports.rn_alloc(bytes.length);
      new Uint8Array(exports.memory.buffer, pointer, bytes.length).set(bytes);
      return bytes.length;
    };
    /** @type {Record<string, any>} */
    const imports = {
      rn: {
        rn_now: () => performance.now(),
        /** @param {number} delay */
        rn_wake: (delay) => wake(delay),
        rn_log: (/** @type {number} */ pointer, /** @type {number} */ length) => console.error(`rn: ${read(pointer, length)}`),
        // Answered later, never from inside the call: the module is not
        // re-entered while it waits.
        /** @param {unknown} id @param {unknown} pointer @param {number} length */
        rn_request: (id, pointer, length) => {
          const request = decoded(read(pointer, length));
          serviceRequest(request).then((answer) => { exports.rn_complete(id, write(answer)); wake(0); }).catch(failed);
        },
      },
    };
    const response = await fetch(url);
    if (!response.ok) throw new Error(`the module ${url} did not load (${response.status})`);
    const { instance } = /** @type {any} */ (WebAssembly.instantiateStreaming) && (response.headers.get("content-type") || "").includes("application/wasm")
      ? await WebAssembly.instantiateStreaming(response, imports)
      : await WebAssembly.instantiate(await response.arrayBuffer(), imports);
    exports = instance.exports;
    return {
      /** @param {unknown} start */
      init: (start) => exports.rn_init(write(start)) === 1,
      /** @param {any} event */
      dispatch: (event) => exports.rn_dispatch(write(event)),
      // `resumed`: this pump is the one the module's resume asked for
      // (`rn_wake` with a negative delay), so it may ask for the next (R2).
      /** @param {boolean} resumed */
      pump: (resumed) => exports.rn_pump(resumed ? 1 : 0) === 1,
      // In the 31 bits `setTimeout` counts: a longer wait would fire at once,
      // again and again (L3-F36); after this one the module is asked anew.
      deadline: () => Math.min(exports.rn_deadline(), 2147483647),
      // The view is written first; only then is the buffer's address known.
      // `first`: the page may take this one as its first; names begin with it.
      /** @param {boolean} first */
      view: (first) => { const length = exports.rn_view(first ? 1 : 0); return decoded(read(exports.rn_out(), length)); },
    };
  }

  /// Runs `run` as a task of its own: after the input and rendering already
  /// queued, where a microtask would run before them, and without the clamp
  /// a chain of zero timeouts gets (L3-F22, M6).
  const macrotask = (() => {
    /** @type {any[]} */
    const queue = [];
    /** @type {any} */
    let channel = null;
    return (/** @type {unknown} */ run) => {
      if (!channel) {
        channel = new MessageChannel();
        channel.port1.onmessage = () => queue.shift()?.();
        // A pending resume does not keep a script host (Node) alive.
        channel.port1.unref?.();
      }
      queue.push(run);
      channel.port2.postMessage(0);
    };
  })();

  /// What the browser is like, and what it offers a module (`Offers`,
  /// `traits.rs`).
  function told() {
    let storage = true;
    // Reading it throws where the person allows the page none.
    try { storage = Boolean(localStorage); } catch { storage = false; }
    return { ...traits(), area: [innerWidth, innerHeight], clipboard: Boolean(navigator.clipboard), storage };
  }

  /// A WebAssembly subtree on the page's main thread. Its logic is the
  /// module's: events go in, and each render asks for its view.
  class WasmIsland extends Island {
    /** @param {any} spec @param {HTMLElement} root */
    constructor(spec, root) {
      super(spec.i, { name: spec.component }, spec.s, root, spec.flow);
      this.spec = spec;
      /** @type {any} */
      this.subtree = null;
      /** @type {any} */
      this.timer = null;
      /** @type {any} */
      this.latest = null;
      // The module's resume has run and the next render's pump reports it.
      this.resumed = false;
      this.fresh = Boolean(spec.fresh);
    }

    begin() { return this.load(); }

    // The module's state is its own: a page returned to starts it again.
    /** @returns {any} */
    kept() { return undefined; }

    async load() {
      this.subtree = await loadSubtree(this.spec.m, (/** @type {number} */ delay) => this.wake(delay), (/** @type {unknown} */ error) => this.fail(error));
      // Its page was left meanwhile: nothing of the module runs.
      if (this.ended) return;
      if (!this.subtree.init(this.start())) {
        throw new Error(`the module has no component ${this.spec.component}`);
      }
      this.latest = this.subtree.view(true);
      if (this.other()) {
        this.subtree.pump(false);
        this.latest = this.subtree.view(true);
      }
      this.attach(this.fresh);
      this.tellTraits();
      // A message of the first render asks for no pump.
      this.schedule();
    }

    /// What the module begins with.
    start() {
      const { component, s: props, env } = this.spec;
      return { component, props, env: placed(env), scope: this.scope, flow: this.flow };
    }

    told() { return told(); }

    /// The first view is as the server's markup, which knows no browser; from
    /// then on the module hears what this one is like, and each change.
    tellTraits() {
      if (this.ended) return;
      let last = "";
      const tell = () => {
        const now = this.told(), text = json(now);
        if (text === last) return;
        last = text;
        this.dispatch({ traits: now });
      };
      onTraits(this, tell);
      this.on("resize", tell, {}, globalThis);
      tell();
    }

    /// Whether the server's markup is another than the module's first view,
    /// from before its tasks run: a server has run those that were ready at
    /// once, if the component starts them there, and then it is as the view
    /// after a pump.
    other() { return !this.fresh && mismatch(this.root, this.latest.element); }

    /// `delay` > 0: after that long; 0: once the current job ends; < 0: as a
    /// task of its own, behind the input and rendering already queued — how
    /// the subtree goes on after a pass that left tasks ready (L3-F22). The
    /// module keeps one such resume outstanding until a pump reports it run
    /// (R2), so these never pile up behind each other.
    /** @param {number} delay */
    wake(delay) {
      if (delay > 0) this.later(() => this.schedule(), delay);
      else if (delay < 0) macrotask(() => { this.resumed = true; this.schedule(); });
      else this.schedule();
    }

    realize() {
      /** @type {{ element: any, rules: any, carets: any, focus?: [string, string | null] }} */
      const { element, rules, carets, focus } = this.latest ?? this.subtree.view(false);
      this.carets = new Map(carets);
      // Once this view is in the page.
      if (focus) queueMicrotask(() => this.goTo(...focus));
      this.latest = null;
      applySheet({ entries: () => rules || [] });
      return element;
    }

    /** @param {any} event */
    dispatch(event) { this.run(() => this.subtree.dispatch(event)); }

    render() {
      const resumed = this.resumed;
      this.resumed = false;
      this.subtree.pump(resumed);
      super.render();
      const delay = this.subtree.deadline();
      this.timer?.();
      if (delay >= 0) this.timer = this.later(() => this.schedule(), maxOf(0, delay));
    }
  }

  /// A WebAssembly subtree in a Web Worker: the page keeps its DOM and
  /// events, the worker its logic.
  class WorkerIsland extends WasmIsland {
    load() {
      return new Promise((resolve, reject) => {
        const worker = this.worker = new Worker(this.spec.worker, { type: "module" });
        this.hold(() => { worker.terminate(); /** @type {any} */ (resolve)(); });
        // Before the island is there the start fails, and later the island.
        /** @param {unknown} error */
        const failed = (error) => { reject(error); if (this.tree) this.fail(error); };
        this.worker.onerror = failed;
        /** @type {any} */
        this.sent = 0;
        let asked = false;
        this.worker.onmessage = (message) => {
          const data = message.data;
          if (data.type === "error") { failed(new Error(data.message)); return; }
          if (data.type === "wrote") { wrote(); return; }
          // A view from before the latest event would undo what the person
          // just did (a character typed): only the answer to the latest
          // counts.
          if (data.seen < this.sent) return;
          this.latest = data.view;
          if (this.tree) this.schedule();
          // Before the island says that it has drawn this one (`realize`).
          else if (!asked && this.other()) { asked = true; this.post({ type: "other" }); }
          else { this.attach(this.fresh); this.tellTraits(); /** @type {any} */ (resolve)(); }
        };
        this.post({ type: "init", url: local(this.spec.m).href, ...this.start() });
      });
    }

    /// Everything the worker is told has with it what the page alone knows,
    /// and may change: the request-forgery token, and the page's address.
    /** @this {any} @param {any} data */
    post(data) { this.worker.postMessage({ ...data, csrf: csrfToken(), page: location.href }); }

    /// A worker has neither of the two, whatever its page has.
    told() { return { ...super.told(), clipboard: false, storage: false }; }

    /** @this {any} */
    realize() {
      this.post({ type: "drawn" });
      return super.realize();
    }

    /** @this {any} @param {any} event */
    dispatch(event) { if (!this.ended) this.post({ type: "event", event, sequence: ++this.sent }); }

    render() {
      if (!this.latest) return;
      Island.prototype.render.call(this);
    }
  }

  /// A Web Worker's side of a `WorkerIsland` (the worker script calls it).
  function wasmWorker() {
    /** @type {any} */
    let subtree = null;
    /** @type {any} */
    let timer = null;
    let seen = 0;
    let woken = false;
    // Whether the view is another than the page was sent, and whether the page
    // has drawn that: a task that is always ready would otherwise send more
    // views than a page can take (L3-F22).
    let changed = true, drawn = true;
    // Nothing runs until the page has said whether the first view is as the
    // server's markup, and names begin with the view it takes.
    let held = true, first = true;
    const show = () => {
      if (!changed || !drawn) return;
      changed = drawn = false;
      self.postMessage({ type: "view", view: subtree.view(first), seen });
    };
    // `resumed`: the pump the module's resume asked for, reported so it may
    // ask for the next (R2).
    /** @param {boolean} resumed */
    const tick = (resumed) => {
      if (held) return;
      if (subtree.pump(resumed)) changed = true;
      show();
      const delay = subtree.deadline();
      clearTimeout(timer);
      if (delay >= 0) timer = setTimeout(() => tick(false), maxOf(0, delay));
    };
    // A resume (negative delay) is a task of its own and at most one is
    // outstanding; immediate wakes coalesce into the next tick. A delayed
    // wake has its own timer, so it never swallows an immediate one (S11).
    /** @param {unknown} error */
    const failed = (error) => self.postMessage({ type: "error", message: errorOf(error) });
    /** @param {number} delay */
    const wake = (delay) => {
      if (delay < 0) { macrotask(() => tick(true)); return; }
      if (delay > 0) { setTimeout(() => tick(false), delay); return; }
      if (woken) return;
      woken = true;
      setTimeout(() => { woken = false; tick(false); }, 0);
    };
    wrote = () => self.postMessage({ type: "wrote" });
    self.onmessage = async (message) => {
      const data = message.data;
      ({ page, csrf: config.csrf } = data);
      try {
        if (data.type === "init") {
          subtree = await loadSubtree(data.url, wake, failed);
          if (!subtree.init(data)) throw new Error(`the module has no component ${data.component}`);
          show();
        } else if (data.type === "drawn") {
          first = false;
          drawn = true;
          if (held) { held = false; tick(false); } else show();
        } else if (data.type === "event" || data.type === "other") {
          // An event, or the markup is "other" than the first view: answered at
          // once and always, for the page waits for this view.
          held = false;
          if (data.event) { seen = data.sequence; subtree.dispatch(data.event); }
          changed = drawn = true;
          tick(false);
        }
      } catch (error) {
        failed(error);
      }
    };
  }

  return { readLimited, serviceRequest, loadSubtree, macrotask, WasmIsland, WorkerIsland, wasmWorker };
};
