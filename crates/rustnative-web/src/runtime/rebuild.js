// What a page of `rustnative dev web` hears of the builds (`/_rn/dev`). The
// runtime loads this only in such a page (`rn.js`, `development`).

let listening = false;

/// Has `reload` called when another build than the page's runs. A build that
/// failed shows its errors over the page until fixed.
/** @param {() => void} reload */
export function listen(reload) {
  if (listening) return;
  listening = true;
  const events = new EventSource("/_rn/dev");
  let connected = false;
  // Which build runs now is said with both, and the page says which it is of:
  // one may have ended before the page listened. If either does not say, a
  // reconnection means that the server was started again.
  const { rnBuild } = document.documentElement.dataset;
  for (const type of ["ready", "reload"]) {
    events.addEventListener(type, (/** @type {any} */ { data }) => {
      if (data && rnBuild?.startsWith("dev-") ? data !== rnBuild : connected || type === "reload") reload();
      connected = true;
    });
  }
  events.addEventListener("error", (/** @type {any} */ event) => {
    // One of the connection's own has no text.
    if (typeof event.data !== "string") return;
    let overlay = document.getElementById("rn-dev-overlay");
    if (!overlay) {
      overlay = document.createElement("pre");
      overlay.id = "rn-dev-overlay";
      overlay.setAttribute("role", "alert");
      Object.assign(overlay.style, { position: "fixed", inset: "0", margin: "0", padding: "24px", overflow: "auto", background: "rgba(20, 0, 0, 0.92)", color: "#ffd7d7", font: "14px/1.5 monospace", zIndex: "2147483647", whiteSpace: "pre-wrap" });
      document.body.appendChild(overlay);
    }
    overlay.textContent = `The build failed:

${event.data}`;
  });
}
