// The browser runtime's part that answers the inspection protocol (Milestone
// 44). A file of its own, beside `rn.js`, for no page needs it: the first
// question loads it (`inspect` in `rn.js`), in production too.
//
// It imports nothing: like a generated client module, it is called with the
// runtime's own namespace, so it tells of the islands that are on the page.

"use strict";

const { max } = Math;
/** @param {Element} element */
const rectOf = (element) => element.getBoundingClientRect();

/** @param {typeof import("./rn.js")} rn */
export default (rn) => {
  const { islands, census, caps, config, decoded, isText } = rn;

  /// Answers in the shapes a native backend's inspection server replies with:
  /// `hello`, `realized` (each framework element, its tag, and its rectangle in
  /// its parent's), `lifetimes` (the element census), and `capabilities` (what
  /// this browser offers, against the Web's capability and style tables).
  /** @param {any} request */
  async function inspect(request) {
    const kind = isText(request) ? request : request && request.request;
    const elements = () => islands.filter(Boolean).flatMap((island) =>
      [...document.querySelectorAll(`[id^="${island.scope}"]`)].map((element) => [island, element]));
    switch (kind) {
      case "hello":
        return { version: 1, backend: "web", windows: [0] };
      case "realized":
        return elements().map(([island, element]) => {
          const box = rectOf(element);
          const parent = element.parentElement ? rectOf(element.parentElement) : { left: 0, top: 0 };
          const key = element.id.slice(island.scope.length);
          return {
            node: key,
            key,
            host_type: `<${element.localName}>`,
            handle: element.id,
            rect: [box.left - parent.left, box.top - parent.top, box.width, box.height].map(Math.round),
          };
        });
      case "lifetimes": {
        const live = elements().length;
        return { created: max(census.created, live), destroyed: max(0, census.created - live), live, recent: [] };
      }
      case "capabilities": {
        const table = decoded(await (await fetch(`${config.assets}inspect.json`)).text());
        const effects = await caps();
        const advertised = new Set(table.document);
        for (const [effect, name] of table.effects) if (effects.includes(effect)) advertised.add(name);
        return {
          backend: "web",
          advertised: [...advertised].sort(),
          refused: table.all.filter((/** @type {string} */ name) => !advertised.has(name)).map((/** @type {unknown} */ what) => ({ what, why: "this browser does not offer it, or the web backend does not realize it" })),
          style: table.style,
          units: table.units,
          services: [],
        };
      }
      default:
        return { error: `the browser runtime does not answer \`${kind}\`` };
    }
  }

  return { inspect };
};
