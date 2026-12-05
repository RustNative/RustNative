// The framework's service worker (Web milestone I): offline pages, cached
// assets, server calls queued while offline, and updates the page applies
// when it is ready. The server writes the build's version, the assets to
// precache, and the pages to keep over the placeholders below; addresses
// are the application's own, below its prefix.

const VERSION = "__RN_VERSION__";
const PRECACHE = __RN_PRECACHE__;
const KEEP = __RN_KEEP__;
const OFFLINE = "__RN_OFFLINE__";
// The application's prefix: the worker is served at `{prefix}/_rn/sw.js`.
const BASE = self.location.pathname.slice(0, -"/_rn/sw.js".length);
const ASSETS = `rn-assets-${VERSION}`;
const PAGES = `rn-pages-${VERSION}`;
// A queued call is dropped unsent after a day: the server remembers its
// idempotency key for two (`rustnative_server::deferred`).
const LIFETIME = 24 * 60 * 60 * 1000;
const LIMIT = 100;

/// Whether a page may be kept for offline use: the server marks the pages
/// nothing personal shaped (`L7-F7`).
function keepable(response) {
  return response.ok && response.headers.get("x-rn-offline") === "keep";
}

self.addEventListener("install", (event) => {
  // The new build waits until the page applies it (`rn:update`).
  event.waitUntil((async () => {
    await (await caches.open(ASSETS)).addAll(PRECACHE.map((path) => BASE + path));
    // The start address and the precached pages, where the navigation
    // fallback looks (`L7-F24`).
    const pages = await caches.open(PAGES);
    for (const path of KEEP) {
      try {
        const response = await fetch(BASE + path, { credentials: "same-origin" });
        if (keepable(response)) await pages.put(BASE + path, response);
      } catch (_) { /* kept when it is next visited */ }
    }
  })());
});

self.addEventListener("activate", (event) => {
  event.waitUntil((async () => {
    for (const name of await caches.keys()) {
      if ((name.startsWith("rn-assets-") && name !== ASSETS) || (name.startsWith("rn-pages") && name !== PAGES)) await caches.delete(name);
    }
    await self.clients.claim();
  })());
});

self.addEventListener("message", (event) => {
  if (event.data === "rn:apply-update") self.skipWaiting();
  if (event.data === "rn:replay") event.waitUntil(replay());
});

self.addEventListener("sync", (event) => {
  if (event.tag === "rn-calls") event.waitUntil(replay());
});

function isAsset(url) {
  // Hashed, immutable: the runtime, client modules, the worker script.
  return url.pathname.startsWith(`${BASE}/_rn/`) && /^(rn\.|m\/|worker\.)/.test(url.pathname.slice(BASE.length + 5));
}

self.addEventListener("fetch", (event) => {
  const request = event.request;
  const url = new URL(request.url);
  if (url.origin !== self.location.origin || !url.pathname.startsWith(`${BASE}/`)) return;
  if (request.method === "POST" && url.pathname.startsWith(`${BASE}/_fn/`)) {
    event.respondWith(call(request));
    return;
  }
  if (request.method !== "GET") return;
  if (isAsset(url)) {
    event.respondWith(caches.match(request, { cacheName: ASSETS }).then((hit) => hit || fetch(request).then((response) => {
      if (response.ok) caches.open(ASSETS).then((cache) => cache.put(request, response.clone()));
      return response;
    })));
    return;
  }
  if (request.mode === "navigate") {
    // Network first, so a page is never older than it needs to be; the
    // last copy, or the offline page, when there is no network.
    event.respondWith((async () => {
      try {
        const response = await fetch(request);
        await owned(response);
        if (keepable(response)) await (await caches.open(PAGES)).put(request, response.clone());
        return response;
      } catch (_) {
        return (await caches.match(request, { cacheName: PAGES }))
          || (await caches.match(BASE + OFFLINE, { cacheName: ASSETS }))
          || Response.error();
      }
    })());
  }
});

// ------------------------------------------------ calls made offline ----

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

async function store(name, mode, act) {
  const db = await database();
  try {
    return await new Promise((resolve, reject) => {
      const transaction = db.transaction(name, mode);
      const result = act(transaction.objectStore(name));
      transaction.oncomplete = () => resolve(result ? result.result : undefined);
      transaction.onerror = () => reject(transaction.error);
    });
  } finally {
    db.close();
  }
}

/// Notes the owner the server named on `response` (who is signed in).
/// When it changes, the pages kept for the previous owner and the calls
/// queued under any other owner are dropped: signing out clears both.
async function owned(response) {
  const owner = response.headers.get("x-rn-owner");
  if (owner === null) return;
  if (await store("meta", "readonly", (meta) => meta.get("owner")) === owner) return;
  await caches.delete(PAGES);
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
}

function answer(status, error, queued) {
  const headers = { "content-type": "application/json" };
  if (queued) headers["x-rn-queued"] = "1";
  return new Response(JSON.stringify({ error }), { status, headers });
}

/// A server call: through to the server, or, with no network, kept and
/// answered `503` with a note that it will be delivered. A call is kept
/// only with its idempotency key, under the owner known now, and while
/// fewer than `LIMIT` wait; otherwise it is answered `503` unqueued.
async function call(request) {
  const copy = request.clone();
  try {
    const response = await fetch(request);
    await owned(response);
    return response;
  } catch (_) {
    const key = copy.headers.get("idempotency-key");
    const owner = await store("meta", "readonly", (meta) => meta.get("owner"));
    const waiting = await store("calls", "readonly", (calls) => calls.count());
    if (key === null || owner === undefined || waiting >= LIMIT) {
      return answer(503, "offline: the call was not sent", false);
    }
    const headers = [...copy.headers].filter(([name]) => name !== "x-rn-owner");
    headers.push(["x-rn-owner", owner]);
    const now = Date.now();
    const saved = { url: copy.url, headers, body: await copy.text(), key, owner, at: now, expires: now + LIFETIME };
    await store("calls", "readwrite", (calls) => calls.add(saved));
    try { await self.registration.sync.register("rn-calls"); } catch (_) { /* no Background Sync: the page asks when it is online */ }
    return answer(503, "offline: the call is queued and will be delivered when the network is back", true);
  }
}

let replaying = null;

/// Delivers the queued calls, oldest first: a call is removed when the
/// server has answered it (whatever the answer — a repeat of a call that
/// already ran is answered from the server's record of it, and one queued
/// under another owner is refused unrun), kept when the network is still
/// not there, and dropped unsent once it has expired.
function replay() {
  replaying ??= (async () => {
    try {
      const calls = await store("calls", "readonly", (all) => all.getAll());
      for (const saved of calls) {
        if (!(saved.expires > Date.now())) {
          await store("calls", "readwrite", (all) => all.delete(saved.id));
          continue;
        }
        let response;
        try {
          response = await fetch(saved.url, { method: "POST", headers: saved.headers, body: saved.body, credentials: "same-origin" });
        } catch (_) {
          return;
        }
        await store("calls", "readwrite", (all) => all.delete(saved.id));
        await owned(response);
      }
    } finally {
      replaying = null;
    }
  })();
  return replaying;
}
