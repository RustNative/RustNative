// The framework's service worker (Web milestone I): offline pages, cached
// assets, server calls queued while offline, and updates the page applies
// when it is ready. The server writes the build's version, the assets to
// precache, and the pages to keep over the placeholders below; addresses
// are the application's own, below its prefix.

const worker = /** @type {ServiceWorkerGlobalScope} */ (/** @type {unknown} */ (self));
const VERSION = "__RN_VERSION__";
const PRECACHE = __RN_PRECACHE__;
const KEEP = __RN_KEEP__;
const OFFLINE = "__RN_OFFLINE__";
// The application's prefix: the worker is served at `{prefix}/_rn/sw.js`.
const BASE = worker.location.pathname.slice(0, -"/_rn/sw.js".length);
const ASSETS = `rn-assets-${VERSION}`;
const PAGES = `rn-pages-${VERSION}`;
// A queued call is dropped unsent after this many milliseconds
// (`rustnative_core::server_fn::DEFERRED_LIFETIME`); the server keeps its
// idempotency key longer (`rustnative_server::deferred::WINDOW`).
const LIFETIME = __RN_LIFETIME__;
const LIMIT = 100;
// How long a queued call may take to be answered before the queue goes on
// without it: twice the server's own deadline (`Security::handler_timeout`, a
// minute unless the application says otherwise). Giving up does the call no
// harm: the server runs it to its end all the same, and tells the next
// attempt, by its key, that it still runs or what became of it.
const PATIENCE = 120_000;

/// A queued call. `stale`: it is never sent again (`tellStale`).
/** @typedef {{ id?: any, url: string, headers: [string, string][], body: string, key: string, owner: string, at: number, expires: number, tries?: number, next?: number, stale?: true | "unknown" }} Call */

/// Whether a page may be kept for offline use: the server marks the pages
/// nothing personal shaped (`L7-F7`).
/** @param {Response} response */
function keepable(response) {
  return response.ok && response.headers.get("x-rn-offline") === "keep";
}

/// Keeps the start address and the precached pages where the navigation
/// fallback looks (`L7-F24`): each answer the server marks and `ours` takes,
/// asked right before it is kept.
/** @param {(response: Response, path: string) => boolean} ours @param {AbortSignal} [signal] */
async function keepPages(ours, signal) {
  for (const path of KEEP) {
    try {
      const response = await fetch(BASE + path, { credentials: "same-origin", signal });
      if (!keepable(response)) continue;
      const pages = await caches.open(PAGES);
      // Anew: a browser refuses one that was redirected as a page.
      if (ours(response, BASE + path)) await pages.put(BASE + path, new Response(response.body, response));
    } catch (_) { /* kept when it is next visited */ }
  }
}

worker.addEventListener("install", (event) => {
  // The new build waits until the page applies it (`rn:update`).
  event.waitUntil((async () => {
    // Pages found where nobody is known may be of somebody the browser has
    // forgotten: those of this install alone wait for the first person.
    const nobody = await store("meta", "readonly", (meta) => meta.get("owner")).then((owner) => owner === undefined, () => false);
    if (nobody) await caches.delete(PAGES);
    await (await caches.open(ASSETS)).addAll(PRECACHE.map((path) => BASE + path));
    // Whom they name: who is signed in now.
    /** @type {string[]} */
    const names = [];
    let last = "";
    await keepPages((response, path) => {
      const owner = response.headers.get("x-rn-owner");
      if (owner !== null) { names.push(owner); last = path; }
      return true;
    });
    if (!nobody) return;
    // Somebody else may have signed in since, by a page that is not the
    // worker's yet: who is there is asked once more. Pages that name anybody
    // else go, and all that name somebody if no answer comes. Without the note
    // they are fetched again for the first person who comes.
    const now = last && await fetch(last, { credentials: "same-origin" }).then((response) => response.headers.get("x-rn-owner"), () => null);
    if (names.some((owner) => owner !== now)) await caches.delete(PAGES);
    else await noteNobody(names).catch(() => { /* they go with the first person */ });
  })());
});

worker.addEventListener("activate", (event) => {
  event.waitUntil((async () => {
    for (const name of await caches.keys()) {
      if ((name.startsWith("rn-assets-") && name !== ASSETS) || (name.startsWith("rn-pages") && name !== PAGES)) await caches.delete(name);
    }
    await worker.clients.claim();
  })());
});

worker.addEventListener("message", (event) => {
  if (event.data === "rn:apply-update") worker.skipWaiting();
  if (event.data === "rn:replay") event.waitUntil(replay().then(() => refilled));
});

worker.addEventListener("sync", (/** @type {any} */ event) => {
  if (event.tag === "rn-calls") event.waitUntil(replay().then(() => refilled));
});

/// Whether a framework's file is kept for good. The file says so itself: one
/// that is `immutable` has its content's hash in its address, so its copy is
/// never an old one, and no list here has to know its name. The whole of it
/// only: a cache takes no part of one (`206`).
/** @param {Response} response */
function lasting(response) {
  const cache = response.headers.get("cache-control") ?? "";
  return response.status === 200 && /\bimmutable\b/.test(cache) && !/\b(private|no-store)\b/.test(cache);
}

/// The page kept for `request`, if it names whoever is known, or nobody: that
/// one is the same for everybody. Until a page came through the worker that is
/// who was there at the install. One that names another person is not only
/// theirs to see. Somebody may have come unheard of all the same: the mark at
/// its end has the runtime forget nothing that the browser holds for anybody
/// else (`owe` in `rn.js`).
/** @param {Request} request */
async function keptPage(request) {
  const page = await caches.match(request, { cacheName: PAGES });
  const owner = page?.headers.get("x-rn-owner") ?? null;
  if (owner === null) return page;
  /** @type {string[]} */
  const here = await store("meta", "readonly", (meta) => {
    const known = meta.get("owner"), note = meta.get("nobody");
    return { get result() { return known.result === undefined ? named(note.result) ?? [] : [known.result]; } };
  }).catch(() => []);
  if (!page || !here.includes(owner)) return undefined;
  const marked = new Response(new Blob([await page.blob(), '<template id="rn-kept"></template>']), page);
  marked.headers.delete("content-length");
  return marked;
}

/// Keeps `copy`, taken before the page reads the response: a body that is
/// read cannot be copied. What a full storage refuses is kept another time.
/** @param {string} name @param {Request} request @param {Response} copy */
async function put(name, request, copy) {
  try { await (await caches.open(name)).put(request, copy); } catch (_) { /* asked of the server again */ }
}

/// How often who is there has changed since this worker began.
let changes = 0;

worker.addEventListener("fetch", (event) => {
  const request = event.request, since = changes;
  const url = new URL(request.url);
  if (url.origin !== worker.location.origin || !url.pathname.startsWith(`${BASE}/`)) return;
  if (request.method === "POST" && url.pathname.startsWith(`${BASE}/_fn/`)) {
    event.respondWith(call(request, event));
    return;
  }
  // Also a page that a form's answer is, or that the runtime fetches (`go` in
  // `rn.js`), says who is there. It is not kept.
  if (request.mode === "navigate" ? request.method !== "GET" : request.method === "GET" && request.headers.get("accept") === "text/html") {
    event.respondWith(fetch(request).then(async (response) => {
      await owned(response, since);
      event.waitUntil(refilled);
      return response;
    }));
    return;
  }
  if (request.method !== "GET") return;
  // The framework's files, but for the stream of a development server.
  if (url.pathname.startsWith(`${BASE}/_rn/`) && request.mode !== "navigate" && request.headers.get("accept") !== "text/event-stream") {
    // What is kept is the file: precached, so of this build, or `lasting`. A
    // storage that fails is a cache without it. Images are answered and not
    // kept: an application shows any number of them.
    event.respondWith(caches.match(request, { cacheName: ASSETS }).catch(() => undefined).then((hit) => hit || fetch(request).then((response) => {
      if (lasting(response) && request.destination !== "image") event.waitUntil(put(ASSETS, request, response.clone()));
      return response;
    })));
    return;
  }
  if (request.mode === "navigate") {
    // Network first, so a page is never older than it needs to be; the
    // last copy, or the offline page, when there is no network. A storage
    // that fails is not that: the page the server sent is shown.
    event.respondWith((async () => {
      let response;
      try {
        response = await fetch(request);
      } catch (_) {
        return (await keptPage(request))
          || (await caches.match(BASE + OFFLINE, { cacheName: ASSETS }))
          || Response.error();
      }
      const known = await owned(response, since);
      event.waitUntil(refilled);
      if (known && keepable(response)) event.waitUntil(put(PAGES, request, response.clone()));
      return response;
    })());
  }
});

// ------------------------------------------------ calls made offline ----

/** @returns {Promise<IDBDatabase>} */
function database() {
  return new Promise((resolve, reject) => {
    const open = indexedDB.open("rn-sw", 2);
    open.onupgradeneeded = (event) => {
      const db = open.result;
      // Calls queued by an earlier worker carry no key, owner, or expiry:
      // they are dropped rather than replayed (`L7-F6`).
      if (event.oldVersion < 2 && db.objectStoreNames.contains("calls")) db.deleteObjectStore("calls");
      db.createObjectStore("calls", { keyPath: "id", autoIncrement: true });
      db.createObjectStore("meta");
    };
    open.onsuccess = () => resolve(open.result);
    open.onerror = () => reject(open.error);
  });
}

/** @param {string} name @param {IDBTransactionMode} mode @param {(all: IDBObjectStore) => any} act @returns {Promise<any>} */
async function store(name, mode, act) {
  const db = await database();
  try {
    return await new Promise((resolve, reject) => {
      const transaction = db.transaction(name, mode);
      const result = act(transaction.objectStore(name));
      transaction.oncomplete = () => resolve(result ? result.result : undefined);
      // After an error too, and alone when the storage is full.
      transaction.onabort = () => reject(transaction.error);
    });
  } finally {
    db.close();
  }
}

/// Writes `call` back to the queue only if it is still there (an owner
/// change may have dropped it during its fetch): the check and the write
/// are one transaction, so a drop cannot land between them. Whether it was.
/** @param {Call} call */
async function putBack(call) {
  return store("calls", "readwrite", (calls) => {
    let kept = false;
    const found = calls.get(call.id);
    found.onsuccess = () => {
      if (found.result) {
        kept = true;
        calls.put(call);
      }
    };
    return { get result() { return kept; } };
  });
}

/// Notes the owner the server named on `response` (who is signed in).
/// When it changes, the pages kept for the previous owner and the calls
/// queued under any other owner are dropped: signing out clears both. The
/// pages kept at install are then fetched again (`refill`). The first owner
/// after an install is no change (`firstOwner`).
/// Whether it could: a storage that fails takes no answer from the page, but
/// nothing may be kept then, for nobody can say whose it is, and the pages
/// kept before are dropped. If somebody else came after the request began,
/// `since` so many changes, nobody can tell whether this answer is older or
/// newer than that one's: a page fetched ahead names whoever was there then.
/// The start page is asked who is there now, and its answer goes; without one
/// it is as with a storage that fails.
/** @param {Response} response @param {number} since @returns {Promise<boolean>} */
async function owned(response, since) {
  const owner = response.headers.get("x-rn-owner");
  if (owner === null) return true;
  try {
    if (await own(owner, since)) return true;
    const now = changes;
    const start = await fetch(BASE + KEEP[0], { credentials: "same-origin", signal: AbortSignal.timeout(5000) });
    const there = start.headers.get("x-rn-owner");
    if (there === null) throw new Error("the start page names nobody");
    return await owned(start, now) && there === owner;
  } catch (_) {
    await dropPages().catch(() => false);
    return false;
  }
}

/// Notes that nobody is known yet and the pages kept are the install's own,
/// if that is still so, with whom they name. The note is this build's: an
/// earlier worker's pages are not meant.
/** @param {string[]} names */
function noteNobody(names) {
  return store("meta", "readwrite", (meta) => {
    const known = meta.get("owner");
    known.onsuccess = () => { if (known.result === undefined) meta.put([VERSION, ...names], "nobody"); };
    return null;
  });
}

/// Whom the pages of this build's install name, by its note; `null` without one.
/** @param {unknown} note @returns {string[] | null} */
function named(note) {
  return Array.isArray(note) && note[0] === VERSION ? note.slice(1) : null;
}

/// Whether `owner` is the first person since the install, and the pages kept
/// then name nobody else: somebody may have signed in since. That person is
/// noted in the same transaction: of two at once only one is the first.
/// Without the install's note nobody is: whose the pages are is not known.
/** @param {string} owner @returns {Promise<boolean>} */
function firstOwner(owner) {
  return store("meta", "readwrite", (meta) => {
    let first = false;
    const known = meta.get("owner"), note = meta.get("nobody");
    note.onsuccess = () => {
      // Or was by now, in another page.
      first = known.result === owner || (known.result === undefined && (named(note.result)?.every((it) => it === owner) ?? false));
      if (first) meta.put(owner, "owner");
      meta.delete("nobody");
    };
    return { get result() { return first; } };
  });
}

/// The fetches for the last person who came, and when they are over. They
/// hold up nothing: whoever has an event keeps the worker awake for them.
let round = new AbortController();
let refilled = Promise.resolve();

/// Drops the kept pages, and what is still on its way for whose they were.
function dropPages() {
  round.abort();
  return caches.delete(PAGES);
}

/// Gets the pages kept at install again, for the person who came. An answer
/// is kept only while that person is the last who came, and if it names
/// nobody else: the browser may have the next one's cookies by then. One that
/// names nobody is the same for everybody.
/** @param {string} owner */
function refill(owner) {
  round = new AbortController();
  const { signal } = round;
  refilled = keepPages((response) => !signal.aborted && (response.headers.get("x-rn-owner") ?? owner) === owner, signal);
}

/// One change after another, in the order their answers came: of two pages
/// that load at once with the same person, the second finds the person known.
/// One that a storage holds up holds up those behind it for five seconds and
/// not for good.
let owning = Promise.resolve();
/** @param {string} owner @param {number} since */
function own(owner, since) {
  const changed = owning.then(() => change(owner, since));
  let late = 0;
  owning = Promise.race([changed, new Promise((over) => { late = setTimeout(over, 5000); })])
    .catch(() => { /* `owned` hears of it */ }).then(() => clearTimeout(late));
  return changed;
}

/// Whether `owner` is who is there; not if somebody else came `since`.
/** @param {string} owner @param {number} since */
async function change(owner, since) {
  if (await store("meta", "readonly", (meta) => meta.get("owner")) === owner) return true;
  if (since < changes) return false;
  changes += 1;
  // The pages kept at install stay for the first person (`L7-F24`).
  if (await firstOwner(owner)) return true;
  await dropPages();
  await store("calls", "readwrite", (calls) => {
    const cursor = calls.openCursor();
    cursor.onsuccess = () => {
      const at = cursor.result;
      if (!at) return;
      if (at.value.owner !== owner) at.delete();
      at.continue();
    };
    return null;
  });
  await store("meta", "readwrite", (meta) => meta.put(owner, "owner"));
  refill(owner);
  return true;
}

/** @param {number} status @param {string} error @param {boolean} queued */
function answer(status, error, queued) {
  /** @type {Record<string, string>} */
  const headers = { "content-type": "application/json" };
  if (queued) headers["x-rn-queued"] = "1";
  return new Response(JSON.stringify({ error }), { status, headers });
}

/// A server call: through to the server, or, with no network, kept and
/// answered `503` with a note that it will be delivered. A call the server
/// answers "still running" (`409` with `Retry-After`: an earlier attempt
/// of it, whose answer was lost — the browser may send a call again by
/// itself after a reset — runs now, and may yet fail) is kept the same
/// way. A call is kept only with its idempotency key, under the owner
/// known now, and while fewer than `LIMIT` wait; otherwise it is answered
/// `503` unqueued. Any other answer that came is handed back, whatever the
/// storage does: the call may have run.
/** @param {Request} request @param {ExtendableEvent} event */
async function call(request, event) {
  const copy = request.clone(), since = changes;
  let response = null;
  try { response = await fetch(request); } catch (_) { /* no network */ }
  if (response !== null) {
    const known = await owned(response, since);
    event.waitUntil(refilled);
    if (!known || response.status !== 409 || !response.headers.has("retry-after")) return response;
  }
  try { return await keep(copy, response); } catch (_) { return response ?? unsent(); }
}

function unsent() { return answer(503, "offline: the call was not sent", false); }

/// Keeps `copy` to deliver later (`replay`); `response` is the server's
/// "not yet", or `null` with no network.
/** @param {Request} copy @param {Response | null} response */
async function keep(copy, response) {
  const key = copy.headers.get("idempotency-key");
  const owner = await store("meta", "readonly", (meta) => meta.get("owner"));
  const waiting = await store("calls", "readonly", (calls) => calls.count());
  if (key === null || owner === undefined || waiting >= LIMIT) {
    return response ?? unsent();
  }
  const headers = [...copy.headers].filter(([name]) => name !== "x-rn-owner");
  headers.push(["x-rn-owner", owner]);
  const now = Date.now();
  /** @type {Call} */
  const saved = { url: copy.url, headers, body: await copy.text(), key, owner, at: now, expires: now + LIFETIME };
  // Not yet: the running attempt ends first.
  if (response !== null) { saved.tries = 1; saved.next = now + 5000; }
  await store("calls", "readwrite", (calls) => calls.add(saved));
  // Without a page's word too: an answer can be lost while the network stays.
  later(5000);
  return response === null
    ? answer(503, "offline: the call is queued and will be delivered when the network is back", true)
    : answer(503, "the call is queued: an earlier attempt of it still runs", true);
}

/** @type {Promise<void> | null} */
let replaying = null;
/// Replays in a row that found no network: the next try waits longer.
let unreachable = 0;

/// Tells every open page about the call `saved` (a `type` event, its address
/// and body), then removes it. With no page open it stays.
/** @param {string} type @param {Call} saved */
async function tell(type, saved) {
  const pages = await worker.clients.matchAll({ type: "window" });
  if (pages.length === 0) return;
  for (const page of pages) page.postMessage({ type, url: saved.url, body: saved.body });
  await store("calls", "readwrite", (all) => all.delete(saved.id));
}

/// Tells the pages about each call that is marked: made for an earlier build
/// (`stale: true`, `rn:stale-calls`), or with an outcome nobody knows
/// (`stale: "unknown"`, `rn:unknown-calls`). With no page open the calls
/// wait, marked, for the next page: a page asks when it starts
/// (`rn:replay`). A marked call is never sent again, and never dropped for
/// its age before a page is told.
async function tellStale() {
  /** @type {Call[]} */
  const calls = await store("calls", "readonly", (all) => all.getAll());
  for (const saved of calls.filter((call) => call.stale)) {
    await tell(saved.stale === "unknown" ? "rn:unknown-calls" : "rn:stale-calls", saved);
  }
}

/// Whether `response` is the server's record of an earlier attempt
/// (`rustnative_server::deferred`), not a new answer.
/** @param {Response} response */
function replayed(response) {
  return response.headers.has("x-rn-replayed");
}

/// Whether `response` says the call has not run yet and may later: the
/// server is busy or failing (`408`, `425`, `429`, `5xx`: the call's key is
/// free again, or the next attempt is told what became of it), or an
/// earlier attempt of it is still running (`409` with `Retry-After`: that
/// run may yet fail and release the key).
/** @param {Response} response */
function notYet(response) {
  if (replayed(response)) return false;
  return [408, 425, 429].includes(response.status) || response.status >= 500
    || (response.status === 409 && response.headers.has("retry-after"));
}

/// Whether `response` says that the call was tried before and nobody knows
/// whether it took effect: its first answer (`x-rn-first-status`) was a
/// `5xx`, or it was cut short (`interrupted`), or an older server does not
/// say. It is not sent again: a server that has forgotten the key by then
/// would run it a second time.
/** @param {Response} response */
function unknown(response) {
  if (!replayed(response)) return false;
  return response.status >= 500 || (response.status === 409
    && !/^[234]\d\d$/.test(response.headers.get("x-rn-first-status") ?? ""));
}

/// Whether `response` refuses the call as made for another build (`409`
/// "version"): it never runs, however often it is sent.
/** @param {Response} response */
async function stale(response) {
  if (response.status !== 409) return false;
  const body = await response.text();
  try { return JSON.parse(body).error === "version"; } catch (_) { return false; }
}

/// The one timer that tries the queue again, and when: a timer for each call
/// kept would ask as many times as often.
/** @type {number | undefined} */
let timer;
let due = Infinity;

/// Asks to be woken to try the queue again, after `delay` or before. A
/// browser may stop a worker that has nothing to do, and its timer with it:
/// then Background Sync asks, where there is one, or the next page.
/** @param {number} delay */
function later(delay) {
  worker.registration.sync?.register("rn-calls").catch(() => {});
  const at = Date.now() + Math.max(delay, 1000);
  // A timer stands still while the machine sleeps: one that is overdue says
  // nothing about when it fires.
  if (at >= due && due >= Date.now()) return;
  clearTimeout(timer);
  due = at;
  timer = setTimeout(() => {
    due = Infinity;
    // A replay that runs may not have seen the call this was set for.
    if (replaying) later(5000); else replay().catch(() => {});
  }, at - Date.now());
}

/// Delivers the queued calls, oldest first, in order. A call is removed
/// once the server has given it a definite answer: it ran (or had run: a
/// repeat is answered from the server's record), or it was refused —
/// queued under another owner, or another `4xx`. A call made for an earlier
/// build (`stale`) never runs, and one whose outcome is unknown (`unknown`)
/// may have: each is marked as soon as its answer is read, so that no later
/// replay sends it, and the calls after it go on; it is removed once the
/// pages have been told (`tellStale`). A call is kept, and tried again after a
/// growing delay, when the network is not there or the server answers
/// "not yet" (`notYet`), or nothing within `PATIENCE`; while it waits, the
/// calls after it wait too, so they keep their order. A call is dropped unsent once it has expired.
function replay() {
  replaying ??= (async () => {
    clearTimeout(timer);
    due = Infinity;
    let wait = 0, failed = true;
    try {
      /** @type {Call[]} */
      const calls = await store("calls", "readonly", (all) => all.getAll());
      for (const saved of calls) {
        if (saved.stale) continue;
        const now = Date.now();
        if (!(saved.expires > now)) {
          await store("calls", "readwrite", (all) => all.delete(saved.id));
          continue;
        }
        if (saved.next && saved.next > now) { wait = saved.next - now; break; }
        let response, old;
        const since = changes;
        try {
          response = await fetch(saved.url, { method: "POST", headers: saved.headers, body: saved.body, credentials: "same-origin", signal: AbortSignal.timeout(PATIENCE) });
          old = await stale(response);
        } catch (_) {
          // No network after all (an `online` event can come before it
          // works), or no answer, or half of one: tried again after a growing delay, or sooner when the
          // page or Background Sync asks.
          unreachable += 1;
          wait = Math.min(2 ** (unreachable - 1) * 5000, 60 * 60 * 1000);
          break;
        }
        unreachable = 0;
        await owned(response, since);
        if (notYet(response)) {
          const tries = (saved.tries || 0) + 1;
          const delay = Math.min(2 ** (tries - 1) * 5000, 60 * 60 * 1000);
          if (await putBack({ ...saved, tries, next: Date.now() + delay })) wait = delay;
          break;
        }
        if (old) {
          await putBack({ ...saved, stale: true });
        } else if (unknown(response)) {
          await putBack({ ...saved, stale: "unknown" });
        } else {
          await store("calls", "readwrite", (all) => all.delete(saved.id));
        }
      }
      await tellStale();
      failed = false;
    } finally {
      replaying = null;
      // Also when the storage failed: the timer is gone, and calls may wait.
      if (failed) wait = Math.max(wait, 60_000);
      if (wait > 0) later(wait);
    }
  })();
  return replaying;
}
