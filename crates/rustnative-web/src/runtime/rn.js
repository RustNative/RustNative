// Rust Native's browser runtime (PLAN.md Web milestones A, D, F, G, H).
//
// One fixed module the framework ships, never generated. It has four parts:
//
//   1. the client subset's semantics: integers that overflow as Rust's do,
//      Rust's float and string formatting, UTF-8 lengths, code-point order;
//   2. the realizer: a node as generated client code builds it, turned into
//      the element the server would have written — the same classes, the
//      same attributes, in the same order (a mirror of rustnative_web::dom
//      and ::css, held equal by crates/rustnative-web/tests/runtime.rs);
//   3. the DOM: creating and patching elements keyed by framework key,
//      preserving focus, selection, and scroll;
//   4. islands: attaching generated modules to server-rendered markup,
//      delivering browser events as framework events, batching renders into
//      one per microtask, and carrying out effects.
//
// Nothing here runs at import: the page's bootstrap calls `start()`.

"use strict";

const { abs, floor, fround, imul, max: maxOf, min: minOf, tan, trunc } = Math;
/** @param {string} id @returns {any} */
const byId = (id) => document.getElementById(id);
/** @param {Element} element */
const rectOf = (element) => element.getBoundingClientRect();
/// Whether the browser has the global `name`.
/** @param {string} name */
const has = (name) => name in globalThis;
const json = JSON.stringify;
/** @type {(value: any) => value is string} */
const isText = (value) => typeof value === "string";
/// The whole address of `url` on this page.
/** @param {string} url */
export const local = (url) => new URL(url, location.href);
/** @param {string} url */
const fetchPage = (url) => fetch(url, { headers: { accept: "text/html" }, credentials: "same-origin" });
/// Which modifier keys `event` says are held.
/** @param {any} event */
const modifiersOf = ({ shiftKey: shift, ctrlKey: ctrl, altKey: alt, metaKey: meta }) => ({ shift, ctrl, alt, meta });

// ------------------------------------------------- where a subtree is --

/// The media queries of what the person's system is set to, by the names the
/// other side of a subtree reads (`WireTraits`, rustnative-core's
/// `wire/place.rs`).
const MEDIA = {
  dark: "(prefers-color-scheme: dark)",
  reduced: "(prefers-reduced-motion: reduce)",
  contrast: "(prefers-contrast: more), (forced-colors: active)",
  coarse: "(pointer: coarse)",
};
export const traits = () => ({ ...Object.fromEntries(Object.entries(MEDIA).map(([name, query]) => [name, matchMedia(query).matches])), width: innerWidth });
/// Calls `tell` when one of them changes, until `island` ends.
/** @param {Host} island @param {() => void} tell */
export const onTraits = (island, tell) => { for (const query of Object.values(MEDIA)) island.on("change", tell, {}, matchMedia(query)); };
/// What the other side of a subtree begins with (`WirePlace`): `env`, what the
/// server said of its place on the page, goes on unread, with the platform the
/// browser says it runs on.
/** @param {any} env */
export function placed(env) {
  const browser = /** @type {any} */ (navigator);
  return { ...env, platform: browser.userAgentData?.platform || browser.platform || "" };
}

// ---------------------------------------------------------------- hash --

/** @param {string} text */
export function cyrb53(text) {
  let h1 = 0xdeadbeef, h2 = 0x41c6ce57;
  for (let i = 0; i < text.length; i++) {
    const ch = text.charCodeAt(i);
    h1 = imul(h1 ^ ch, 2654435761);
    h2 = imul(h2 ^ ch, 1597334677);
  }
  h1 = imul(h1 ^ (h1 >>> 16), 2246822507);
  h1 ^= imul(h2 ^ (h2 >>> 13), 3266489909);
  h2 = imul(h2 ^ (h2 >>> 16), 2246822507);
  h2 ^= imul(h1 ^ (h1 >>> 13), 3266489909);
  return 4294967296 * (2097151 & h2) + (h1 >>> 0);
}

/** @param {string} prefix @param {string} text */
export function className(prefix, text) {
  return prefix + cyrb53(text).toString(36);
}

// ------------------------------------------------------- integers ----

export const MAX_SAFE = 9007199254740991;

/// A panic in client logic: the error Rust raises for the same operation.
export class Panic extends Error {
  /** @param {any} message */
  constructor(message) { super(message); this.name = "Panic"; }
}

/** @param {unknown} message */
export function panic(message) { throw new Panic(message); }

/** @type {Record<string, any>} */
const RANGES = {
  i8: [-128, 127], i16: [-32768, 32767], i32: [-2147483648, 2147483647],
  u8: [0, 255], u16: [0, 65535], u32: [0, 4294967295],
  i64: [-MAX_SAFE, MAX_SAFE], isize: [-MAX_SAFE, MAX_SAFE],
  u64: [0, MAX_SAFE], usize: [0, MAX_SAFE],
};
// `isize` and `usize` have 64, as on the server.
const bitsOf = (/** @type {string} */ kind) => Number(kind.slice(1)) || 64;
const signed = (/** @type {string} */ kind) => kind[0] === "i";

/** @param {any} value @param {string} kind @param {string} operation */
function inRange(value, kind, operation) {
  const range = RANGES[kind];
  if (!(value >= range[0] && value <= range[1])) panic(`attempt to ${operation} with overflow`);
  // Never -0.
  return value + 0;
}

/** @param {any} a @param {unknown} b @param {string} kind */
export function add(a, b, kind) { return inRange(a + b, kind, "add"); }
/** @param {any} a @param {any} b @param {string} kind */
export function sub(a, b, kind) { return inRange(a - b, kind, "subtract"); }
/** @param {any} a @param {any} b @param {string} kind */
export function mul(a, b, kind) {
  const product = a * b;
  if (abs(product) > MAX_SAFE) panic("attempt to multiply with overflow");
  return inRange(product, kind, "multiply");
}
/** @param {any} a @param {any} b @param {string} kind */
export function div(a, b, kind) {
  if (b === 0) panic("attempt to divide by zero");
  if (abs(a) > 2147483647 || abs(b) > 2147483647) {
    return inRange(Number(BigInt(a) / BigInt(b)), kind, "divide");
  }
  return inRange(trunc(a / b), kind, "divide");
}
/** @param {any} a @param {any} b @param {string} kind */
export function rem(a, b, kind) {
  if (b === 0) panic("attempt to calculate the remainder with a divisor of zero");
  // The least number held here is the least of its type only below 64 bits.
  if (b === -1 && a === RANGES[kind][0] && bitsOf(kind) < 64) panic("attempt to calculate the remainder with overflow");
  return (a % b) + 0;
}
/** @param {any} a @param {string} kind */
export function neg(a, kind) { return inRange(-a, kind, "negate"); }

/// `value as kind` for an integer target, from the source type the
/// translator knows (`from`: "int", "float", "bool", or "char"); never
/// guessed from the value, since a whole-number float is still a float
/// (L7-F28). From an integer, Rust's wrapping cast; from a float, its
/// saturating one (NaN is zero). Either way a result beyond ±(2^53 − 1) is
/// an overflow, as `rt::cast` and `rt::cast_float` make it in Rust.
/** @type {Record<string, any>} */
const FULL = {
  i64: [-(2n ** 63n), 2n ** 63n - 1n], isize: [-(2n ** 63n), 2n ** 63n - 1n],
  u64: [0n, 2n ** 64n - 1n], usize: [0n, 2n ** 64n - 1n],
};
/** @param {any} value @param {string} kind @param {unknown} from */
export function castInt(value, kind, from) {
  const bits = bitsOf(kind);
  /** @type {any} */
  let result;
  if (from === "float") {
    if (Number.isNaN(value)) return 0;
    if (bits === 64) {
      const [min, max] = FULL[kind];
      const truncated = Number.isFinite(value) ? BigInt(trunc(value)) : value > 0 ? max : min;
      result = Number(truncated < min ? min : truncated > max ? max : truncated);
    } else {
      const range = RANGES[kind];
      result = minOf(range[1], maxOf(range[0], trunc(value)));
    }
  } else {
    if (from === "bool") value = value ? 1 : 0;
    else if (from === "char") value = value.codePointAt(0);
    const wide = BigInt(value);
    result = Number(signed(kind) ? BigInt.asIntN(bits, wide) : BigInt.asUintN(bits, wide));
  }
  if (abs(result) > MAX_SAFE) panic("attempt to cast with overflow");
  return result + 0;
}

/** @param {any} value @param {string} kind */
export function castFloat(value, kind) {
  if (typeof value === "boolean") value = value ? 1 : 0;
  return kind === "f32" ? fround(value) : value;
}

/** @param {any} value */
export function charFromU8(value) { return String.fromCodePoint(value); }

// ---------------------------------------------------- formatting ----

/// A float as Rust's `Display` writes it: the shortest digits that read
/// back to the same value, never in exponent form.
/** @param {any} value @param {string} kind */
export function float(value, kind) {
  if (Number.isNaN(value)) return "NaN";
  if (value === Infinity) return "inf";
  if (value === -Infinity) return "-inf";
  if (value === 0) return Object.is(value, -0) ? "-0" : "0";
  /** @type {any} */
  let text;
  if (kind === "f32") {
    // At a power of two the interval above is twice as wide as below, so
    // where the nearest decimal of a length lies below and does not read
    // back, the next one up may. Elsewhere it is farther than the nearest.
    const magnitude = abs(value);
    const power = magnitude === 2 ** Math.round(Math.log2(magnitude));
    for (let precision = 1; precision <= 9; precision++) {
      text = value.toPrecision(precision);
      if (fround(Number(text)) === value) break;
      if (power && abs(Number(text)) < magnitude) {
        const [digits, exponent] = abs(Number(text)).toExponential(precision - 1).replace(".", "").split("e");
        const up = `${value < 0 ? "-" : ""}${Number(digits) + 1}e${Number(exponent) - precision + 1}`;
        if (fround(Number(up)) === value) { text = up; break; }
      }
    }
    text = String(Number(text));
  } else {
    text = String(value);
    // Where two shortest forms are equally near, JavaScript takes the even
    // one and Rust the one away from zero, as `toPrecision` does. A tie is
    // m / 2^s whose exact decimal has 17 or 18 digits (so s <= 25), written
    // in 16 or 17 digits; JavaScript has then picked an even last digit.
    if (!Number.isInteger(value) && abs(value) >= 2 ** -25) {
      const digits = text.replace(/e.*|\D/g, "").replace(/^0+|0+$/g, "");
      if (digits.length >= 16 && digits.charCodeAt(digits.length - 1) % 2 === 0) {
        const away = value.toPrecision(digits.length);
        if (Number(away) === value) text = away;
      }
    }
  }
  return positional(text);
}

/** @param {string} text */
function positional(text) {
  const match = /^(-?)(\d+)(?:\.(\d+))?e([+-]\d+)$/.exec(text);
  if (!match) return text;
  const [, sign, whole, fraction = "", exponentText] = match;
  const exponent = Number(exponentText);
  const digits = whole + fraction;
  const point = whole.length + exponent;
  /** @type {any} */
  let out;
  if (point <= 0) out = "0." + "0".repeat(-point) + digits;
  else if (point >= digits.length) out = digits + "0".repeat(point - digits.length);
  else out = digits.slice(0, point) + "." + digits.slice(point);
  out = out.replace(/^0+(?=\d)/, "");
  if (out.includes(".")) out = out.replace(/\.?0+$/, "");
  return sign + out;
}

/// A float with `precision` decimals, rounded half to even on its exact
/// binary value, as Rust's `{:.N}` does.
/** @param {any} value @param {number} precision */
export function fixed(value, precision) {
  if (Number.isNaN(value)) return "NaN";
  if (!Number.isFinite(value)) return value > 0 ? "inf" : "-inf";
  const negative = value < 0 || Object.is(value, -0);
  const view = new DataView(new ArrayBuffer(8));
  view.setFloat64(0, abs(value));
  const bits = view.getBigUint64(0);
  const exponentBits = Number((bits >> 52n) & 0x7ffn);
  let mantissa = bits & 0xfffffffffffffn;
  /** @type {any} */
  let exponent;
  if (exponentBits === 0) { exponent = -1074; } else { mantissa |= 1n << 52n; exponent = exponentBits - 1075; }
  // value = mantissa * 2^exponent; scaled = value * 10^precision.
  let numerator = mantissa * 10n ** BigInt(precision);
  let denominator = 1n;
  if (exponent >= 0) numerator <<= BigInt(exponent); else denominator <<= BigInt(-exponent);
  let quotient = numerator / denominator;
  const remainder = numerator % denominator;
  const twice = remainder * 2n;
  if (twice > denominator || (twice === denominator && (quotient & 1n) === 1n)) quotient += 1n;
  let digits = quotient.toString();
  if (precision > 0) {
    digits = digits.padStart(precision + 1, "0");
    digits = digits.slice(0, digits.length - precision) + "." + digits.slice(digits.length - precision);
  }
  return (negative ? "-" : "") + digits;
}

/// A value as `{}` writes it, given its static kind (`"f64"`, `"f32"`,
/// `"int"`, `"str"`, `"char"`, `"bool"`, or `"any"`).
/** @param {any} value @param {string} kind */
export function display(value, kind) {
  if (kind === "f64" || kind === "f32") return float(value, kind);
  if (typeof value === "number") return Number.isInteger(value) ? String(value + 0) : float(value, "f64");
  if (typeof value === "boolean") return value ? "true" : "false";
  if (isText(value)) return value;
  if (value?.__display) return value.__display();
  return String(value);
}

/** @type {Record<string, any>} */
const ESCAPES = { '"': '\\"', "\\": "\\\\", "\n": "\\n", "\r": "\\r", "\t": "\\t", "\0": "\\0" };

/// A string as `{:?}` writes it.
// Rust's `is_printable` is false for control, format, surrogate,
// private-use, and unassigned characters, and separators other than the
// space; `Debug` also escapes every grapheme extender.
const UNPRINTABLE = /^(?:[\p{Cc}\p{Cf}\p{Cs}\p{Co}\p{Cn}\p{Zl}\p{Zp}]|(?! )\p{Zs})$/u;

/** @param {string} text @param {string} quote */
export function debugString(text, quote) {
  let out = quote;
  for (const ch of text) {
    /** @type {any} */
    const code = ch.codePointAt(0);
    if (ch === quote || (ch in ESCAPES && ch !== (quote === '"' ? "'" : '"'))) out += ESCAPES[ch] ?? "\\" + ch;
    else if (UNPRINTABLE.test(ch) || /^\p{Grapheme_Extend}$/u.test(ch)) out += "\\u{" + code.toString(16) + "}";
    else out += ch;
  }
  return out + quote;
}

/// Applies a format spec: `{ fill, align, sign, width, zero, radix, upper }`.
/** @param {string} text @param {any} spec @param {unknown} numeric */
export function pad(text, spec, numeric) {
  // Sign, then radix prefix, then digits: zeros go between the prefix and
  // the digits (`{:#06x}` of 5 is `0x0005`).
  let prefix = "";
  if (spec.radix) {
    const value = BigInt(text);
    const bits = spec.bits || 64;
    const unsigned = value < 0n ? BigInt.asUintN(bits, value) : value;
    text = unsigned.toString(spec.radix);
    if (spec.upper) text = text.toUpperCase();
    if (spec.alternate) prefix = (/** @type {any} */ ({ 16: "0x", 2: "0b", 8: "0o" }))[spec.radix];
  }
  let sign = "";
  if (numeric && text.startsWith("-")) {
    sign = "-";
    text = text.slice(1);
  } else if (spec.sign && numeric && text !== "NaN") {
    sign = "+";
  }
  const width = spec.width || 0;
  const length = [...sign + prefix + text].length;
  if (spec.zero && numeric && length < width) return sign + prefix + "0".repeat(width - length) + text;
  text = sign + prefix + text;
  if (length >= width) return text;
  const missing = width - length;
  const fill = spec.fill ?? " ";
  const align = spec.align ?? (numeric ? ">" : "<");
  if (align === "<") return text + fill.repeat(missing);
  if (align === ">") return fill.repeat(missing) + text;
  const left = floor(missing / 2);
  return fill.repeat(left) + text + fill.repeat(missing - left);
}

// --------------------------------------------------------- strings ----

/** @param {string} text */
export function utf8len(text) {
  let length = 0;
  for (const ch of text) {
    /** @type {any} */
    const code = ch.codePointAt(0);
    length += code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;
  }
  return length;
}

/** @param {string} text */
export function trim(text) { return trimStart(trimEnd(text)); }
/** @param {string} text */
export function trimStart(text) { return text.replace(/^[\p{White_Space}]+/u, ""); }
/** @param {string} text */
export function trimEnd(text) { return text.replace(/[\p{White_Space}]+$/u, ""); }
/** @param {string} text */
export function splitWhitespace(text) { return text.split(/[\p{White_Space}]+/u).filter((part) => part !== ""); }
/// `str::lines`: a line ends at `\n` or `\r\n`; a `\r` not before a `\n`
/// stays, and a final empty line is not one.
/** @param {string} text */
export function lines(text) {
  if (text === "") return [];
  const parts = text.split("\n");
  /** @type {any} */
  const last = parts.pop();
  const out = parts.map((line) => (line.endsWith("\r") ? line.slice(0, -1) : line));
  if (last !== "") out.push(last);
  return out;
}
/// `str::split` by a string: an empty separator matches at every
/// character boundary, both ends included (`"ab"` gives `"", "a", "b", ""`).
/** @param {string} text @param {any} separator */
export function split(text, separator) {
  return separator === "" ? ["", ...text, ""] : text.split(separator);
}
/** @param {string} text @param {unknown} from @param {any} to */
export function replaceAll(text, from, to) { return split(text, from).join(to); }
/** @param {any} ch */
export function isWhitespace(ch) { return /^\p{White_Space}$/u.test(ch); }
/** @param {any} ch */
export function isAlphabetic(ch) { return /^\p{Alphabetic}$/u.test(ch); }
/** @param {any} ch */
export function isNumeric(ch) { return /^\p{N}$/u.test(ch); }
/** @param {unknown} ch */
export function isAlphanumeric(ch) { return isAlphabetic(ch) || isNumeric(ch); }

/// Orders two strings by code point, as Rust does (JavaScript's `<`
/// compares UTF-16 units, which differs for characters past U+FFFF).
/** @param {any} a @param {any} b */
export function compareStrings(a, b) {
  /** @type {any} */
  const left = [...a], right = [...b], at = left.findIndex((/** @type {string} */ ch, /** @type {number} */ index) => ch !== right[index]);
  if (at < 0) return left.length < right.length ? -1 : 0;
  return at < right.length && left[at].codePointAt(0) < right[at].codePointAt(0) ? -1 : 1;
}

const unread = (/** @type {string} */ why) => ({ Err: { parse: PARSE_ERRORS[why][0] } });

/// `a.cmp(b)` for numbers, strings, booleans, and arrays of them.
/** @param {any} a @param {any} b @returns {any} */
export function cmp(a, b) {
  if (isText(a)) return compareStrings(a, b);
  if (Array.isArray(a)) {
    for (let i = 0; i < minOf(a.length, b.length); i++) {
      const order = cmp(a[i], b[i]);
      if (order !== 0) return order;
    }
    return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
  }
  if (a === null || b === null) return a === b ? 0 : a === null ? -1 : 1;
  return a < b ? -1 : a > b ? 1 : 0;
}

/** @param {string} text @param {string} kind */
export function parseInt_(text, kind) {
  if (text === "") return unread("IntEmpty");
  if (!(signed(kind) ? /^[+-]?\d+$/ : /^\+?\d+$/).test(text)) return unread("IntDigit");
  // Past what the browser holds exactly (`RANGES`) is an error too, as in
  // `rt::Checked::parse` (L7-F12).
  const [low, high] = RANGES[kind].map(BigInt);
  const value = BigInt(text);
  if (value > high) return unread("IntHigh");
  if (value < low) return unread("IntLow");
  return { Ok: Number(value) };
}

/** @param {string} text @param {string} kind */
export function parseFloat_(text, kind) {
  if (text === "") return unread("FloatEmpty");
  const match = /^[+-]?(?:(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?|inf|infinity|nan)$/i.test(text);
  if (!match) return unread("Float");
  const lower = text.toLowerCase().replace(/^\+/, "");
  /** @type {any} */
  let value;
  if (/^-?(inf|infinity)$/.test(lower)) value = lower.startsWith("-") ? -Infinity : Infinity;
  else if (/^-?nan$/.test(lower)) value = NaN;
  else value = Number(text);
  return { Ok: kind === "f32" ? fround(value) : value };
}

/** @param {string} text */
export function parseBool(text) {
  if (text === "true") return { Ok: true };
  if (text === "false") return { Ok: false };
  return unread("Bool");
}

/// The text of an error value (`to_string()` of a parse, server or
/// capability error).
/** @param {any} error */
export function errorText(error) {
  if (error && typeof error === "object") {
    if ("parse" in error) return error.parse;
    if ("Transport" in error) return `the call did not complete: ${error.Transport}`;
    if ("Server" in error) return `${error.Server.status}: ${error.Server.message}`;
    if ("Decode" in error) return `unexpected answer: ${error.Decode}`;
    if ("Failed" in error) return error.Failed;
    if ("Status" in error) return String(error.Status);
  }
  if (error === unsupported) return "this capability is not available on this platform";
  return display(error, "any");
}

// ------------------------------------------------ values and data ----

/** @param {any} value @returns {any} */
export function clone(value) {
  if (Array.isArray(value)) return value.map((item) => clone(item));
  if (value === null || typeof value !== "object" || Object.getPrototypeOf(value) !== Object.prototype) return value;
  return Object.fromEntries(Object.entries(value).map(([key, item]) => [key, clone(item)]));
}

/** @param {any} a @param {any} b @returns {any} */
export function eq(a, b) {
  // An object equals itself only if its parts do: a NaN does not (L7-F12).
  if (a === null || b === null || typeof a !== "object" || typeof b !== "object") return a === b;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a)) return a.length === b.length && a.every((item, i) => eq(item, b[i]));
  const keys = Object.keys(a);
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((key) => Object.hasOwn(b, key) && eq(a[key], b[key]));
}

/// `v[i]`, with Rust's bounds check.
/** @param {any[]} array @param {number} index */
export function at(array, index) {
  return array[idx(array, index)];
}

/** @param {unknown} option @param {unknown} what */
export function unwrap(option, what) {
  if (option == null) panic(what ?? "called `Option::unwrap()` on a `None` value");
  return option;
}

/// `result.unwrap()`, and `result.expect(what)`: the panic shows the
/// error as `{:?}` writes it, `debug` (L7-F12).
/** @param {any} result @param {unknown} what @param {any} [debug] */
export function unwrapOk(result, what, debug = debugError) {
  if (!("Ok" in result)) {
    const shown = debug(result.Err);
    panic(what == null ? `called \`Result::unwrap()\` on an \`Err\` value: ${shown}` : `${what}: ${shown}`);
  }
  return result.Ok;
}

/** @type {Record<string, any>} */
const PARSE_ERRORS = {
  IntEmpty: ["cannot parse integer from empty string", "ParseIntError { kind: Empty }"],
  IntDigit: ["invalid digit found in string", "ParseIntError { kind: InvalidDigit }"],
  IntHigh: ["number too large to fit in target type", "ParseIntError { kind: PosOverflow }"],
  IntLow: ["number too small to fit in target type", "ParseIntError { kind: NegOverflow }"],
  FloatEmpty: ["cannot parse float from empty string", "ParseFloatError { kind: Empty }"],
  Float: ["invalid float literal", "ParseFloatError { kind: Invalid }"],
  Bool: ["provided string was not `true` or `false`", "ParseBoolError"],
  Range: ["out of range integral type conversion attempted", "TryFromIntError(())"],
};

/// A parse or conversion error as `{:?}` writes it; another error as its
/// text.
/** @param {any} error */
export function debugError(error) {
  const parse = error?.parse;
  if (parse === undefined) return errorText(error);
  return Object.values(PARSE_ERRORS).find(([text]) => text === parse)?.[1] ?? parse;
}

/// `a.abs_diff(b)`: beyond ±(2^53 − 1) an overflow, as in `rt` (L7-F12).
/** @param {any} a @param {any} b @param {string} kind */
export function absDiff(a, b, kind) {
  const difference = abs(a - b);
  if (difference > MAX_SAFE) panic("attempt to subtract with overflow");
  return castInt(difference, kind, "int");
}

/// `Iterator::sum`: integers checked; floats start from -0.0, so an empty
/// sum is -0.0 as in Rust (L7-F22), and an `f32` sum rounds to `f32` at
/// every step, as Rust adds `f32`s (L7-F12). `kind` is an integer kind,
/// or `"f32"`/`"f64"`.
/** @param {any[]} values @param {string} kind */
export function sum(values, kind) { return fold(values, kind, kind[0] === "f" ? -0 : 0, add, (a, b) => a + b); }

/** @param {any[]} values @param {string} kind @param {number} total @param {any} checked @param {(a: any, b: any) => number} plain */
function fold(values, kind, total, checked, plain) {
  for (const value of values) {
    total = kind[0] !== "f" ? checked(total, value, kind) : kind === "f32" ? fround(plain(total, value)) : plain(total, value);
  }
  return total;
}

/** @param {any[]} array @param {number} index */
export function vecRemove(array, index) {
  if (index >= array.length) panic(`removal index (is ${index}) should be < len (is ${array.length})`);
  return array.splice(index, 1)[0];
}

/** @param {any[]} array @param {number} index @param {unknown} value */
export function vecInsert(array, index, value) {
  if (index > array.length) panic(`insertion index (is ${index}) should be <= len (is ${array.length})`);
  array.splice(index, 0, value);
}

/** @param {any[]} array @param {any} keep */
export function retain(array, keep) {
  let write = 0;
  for (let read = 0; read < array.length; read++) {
    if (keep(array[read], write)) array[write++] = array[read];
  }
  array.length = write;
}

/** @param {any[]} values @param {any} pick */
export function minMax(values, pick) { return byKey(values, (/** @type {any} */ value) => value, pick); }

// ------------------------------------------------------- iterators ----
//
// Rust's iterators are lazy: an adapter's closure runs on an item when a
// consumer pulls it, and a consumer that stops early (`find`, `any`, a
// `break`) leaves the rest unread (L7-F12). An `It` pulls the same way:
// `next()` and, from the back, `back()` return an item or `END`, in the
// order Rust's adapters call `next` and `next_back`; `size()` is
// `ExactSizeIterator::len` where Rust has it.

const END = Symbol("end");

export class It {
  /** @param {any} next @param {any} [back] @param {any} [size] */
  constructor(next, back = null, size = null) {
    this.next = next;
    this.back = back ?? (() => panic("this iterator cannot be read from the back"));
    this.size = size ?? (() => panic("this iterator has no exact length"));
  }
  [Symbol.iterator]() {
    return { next: () => { const x = this.next(); return x === END ? { done: true, value: undefined } : { done: false, value: x }; } };
  }
  /** @param {any} f */
  map(f) {
    /** @param {unknown} x */
    const of = (x) => (x === END ? END : f(x));
    return new It(() => of(this.next()), () => of(this.back()), () => this.size());
  }
  /** @param {any} f */
  filter(f) {
    /** @param {() => any} step */
    const pull = (step) => () => { for (;;) { const x = step(); if (x === END || f(x)) return x; } };
    return new It(pull(() => this.next()), pull(() => this.back()));
  }
  /** @param {any} f */
  filterMap(f) {
    /** @param {() => any} step */
    const pull = (step) => () => { for (;;) { const x = step(); if (x === END) return END; const y = f(x); if (y !== null) return y; } };
    return new It(pull(() => this.next()), pull(() => this.back()));
  }
  /// `flat_map`/`flatten`; `option`: the items are `Option`s (`null` is
  /// none), not iterables.
  /** @param {any} f @param {unknown} option */
  flatMap(f, option) {
    /** @param {unknown} x */
    const inner = (x) => { const y = f(x); return option ? it(y === null ? [] : [y]) : it(y); };
    /// The inner iterators begun at the front and at the back.
    /** @type {any[]} */
    const begun = [null, null];
    /** @param {number} at @param {"next" | "back"} way */
    const pull = (at, way) => () => {
      for (;;) {
        if (begun[at]) { const x = begun[at][way](); if (x !== END) return x; begun[at] = null; }
        const outer = this[way]();
        if (outer !== END) { begun[at] = inner(outer); continue; }
        const rest = begun[1 - at];
        const x = rest ? rest[way]() : END;
        if (x === END) begun[1 - at] = null;
        return x;
      }
    };
    return new It(pull(0, "next"), pull(1, "back"));
  }
  enumerate() {
    let count = 0;
    return new It(
      () => { const x = this.next(); return x === END ? END : [count++, x]; },
      () => { const x = this.back(); return x === END ? END : [count + this.size(), x]; },
      () => this.size(),
    );
  }
  rev() { return new It(() => this.back(), () => this.next(), () => this.size()); }
  /** @param {any} n */
  skip(n) {
    const skipFront = () => { for (; n > 0; n--) if (this.next() === END) { n = 0; return; } };
    const size = () => maxOf(0, this.size() - n);
    return new It(() => { skipFront(); return this.next(); }, () => (size() > 0 ? this.back() : END), size);
  }
  /** @param {any} n */
  take(n) {
    return new It(
      () => { if (n === 0) return END; n--; return this.next(); },
      () => {
        if (n === 0) return END;
        const extra = maxOf(0, this.size() - n);
        n--;
        for (let i = 0; i < extra; i++) if (this.back() === END) return END;
        return this.back();
      },
      () => minOf(n, this.size()),
    );
  }
  /** @param {any} step */
  stepBy(step) {
    if (step === 0) panic("assertion failed: step != 0");
    let first = true;
    /** @param {any} pull @param {any} k */
    const nth = (pull, k) => { for (let i = 0; i < k; i++) if (pull() === END) return END; return pull(); };
    const size = () => {
      const n = this.size();
      return first ? (n === 0 ? 0 : 1 + floor((n - 1) / step)) : floor(n / step);
    };
    return new It(
      () => { const k = first ? 0 : step - 1; first = false; return nth(() => this.next(), k); },
      () => {
        const rem = this.size() % step;
        const k = first ? (rem === 0 ? step - 1 : rem - 1) : rem;
        return nth(() => this.back(), k);
      },
      size,
    );
  }
  /** @param {any} other */
  chain(other) {
    /** @type {any} */
    let a = this, b = it(other);
    return new It(
      () => { if (a) { const x = a.next(); if (x !== END) return x; a = null; } return b.next(); },
      () => { const x = b.back(); if (x !== END) return x; return a ? a.back() : END; },
      () => (a ? a.size() : 0) + b.size(),
    );
  }
  /** @param {any} other */
  zip(other) {
    const b = it(other);
    return new It(
      () => { const x = this.next(); if (x === END) return END; const y = b.next(); return y === END ? END : [x, y]; },
      () => {
        const sa = this.size(), sb = b.size();
        for (let i = sb; i < sa; i++) this.back();
        for (let i = sa; i < sb; i++) b.back();
        const x = this.back(), y = b.back();
        return x === END || y === END ? END : [x, y];
      },
      () => minOf(this.size(), b.size()),
    );
  }
  cloned() { return this.map(clone); }
  count() { let n = 0; while (this.next() !== END) n++; return n; }
  last() { let last = null; for (const x of this) last = x; return last; }
  /** @param {any} n */
  nth(n) { for (let i = 0; i < n; i++) if (this.next() === END) return null; const x = this.next(); return x === END ? null : x; }
  /** @param {any} f */
  any(f) { for (const x of this) if (f(x)) return true; return false; }
  /** @param {any} f */
  all(f) { for (const x of this) if (!f(x)) return false; return true; }
  /** @param {any} f */
  find(f) { for (const x of this) if (f(x)) return x; return null; }
  /** @param {any} f */
  position(f) { let i = 0; for (let x = this.next(); x !== END; x = this.next(), i++) if (f(x)) return i; return null; }
  /** @param {unknown} initial @param {any} f */
  fold(initial, f) { let acc = initial; for (const x of this) acc = f(acc, x); return acc; }
  /** @param {any} f */
  forEach(f) { for (const x of this) f(x); }
  collect() { return [...this]; }
}

/// An iterator over an array (read live, as a borrowed slice is), or
/// `values` itself when it is one.
/** @param {any[]} values */
export function it(values) {
  if (values instanceof It) return values;
  const array = Array.isArray(values) ? values : [...values];
  let front = 0, rear = array.length;
  return new It(
    () => (front < rear ? array[front++] : END),
    () => (front < rear ? array[--rear] : END),
    () => rear - front,
  );
}

/// `v.iter_mut()`: each item a cell over its element (`x.$v`).
/** @param {any[]} array */
export function itMut(array) {
  return it(array.map((/** @type {unknown} */ _, /** @type {number} */ index) => cellAt(array, index)));
}

/// A cell over `array[index]`.
/** @param {any[]} array @param {number} index */
export function cellAt(array, index) {
  return { get $v() { return array[index]; }, set $v(value) { array[index] = value; } };
}

/// `start..end` and `start..=end`, counted as they are pulled.
/** @param {any} start @param {any} end @param {unknown} [inclusive] */
export function range(start, end, inclusive = false) {
  let front = start, rear = inclusive ? end + 1 : end;
  return new It(
    () => (front < rear ? front++ : END),
    () => (front < rear ? --rear : END),
    () => maxOf(0, rear - front),
  );
}

// ------------------------------------------ generated-code helpers ----

/// A variant's name: a unit variant is a string, one with data an object
/// with one key.
/** @param {unknown} value */
export function tag(value) {
  if (isText(value)) return value;
  if (value && typeof value === "object") return Object.keys(value)[0];
  return null;
}

/** @param {any[]} array @param {number} index */
export function idx(array, index) {
  if (index < 0 || index >= array.length) panic(`index out of bounds: the len is ${array.length} but the index is ${index}`);
  return index;
}

/** @param {any} object @param {string} field @param {unknown} value */
export function w(object, field, value) { return { ...object, [field]: value }; }
/** @param {any} object @param {string} field @param {unknown} value */
export function push(object, field, value) { return w(object, field, [...(object[field] || []), value]); }
/** @param {unknown} option @param {unknown} fallback */
export function or(option, fallback) { return option == null ? fallback : option; }
/** @param {unknown} option @param {() => any} make */
export function orElse(option, make) { return option == null ? make() : option; }

/** @param {any} value */
export function round(value) { return value < 0 ? -Math.round(-value) : Math.round(value); }
/** @param {any} value */
export function signum(value) { return Number.isNaN(value) ? NaN : value > 0 || Object.is(value, 0) ? 1 : -1; }
/** @param {any} value */
export function fract(value) { return value - trunc(value); }
// `f64::min`/`max`: for 0.0 and -0.0 Rust leaves either answer open; this
// is what it gives on x86-64 (`minsd`/`maxsd`: the second operand when equal).
/** @param {any} a @param {any} b */
export function fmin(a, b) { return Number.isNaN(a) ? b : Number.isNaN(b) ? a : a < b ? a : b; }
/** @param {any} a @param {any} b */
export function fmax(a, b) { return Number.isNaN(a) ? b : Number.isNaN(b) ? a : a > b ? a : b; }

/// `base.pow(exponent)`, exact (BigInt), never looping per unit of the
/// exponent; beyond the type's range, Rust's overflow.
/** @param {any} base @param {any} exponent @param {string} kind */
export function pow(base, exponent, kind) {
  const [min, max] = RANGES[kind];
  const b = BigInt(base);
  let result = 1n;
  for (let e = 0; e < exponent; e++) {
    result *= b;
    if (result > BigInt(max) || result < BigInt(min)) panic("attempt to exponentiate with overflow");
    if (result === 0n || result === 1n) break;
    if (result === -1n) { result = exponent % 2 === 0 ? 1n : -1n; break; }
  }
  return Number(result) + 0;
}

/// `clamp` on integers and floats, with Rust's messages.
/** @param {any} value @param {number} min @param {number} max @param {unknown} float */
export function clamp(value, min, max, float) {
  if (float) {
    if (!(min <= max)) panic(`min > max, or either was NaN. min = ${debugFloat(min)}, max = ${debugFloat(max)}`);
    return value < min ? min : value > max ? max : value;
  }
  if (min > max) panic(`min > max. min = ${min}, max = ${max}`);
  return minOf(max, maxOf(min, value));
}

/// A float as `{:?}` writes it: like `Display`, with `.0` on whole
/// numbers, and in exponent form below 1e-4 and from 1e16.
/** @param {any} value @param {string} [kind] */
export function debugFloat(value, kind = "f64") {
  if (!Number.isFinite(value) || value === 0) {
    const text = float(value, kind);
    return value === 0 ? text + ".0" : text;
  }
  const magnitude = abs(value);
  if (magnitude < 1e-4 || magnitude >= 1e16) {
    // `float`'s own digits, moved into exponent form without rounding again.
    /** @type {any} */
    const [, sign, whole, fraction] = /^(-?)(\d+)\.?(\d*)$/.exec(float(value, kind));
    const exponent = whole === "0" ? -1 - fraction.search(/[1-9]/) : whole.length - 1;
    const digits = (whole + fraction).replace(/^0+|0+$/g, "");
    return `${sign}${digits[0]}${digits.length > 1 ? "." + digits.slice(1) : ""}e${exponent}`;
  }
  const text = float(value, kind);
  return text.includes(".") ? text : text + ".0";
}

/** @type {Record<string, any>} */
const OPERATIONS = { add, sub, mul, div, rem };

/// `a.checked_op(b)`: the result, or `null` where Rust's is `None`.
// `a op b` exactly, the type's full bounds, and the word Rust's overflow
// message uses for the operation.
/** @type {Record<string, any>} */
const WORDS = { add: "add", sub: "subtract", mul: "multiply" };
/** @param {string} operation @param {any} a @param {any} b */
function exact(operation, a, b) {
  const [x, y] = [BigInt(a), BigInt(b)];
  return operation === "add" ? x + y : operation === "sub" ? x - y : x * y;
}
/** @param {string} kind */
function bounds(kind) {
  return FULL[kind] ?? RANGES[kind].map(BigInt);
}
/// `result` of `operation`, which fits the type, as a number: an overflow
/// beyond ±(2^53 − 1).
/** @param {string} operation @param {bigint} result */
function safe(operation, result) {
  if (result > BigInt(MAX_SAFE) || result < -BigInt(MAX_SAFE)) panic(`attempt to ${WORDS[operation]} with overflow`);
  return Number(result) + 0;
}

/// `a.checked_op(b)`: `null` where Rust's is `None` (beyond the type), and,
/// as `rt::Checked` makes it in Rust, an overflow where the result fits the
/// type but not ±(2^53 − 1).
/** @param {string} operation @param {unknown} a @param {unknown} b @param {string} kind */
export function checked(operation, a, b, kind) {
  if (operation in WORDS) {
    const result = exact(operation, a, b);
    const [min, max] = bounds(kind);
    return result < min || result > max ? null : safe(operation, result);
  }
  try { return OPERATIONS[operation](a, b, kind); } catch (error) { if (error instanceof Panic) return null; throw error; }
}

/// `a.saturating_op(b)`: clamped to the type's bounds, then, as in Rust's
/// `rt::Checked`, an overflow beyond ±(2^53 − 1).
/** @param {string} operation @param {unknown} a @param {unknown} b @param {string} kind */
export function saturating(operation, a, b, kind) {
  const [min, max] = bounds(kind);
  const result = exact(operation, a, b);
  return safe(operation, result < min ? min : result > max ? max : result);
}

/** @param {unknown} a @param {any} b @param {string} kind */
export function remEuclid(a, b, kind) {
  const r = rem(a, b, kind);
  return r < 0 ? add(r, abs(b), kind) : r;
}

/// `Iterator::step_by`: every `step`th item from the first; a zero step is
/// Rust's assertion.
/** @param {any} value */
export function isPowerOfTwo(value) {
  return value > 0 && (BigInt(value) & (BigInt(value) - 1n)) === 0n;
}

/** @param {any} value @param {string} kind */
export function tryFrom(value, kind) {
  const range = RANGES[kind];
  return value >= range[0] && value <= range[1] ? { Ok: value } : unread("Range");
}

/** @param {any} code */
export function charFromU32(code) {
  return code > 0x10ffff || (code >= 0xd800 && code <= 0xdfff) ? null : String.fromCodePoint(code);
}

/** @param {string} text */
export function asciiUpper(text) { return text.replace(/[a-z]/g, (c) => c.toUpperCase()); }
/** @param {string} text */
export function asciiLower(text) { return text.replace(/[A-Z]/g, (c) => c.toLowerCase()); }

/** @param {any} ch @param {number} radix */
export function toDigit(ch, radix) {
  if (radix < 2 || radix > 36) panic("to_digit: radix is too high (maximum 36)");
  const value = /^[0-9a-zA-Z]$/.test(ch) ? parseInt(ch, 36) : NaN;
  return Number.isNaN(value) || value >= radix ? null : value;
}

/// `max_by_key` (the last greatest) and `min_by_key` (the first least).
/** @param {any[]} values @param {any} key @param {any} direction */
export function byKey(values, key, direction) {
  let found = false, best = null, bestKey = null;
  for (const item of values) {
    const itemKey = key(item);
    if (!found || (direction > 0 ? cmp(itemKey, bestKey) >= 0 : cmp(itemKey, bestKey) < 0)) { found = true; best = item; bestKey = itemKey; }
  }
  return best;
}

/** @param {any[]} values @param {string} kind */
export function product(values, kind) { return fold(values, kind, 1, mul, (a, b) => a * b); }

/** @param {any[]} array */
export function dedup(array) {
  retain(array, (/** @type {any} */ item, /** @type {number} */ kept) => kept === 0 || !eq(item, array[kept - 1]));
}

/** @param {any[]} array @param {any} i @param {any} j */
export function swap(array, i, j) {
  idx(array, i); idx(array, j);
  [array[i], array[j]] = [array[j], array[i]];
}

/** @param {any[]} array @param {number} index */
export function swapRemove(array, index) {
  if (index >= array.length) panic(`swap_remove index (is ${index}) should be < len (is ${array.length})`);
  const value = array[index];
  array[index] = array[array.length - 1];
  array.length -= 1;
  return value;
}

/** @param {unknown} top @param {unknown} end @param {unknown} bottom @param {unknown} start */
export function insets(top, end, bottom, start) { return { top, end, bottom, start }; }

/** @param {any} constraints @param {string} field @param {any} value */
export function constrain(constraints, field, value) {
  // The field starts with "min" or "max", and the other of the two may move.
  const least = field[1] === "i", other = (least ? "max" : "min") + field.slice(3);
  /** @type {Record<string, any>} */
  const next = { ...constraints };
  value = maxOf(0, value);
  if (!least) value = value > next[other] ? value : next[other];
  else if (next[other] !== null && next[other] < value) next[other] = value;
  next[field] = value;
  return next;
}

/** @param {any} placement @param {any} rows @param {number} columns */
export function span(placement, rows, columns) {
  return { ...placement, row_span: maxOf(1, rows), column_span: maxOf(1, columns) };
}

/** @param {any} role */
export function a11yOf(role) {
  return role?.Heading === undefined ? a11y(role) : heading(role.Heading);
}

/** @param {any} info @param {number} min @param {number} max @param {any} current */
export function a11yRange(info, min, max, current) {
  const low = minOf(min, max), high = maxOf(max, min);
  return w(info, "value", { range: [fround(min), fround(max), fround(minOf(maxOf(current, low), high)), 1] });
}

export function visual() { return { fg: null, bg: null, border: null, radius: null, font: null, padding: null, shadow: null }; }

/** @param {number} year @param {number} month @param {number} day */
export function date(year, month, day) {
  const leap = (year % 4 === 0 && year % 100 !== 0) || year % 400 === 0;
  const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1];
  return days !== undefined && day >= 1 && day <= days ? { year, month, day } : null;
}

/** @param {any} value */
export function dateText(value) {
  const digits = (/** @type {number} */ part, length = 2) => String(part).padStart(length, "0");
  return `${value.year < 0 ? "-" : ""}${digits(abs(value.year), 4)}-${digits(value.month)}-${digits(value.day)}`;
}

// ------------------------------------------- CSS (mirror of css.rs) ----

/// A number with at most three decimals and no trailing zeros.
/** @param {any} value */
export function fixed3(value) {
  const milli = round(value * 1000);
  const sign = milli < 0 ? "-" : "";
  const magnitude = abs(milli);
  const whole = floor(magnitude / 1000);
  const fraction = magnitude % 1000;
  if (fraction === 0) return sign + whole;
  return sign + whole + "." + String(fraction).padStart(3, "0").replace(/0+$/, "");
}

/** @param {unknown} r @param {unknown} g @param {unknown} b @param {unknown} [a] */
export function hex(r, g, b, a = 255) {
  /** @param {any} value */
  const two = (value) => value.toString(16).padStart(2, "0");
  return "#" + two(r) + two(g) + two(b) + (a === 255 ? "" : two(a));
}

/** @type {Record<string, any>} */
const ALIGN = { Start: "flex-start", Center: "center", End: "flex-end", Stretch: "stretch" };
/** @type {Record<string, any>} */
const OVERFLOW = { Visible: "visible", Clip: "hidden", Scroll: "auto" };

/** @param {string} property @param {any} value */
function insetCss(property, value) {
  if (!value || (value.top === 0 && value.end === 0 && value.bottom === 0 && value.start === 0)) return "";
  return `${property}-block:${value.top}px ${value.bottom}px;${property}-inline:${value.start}px ${value.end}px;`;
}

// A fixed size in CSS pixels, saturating at i32::MAX as `SizeMode::px`
// does, so a size past it reads as css.rs writes it.
/** @param {any} fixed */
function px(fixed) {
  return minOf(fixed, 2147483647);
}

/** @param {string} property @param {any} size */
function mainAxis(property, size) {
  if (size === "Auto") return "flex:0 0 auto;";
  if (size === "Fill") return "flex:1 0 auto;";
  return `flex:0 0 auto;${property}:${px(size.Fixed)}px;`;
}

/** @param {string} property @param {any} size @param {any} alignment */
function crossAxis(property, size, alignment) {
  if ((alignment === "Stretch" && size === "Auto") || size === "Fill") return "align-self:stretch;";
  if (size === "Auto") return `align-self:${ALIGN[alignment]};`;
  const effective = alignment === "Stretch" ? "Start" : alignment;
  return `${property}:${px(size.Fixed)}px;max-${property}:100%;align-self:${ALIGN[effective]};`;
}

/// `css::layout_css`: `flow` is `{t: "column"|"row", a}`,
/// `{t: "grid", columns}`, or `{t: "root"}`; `container` is `{t: "none"}`, `{t: "linear", ...}`, or
/// `{t: "grid", grid}`.
/** @param {any} layout @param {any} flow @param {any} container */
export function layoutCss(layout, flow, container) {
  let out = "";
  const { width, height } = layout;
  if (flow.t === "column") {
    out += mainAxis("height", height);
    out += crossAxis("width", width, layout.align_self ?? flow.a);
  } else if (flow.t === "row") {
    out += mainAxis("width", width);
    out += crossAxis("height", height, layout.align_self ?? flow.a);
  } else if (flow.t === "grid") {
    for (const [property, size, self] of [["width", width, "justify-self"], ["height", height, "align-self"]]) {
      if (size.Fixed !== undefined) out += `${property}:${px(size.Fixed)}px;max-${property}:100%;${self}:start;`;
    }
    const placement = layout.grid;
    if (placement) {
      // `GridPlacement::within`: any number is brought into the grid (L3-F26).
      const columns = maxOf(1, flow.columns), row = minOf(placement.row, 9999), column = minOf(placement.column, columns - 1);
      out += `grid-area:${row + 1} / ${column + 1} / span ${minOf(maxOf(1, placement.row_span), 10000 - row)} / span ${minOf(maxOf(1, placement.column_span), columns - column)};`;
    }
  } else {
    out += height.Fixed !== undefined ? `flex:0 0 auto;height:${px(height.Fixed)}px;` : "flex:1 0 auto;";
    out += width.Fixed !== undefined ? `width:${px(width.Fixed)}px;align-self:flex-start;` : "align-self:stretch;";
  }
  out += insetCss("margin", layout.margin);
  const constraints = layout.constraints || {};
  for (const side of ["min_width", "max_width", "min_height", "max_height"]) {
    const limit = constraints[side];
    if (side[1] === "i" ? limit > 0 : limit != null) out += `${side.replace("_", "-")}:${limit}px;`;
  }
  if (container.t === "linear") {
    const style = container.style;
    out += insetCss("padding", style.padding);
    out += `gap:${maxOf(0, style.gap)}px;align-items:${ALIGN[style.align_items]};overflow:${OVERFLOW[style.overflow]};`;
  } else if (container.t === "grid") {
    const grid = container.grid;
    /** @param {any[]} list */
    const tracks = (list) => list.map((/** @type {any} */ track) => (track === "Auto" ? "auto" : track.Fixed !== undefined ? `${maxOf(0, track.Fixed)}px` : `${track.Fraction}fr`)).join(" ");
    if (grid.columns.length) out += `grid-template-columns:${tracks(grid.columns)};`;
    if (grid.rows.length) out += `grid-template-rows:${tracks(grid.rows)};`;
    out += insetCss("padding", grid.padding);
    out += `gap:${maxOf(0, grid.gap)}px;`;
  }
  return out;
}

/// The ten generic families, and the words that are no family.
const FAMILY_WORDS = "system-ui serif sans-serif monospace cursive fantasy ui-serif ui-sans-serif ui-monospace ui-rounded inherit initial unset revert revert-layer default".split(" ");

/// `web::css_string`: `text` quoted, with nothing in it that ends a string.
/** @param {string} text */
const cssString = (text) => `"${text.replace(/["\\]/g, "\\$&").replace(/[\0-\x1f\x7f-\x9f<>&]/g, (c) => `\\${c.charCodeAt(0).toString(16)} `)}"`;

/// `web::font_families`: a family list as CSS that cannot end its
/// declaration (L1-F17). Each family is a quoted string or a run of names,
/// decoded and written anew; a text that is no such list is one name.
/** @param {string} list */
export function fontFamilies(list) {
  const family = /[ \t\n\r\f]*(["'])((?:\\(?:\r\n|[^])|(?!\1)[^\\\n\r\f])*)\1[ \t\n\r\f]*(,|$)|((?:\\[^\n\r\f]|[-\w\x80-\uffff \t\n\r\f])+)(,|$)/y;
  const out = [];
  for (;;) {
    const found = family.exec(list);
    if (!found) break;
    const [, quote, quoted, last, names, end = last] = found;
    let dangling = false;
    const name = (quoted ?? names.replace(/^[ \t\n\r\f]+|[ \t\n\r\f]+$/g, "")).replace(
      /\\(?:([\da-f]{1,6})(?:\r\n|[ \t\n\r\f])?|(\r\n|[\n\r\f])|([^]?))|\0|[ \t\n\r\f]+/gi,
      (all, hex, line, plain) => {
        if (hex) return charFromU32(parseInt(hex, 16) || 0xfffd) ?? "\ufffd";
        if (line) return "";
        if (all[0] === "\\") { dangling ||= !plain; return plain; }
        return all === "\0" ? "\ufffd" : quote ? all : " ";
      },
    );
    const word = quote ? -1 : FAMILY_WORDS.indexOf(name.toLowerCase());
    if (!name || dangling || word > 9) break;
    out.push(FAMILY_WORDS[word] ?? cssString(name));
    if (!end) return out.join(",");
  }
  return cssString(trim(list));
}

/** @param {any} style */
function visualDeclarations(style) {
  if (!style) return "";
  let out = "";
  if (style.fg) out += `color:${style.fg};`;
  if (style.bg) out += `background-color:${style.bg};`;
  if (style.border) out += `border:1px solid ${style.border};`;
  if (style.radius != null) out += `border-radius:${style.radius}px;`;
  if (style.font) out += `font-family:${fontFamilies(style.font.family)};font-size:max(var(--rn-least,0px),${style.font.size}px);font-weight:${style.font.weight};`;
  if (style.padding) out += insetCss("padding", style.padding);
  if (style.shadow) out += `box-shadow:${style.shadow};`;
  return out;
}

/** @type {Record<string, any>} */
const CURSORS = {
  Default: "default", Pointer: "pointer", Text: "text", Crosshair: "crosshair", Move: "move", NotAllowed: "not-allowed",
  ResizeVertical: "ns-resize", ResizeHorizontal: "ew-resize", Wait: "wait", Progress: "progress", Help: "help",
};

/** @type {any[]} */
const CONDITION_PARTS = ["state", "scheme", "min", "dir", "motion", "pointer"];
/** @type {Record<string, any>} */
const STATE_SELECTOR = { hover: ":hover", focus: ":focus", "focus-visible": ":focus-visible", active: ":active", disabled: ":is(:disabled,[aria-disabled=true])" };

/// `css::visual_rules`.
/** @param {unknown} style @param {any} opacity @param {any} cursor */
export function visualRules(style, opacity, cursor) {
  let normal = visualDeclarations(style);
  if (abs(fround(opacity) - 1) > 1.1920929e-7) normal += `opacity:${fixed3(opacity)};`;
  if (cursor) normal += `cursor:${CURSORS[cursor]};`;
  return normal && `&{${normal}}`;
}

/// `css::state_rules`.
/** @param {any} states */
function stateRules(states) {
  let rules = "";
  for (const [state, selector] of Object.entries(STATE_SELECTOR)) {
    const declarations = visualDeclarations(states && states[state]);
    if (declarations) rules += `&${selector}{${declarations}}`;
  }
  return rules;
}

/** @param {any} condition @param {any} other */
function implies(condition, other) {
  return CONDITION_PARTS.every((part) => other[part] == null || condition[part] === other[part]
    || (part === "min" && condition.min != null && condition.min >= other.min));
}

/** @param {any} condition */
function conditionKey(condition) { return json(CONDITION_PARTS.map((part) => condition[part] ?? null)); }

/// `web::condition_css`: the media query and the selector suffix.
/** @param {any} condition */
function conditionCss(condition) {
  /** @type {any[]} */
  const media = [];
  if (condition.scheme) media.push(`(prefers-color-scheme: ${condition.scheme})`);
  if (condition.min != null) media.push(`(min-width: ${condition.min}px)`);
  if (condition.motion === true) media.push("(prefers-reduced-motion: reduce)");
  else if (condition.motion === false) media.push("(prefers-reduced-motion: no-preference)");
  if (condition.pointer) media.push(`(pointer: ${condition.pointer})`);
  let sel = condition.dir ? `:where(:dir(${condition.dir}))` : "";
  if (condition.state) sel += STATE_SELECTOR[condition.state];
  return { media, sel };
}

/// `Condition::and`: both at once, or null when they contradict.
/** @param {any} a @param {any} b */
function conjoin(a, b) {
  /** @type {Record<string, any>} */
  const out = {};
  for (const part of CONDITION_PARTS) {
    const x = a[part] ?? null, y = b[part] ?? null;
    if (part === "min") out.min = x === null ? y : y === null ? x : maxOf(x, y);
    else if (x !== null && y !== null && x !== y) return null;
    else out[part] = x ?? y;
  }
  return out;
}

/// `web::conjunctions`.
/** @param {any[]} conditions */
function conjunctions(conditions) {
  /** @type {any[]} */
  const out = [];
  /** @param {unknown} condition */
  const has = (condition) => out.some((other) => conditionKey(other) === conditionKey(condition));
  for (const condition of conditions) if (!has(condition)) out.push(condition);
  for (let index = 0; index < out.length; index++) {
    for (let other = 0; other < index; other++) {
      const both = conjoin(out[index], out[other]);
      if (both && !has(both)) out.push(both);
    }
  }
  /** @param {any} condition */
  const parts = (condition) => CONDITION_PARTS.filter((part) => condition[part] != null).length;
  return out
    .map((condition, index) => ({ condition, index }))
    .sort((a, b) => parts(a.condition) - parts(b.condition) || (a.condition.min ?? 0) - (b.condition.min ?? 0) || a.index - b.index)
    .map(({ condition }) => condition);
}

/** @param {any} media @param {string} selector @param {unknown} body */
function wrap(media, selector, body) {
  return media.length === 0 ? `&${selector}{${body}}` : `@media ${media.join(" and ")}{&${selector}{${body}}}`;
}

/** @param {any} size */
function sizeValueOf(size) {
  if (size === "Auto") return { t: "auto" };
  if (size === "Fill") return { t: "fill" };
  return { t: "len", css: `${px(size.Fixed)}px` };
}

/** @param {any} flow @param {unknown} width @param {unknown} height @param {unknown} [alignSelf] */
function contextualBody(flow, width, height, alignSelf) {
  let out = "";
  /** @param {string} property @param {any} value */
  const main = (property, value) => {
    if (value.t === "len") out += `flex:0 0 auto;${property}:${value.css};`;
    else if (value.t === "auto") out += `flex:0 0 auto;${property}:auto;`;
    else out += `flex:1 0 auto;${property}:auto;`;
  };
  /** @param {string} property @param {any} value @param {any} alignment */
  const cross = (property, value, alignment) => {
    if ((alignment === "Stretch" && value.t === "auto") || value.t === "fill") out += `${property}:auto;align-self:stretch;`;
    else if (value.t === "auto") out += `${property}:auto;align-self:${ALIGN[alignment]};`;
    else {
      const effective = alignment === "Stretch" ? "Start" : alignment;
      out += `${property}:${value.css};max-${property}:100%;align-self:${ALIGN[effective]};`;
    }
  };
  if (flow.t === "column") { main("height", height); cross("width", width, alignSelf ?? flow.a); }
  else if (flow.t === "row") { main("width", width); cross("height", height, alignSelf ?? flow.a); }
  else {
    for (const [property, value] of /** @type {any} */ ([["width", width], ["height", height]])) {
      out += value.t === "len" ? `${property}:${value.css};` : `${property}:auto;`;
    }
  }
  return out;
}

/** @type {Record<string, any>} */
const SELF_KEYWORDS = { start: "Start", center: "Center", end: "End", stretch: "Stretch" };

/// `css::node_rules`, from set descriptors.
/** @param {any} layout @param {unknown} flow @param {any[]} sets @param {unknown} display */
export function nodeRules(layout, flow, sets, display) {
  /** @type {any[]} */
  const contextual = [];
  for (const set of sets) for (const entry of set.ctx) contextual.push(entry);
  if (contextual.length === 0) return null;
  let rules = "";
  for (const condition of conjunctions(contextual.map((entry) => entry.c))) {
    let width = sizeValueOf(layout.width);
    let height = sizeValueOf(layout.height);
    let alignSelf = layout.align_self ?? null;
    /** @type {any} */
    let shown;
    for (const entry of contextual) {
      if (!implies(condition, entry.c)) continue;
      const value = entry.v;
      if (entry.p === "width" && value.t !== "none") width = value;
      else if (entry.p === "height" && value.t !== "none") height = value;
      else if (entry.p === "align-self") {
        if (value.t === "auto") alignSelf = null;
        else if (SELF_KEYWORDS[value.t]) alignSelf = SELF_KEYWORDS[value.t];
      } else if (entry.p === "display") {
        if (value.t === "hidden") shown = false;
        else if (value.t === "shown") shown = true;
      }
    }
    let body = contextualBody(flow, width, height, alignSelf);
    if (shown === false) body += "display:none;";
    else if (shown === true) body += `display:${display};`;
    const { media, sel } = conditionCss(condition);
    rules += wrap(media, sel, body);
  }
  return rules;
}

/** @type {any[]} */
const LAYERS = ["l", "v", "d", "n"];

/// The rules one render needs (`css::StyleSheet`).
export class Sheet {
  constructor() { this.rules = new Map(LAYERS.map((layer) => [layer, new Map()])); }
  /// `rustnative_style::web::rule_css`: `&` stands for the class only where
  /// a selector starts, never inside a value (L7-F17).
  /** @param {string} layer @param {string} text @param {string} [name] */
  add(layer, text, name = className(layer, text)) {
    /** @type {any} */
    const rules = this.rules.get(layer);
    if (!rules.has(name)) rules.set(name, `@layer rn-${layer}{${text.replace(/(^|[{}])&/g, `$1.${name}`)}}`);
    return name;
  }
  /** @param {string} css */
  layout(css) { return css ? this.add("l", `&{${css}}`) : null; }
  entries() {
    /** @type {any[]} */
    const out = [];
    for (const layer of LAYERS) for (const [name, rule] of [.../** @type {any} */ (this.rules.get(layer))].sort((a, b) => cmp(a[0], b[0]))) out.push([name, rule]);
    return out;
  }
}

// ------------------------------------------ realizer (mirror of dom.rs) ----

/** @param {string} tag @param {Record<string, unknown>} [attributes] @param {unknown[]} children @returns {any} */
function el(tag, attributes, ...children) { return { t: tag, a: Object.entries(attributes || {}).map(([name, value]) => [name, String(value)]), c: children }; }

// ------------------------------------- output contexts (mirror of html.rs) ----

/** @type {any[]} */
const URL_SCHEMES = ["http", "https", "mailto", "tel"];

/// `text` if it is an address a page may link, post, or navigate to —
/// `html::SafeUrl`'s check: `http`, `https`, `mailto`, `tel`, or relative,
/// with no control character and no space at either end. Otherwise null.
/** @param {string} text */
export function safeUrl(text) {
  if (!isText(text) || /[\u0000-\u001f\u007f-\u009f]/.test(text) || text.startsWith(" ") || text.endsWith(" ")) return null;
  const at = text.search(/[:/?#]/);
  if (at < 0 || text[at] !== ":") return text;
  return URL_SCHEMES.includes(text.slice(0, at).toLowerCase()) ? text : null;
}

const ADDRESS_ATTRIBUTES = new Set("href src action formaction xlink:href poster cite background ping manifest data codebase".split(" "));

/// What attribute `name` of a `tag` element may be set to, or null to
/// leave it out — `html::attribute`.
const REFUSED_TAGS = new Set("script style base meta link iframe frame frameset object embed applet portal noscript template animate set animatemotion animatetransform discard".split(" "));

/// The tag an element is created as — `html::tag_of`: `span` for a tag
/// that is not a plain name or that runs, loads, or animates by itself.
/** @param {string} tag */
export function tagOf(tag) {
  // No prefix: `createElementNS(SVG, "svg:script")` makes a real script.
  return /^[A-Za-z][A-Za-z0-9_.-]*$/.test(tag) && !REFUSED_TAGS.has(tag.toLowerCase()) ? tag : "span";
}

/** @param {string} tag @param {string} name @param {any} value */
function attrValue(tag, name, value) {
  const lower = name.toLowerCase();
  if (!/^[A-Za-z][A-Za-z0-9_:.-]*$/.test(name) || lower.startsWith("on") || lower === "srcdoc") return null;
  if (!ADDRESS_ATTRIBUTES.has(lower)) return value;
  const image = (tag === "img" || tag === "image") && (lower === "src" || lower === "href");
  if (safeUrl(value) !== null || (image && value.startsWith("data:image/"))) return value;
  return lower === "href" ? "#" : null;
}
/** @param {any} element @param {string} name @param {unknown} value */
function setAttr(element, name, value) {
  const existing = element.a.find((/** @type {any} */ pair) => pair[0] === name);
  if (existing) existing[1] = value; else element.a.push([name, value]);
}

const FIELDS = ["input", "select", "textarea"], FORM_CONTROLS = [...FIELDS, "button"], NATIVE_FOCUSABLE = [...FORM_CONTROLS, "a"];

/// The ARIA role of a framework role: its name in lower case, but for these
/// (`dom::aria_role`).
/** @type {Record<string, any>} */
const ARIA_ROLES = { None: null, Label: null, ScrollView: null, TextInput: "textbox", RadioButton: "radio", Image: "img", Canvas: "img" };

/// A node's gesture policy as the page states it (`data-gestures`), when it
/// takes pointer input or gestures itself — the browser's side of the
/// arbitration table (`rustnative_core::input::arbitration`).
/** @param {any} input */
function gesturePolicy(input) {
  if (!input || !(input.pointer || input.gestures)) return null;
  return (/** @type {any} */ ({ Exclusive: "exclusive", DeferToHost: "defer", Simultaneous: "simultaneous" }))[input.policy] ?? "exclusive";
}

const ticks = (/** @type {unknown} */ type) => type === "checkbox" || type === "radio";

/** @param {any} a11y */
function roleKey(a11y) { return a11y.role === "Heading" ? "Heading" + a11y.level : a11y.role; }

/// Converts runtime nodes to elements (`dom::Realizer`).
export class Realizer {
  /** @param {any} sheet @param {string} scope @param {unknown} root */
  constructor(sheet, scope, root) {
    this.sheet = sheet;
    this.scope = scope;
    this.keys = new Set();
    // Whether the node being realized is disabled, itself or by a container it is in.
    this.disabled = false;
    // The key of the container whose children are being realized.
    /** @type {any} */
    this.container = null;
    /** @param {any} node */
    const collect = (node) => { this.keys.add(node.k); for (const child of node.children || []) collect(child); };
    collect(root);
  }
  /** @param {string} key */
  elementId(key) { return this.scope + key; }
  /// The element id of the node a relationship names: one realized here, or
  /// (`#^`, a `RelationTarget` in an island's props) one of the page's.
  /** @param {string} key */
  related(key) {
    if (this.keys.has(key)) return this.scope + key;
    const id = key.startsWith("#^") && key.slice(2);
    return id && globalThis.document?.getElementById(id) ? id : null;
  }
  /** @param {unknown} node */
  root(node) { return this.element(node, { t: "root" }); }
  /** @param {any} node @param {unknown} flow */
  children(node, flow) {
    const outer = this.container;
    this.container = node.k;
    const elements = node.children.map((/** @type {unknown} */ child) => this.element(child, flow));
    this.container = outer;
    return elements;
  }

  /** @param {any} node @param {unknown} flow */
  element(node, flow) {
    const above = this.disabled;
    this.disabled = above || node.disabled;
    const element = this.placed(node, flow);
    this.disabled = above;
    return element;
  }

  /** @param {any} node @param {unknown} flow */
  placed(node, flow) {
    /** @param {any} element @param {string} kind @param {string} native @param {any} [text] */
    const leaf = (element, kind, native, text = null) => this.decorate(element, node, flow, kind, { t: "none" }, native, text);
    switch (node.kind) {
      case "label": {
        const level = node.a11y.role === "Heading" && node.a11y.level >= 1 && node.a11y.level <= 6 ? node.a11y.level : 0;
        return leaf(el(level ? "h" + level : "span", {}, node.text), "rn-label", level ? "Heading" + level : "Label", node.text);
      }
      case "button": return leaf(el("button", { type: "button" }, node.text), "rn-button", "Button", node.text);
      case "input": return leaf(el("input", { type: node.masked ? "password" : "text", name: node.k, value: node.value }), "rn-input", "TextInput");
      case "tabs": {
        const id = this.elementId(node.k);
        const element = el("div", { role: "tablist" });
        node.labels.forEach((/** @type {string} */ label, /** @type {number} */ index) => {
          const selected = index === node.selected;
          element.c.push(el("button", { type: "button", role: "tab", id: `${id}.${index}`, "aria-selected": selected, tabindex: selected ? 0 : -1, "data-i": index }, label));
        });
        return leaf(element, "rn-tabs", "TabList");
      }
      case "control": return this.control(node, flow);
      case "canvas": return leaf(el("div", {}, node.svg), "rn-canvas", "None");
      case "surface": return leaf(el("div", node.foreign && { "data-foreign": node.foreign }), "rn-surface", "None");
      case "grid": {
        const element = el("div");
        element.c = this.children(node, { t: "grid", columns: node.grid.columns.length });
        return this.decorate(element, node, flow, "rn-grid", { t: "grid", grid: node.grid }, "None", null);
      }
      case "column":
      case "row": {
        /** @type {Record<string, any>} */
        const inner = { t: node.kind, a: node.col.align_items };
        return this.linear(node, flow, inner, { t: "linear", style: node.col }, node.kind === "column" ? "rn-col" : "rn-row");
      }
      default:
        throw new Error("unknown node kind " + node.kind);
    }
  }

  /** @param {any} node @param {unknown} flow @param {unknown} inner @param {unknown} container @param {string} kind */
  linear(node, flow, inner, container, kind) {
    const role = node.a11y.role;
    const children = node.children;
    const list = role === "List" && children.length > 0 && children.every((/** @type {any} */ child) => child.a11y.role === "ListItem");
    const [tag, native] = role === "Dialog" ? ["dialog", "Dialog"] : list ? ["ul", "List"] : ["div", "None"];
    const element = el(tag);
    if (tag === "dialog") setAttr(element, "open", "");
    const items = this.children(node, inner).map((/** @type {unknown} */ item) => (list ? asListItem(item) : item));
    let classes = kind;
    if (node.virt) {
      classes = kind + " rn-vlist";
      const { item_count: count, extent: { Fixed, Estimated }, overscan } = node.virt, extent = Fixed ?? Estimated;
      const [axis, property] = node.virt.axis === "Horizontal" ? ["row", "width"] : ["column", "height"];
      const total = minOf(extent * count, 2 ** 53), long = total > LONGEST;
      /** @param {number} index */
      const offsetOf = (index) => minOf(extent * index, total);
      /** @param {number} index */
      const sizeOf = (index) => offsetOf(index + 1) - offsetOf(index);
      /** @type {number[]} */
      const indices = children.map((/** @type {any} */ child) => child.index), realized = indices.filter((index) => index != null);
      // The most items in a row are those that were asked for.
      let start = 0, from = 0, most = 0;
      realized.forEach((index, at) => {
        if (index !== realized[at - 1] + 1) from = at;
        if (at - from >= most) { most = at - from + 1; start = offsetOf(realized[from]); }
      });
      // A longer list's spacers are cut, and its items are placed from an
      // origin in its content (`scrolledTo`): one further off than that goes
      // is held at its end, and says where it is.
      const origin = long ? maxOf(0, floor(start / 2 ** 20) - 1) * 2 ** 20 : 0;
      const length = minOf(total - origin, long ? LONGEST : total);
      /** @param {number} length */
      const spacer = (length) => el("div", { "aria-hidden": true, class: `rn rn-spacer ${this.sheet.layout(`${property}:${length}px;`) ?? ""}` });
      let left = realized.reduce((sum, index) => sum + sizeOf(index), 0), end = 0;
      if (!items.length) element.c.push(spacer(0));
      items.forEach((/** @type {any} */ item, /** @type {number} */ at) => {
        const index = indices[at], before = end;
        let to = end;
        if (index != null) {
          const place = offsetOf(index) - origin;
          to = maxOf(end, minOf(place, length - left));
          if (to !== place) setAttr(item, "data-far", String(offsetOf(index)));
          end = to + sizeOf(index);
          left -= sizeOf(index);
        }
        if (!at || to > before) element.c.push(spacer(to - before));
        element.c.push(item);
      });
      element.c.push(spacer(maxOf(0, length - end)));
      // Axis, item count, item extent, overscan, and the origin when there
      // is one: what a scroll needs to compute the visible range
      // (`visibleRange`).
      setAttr(element, "data-vlist", `${axis} ${count} ${extent} ${overscan}${origin ? " " + origin : ""}`);
    } else {
      element.c.push(...items);
    }
    return this.decorate(element, node, flow, classes, container, native, null);
  }

  /** @param {any} node @param {unknown} flow */
  control(node, flow) {
    const control = node.control;
    const kind = /** @type {string} */ (tag(control));
    const data = isText(control) ? {} : control[kind];
    const { min, max, value } = data;
    /** @param {any} element @param {unknown} native @param {string} [kind] @param {any} [text] */
    const decorate = (element, native, kind = "rn-control", text = null) => this.decorate(element, node, flow, kind, { t: "none" }, native, text);
    switch (kind) {
      case "Checkbox":
      case "Toggle": {
        const input = el("input", { type: "checkbox" });
        if (data.checked ?? data.on) setAttr(input, "checked", "");
        if (kind === "Toggle") setAttr(input, "role", "switch");
        return this.labelledControl(node, flow, input, data.label, "CheckBox");
      }
      case "Radio": {
        const input = el("input", { type: "radio" });
        if (data.selected) setAttr(input, "checked", "");
        return this.labelledControl(node, flow, input, data.label, "RadioButton");
      }
      case "Slider": return decorate(el("input", { type: "range", min, max, value }), "Slider");
      case "Spinner": return decorate(el("input", { type: "number", min, max, step: 1, value }), "SpinButton");
      case "Progress": {
        const element = el("progress", { max: 100 });
        if (data.percent != null) setAttr(element, "value", String(data.percent));
        return decorate(element, "ProgressBar");
      }
      case "Select": return decorate(options(el("select"), data.options, data.selected, node.a11y.readonly), "ComboBox");
      case "ListBox": {
        const select = el("select", { size: minOf(10, maxOf(2, data.items.length)) });
        return decorate(options(select, data.items, data.selected, node.a11y.readonly), "List");
      }
      case "DatePicker": return decorate(el("input", { type: "date", value: dateText(data.date) }), "TextInput");
      case "Separator": return decorate(el("hr"), "Separator");
      case "Link": {
        const element = el("a");
        if (!this.disabled) setAttr(element, "href", safeUrl(data.href) ?? "#");
        element.c.push(data.text);
        return decorate(element, this.disabled ? "None" : "Link", undefined, data.text);
      }
      case "MultilineText": return decorate(el("textarea", {}, value), "TextInput", "rn-input");
      default:
        return decorate(el("div"), "None");
    }
  }

  /** @param {any} node @param {unknown} flow @param {unknown} input @param {string} label @param {unknown} native */
  labelledControl(node, flow, input, label, native) {
    setAttr(input, "id", this.elementId(node.k));
    if (native === "RadioButton") {
      // The radios of one container are one group (L7-F26).
      setAttr(input, "name", this.scope + (this.container ?? ""));
      setAttr(input, "value", node.k);
    } else setAttr(input, "name", node.k);
    if (this.disabled) setAttr(input, "disabled", "");
    this.accessibility(input, node, native, label);
    let wrapper = el("label");
    wrapper.c.push(input, label);
    wrapper = this.classes(wrapper, node, flow, "rn-control rn-check", { t: "none" }, "inline-flex");
    wrapper.k = node.k;
    return wrapper;
  }

  /** @param {any} element @param {any} node @param {unknown} flow @param {string} kind @param {any} container @param {unknown} native @param {any} visibleText */
  decorate(element, node, flow, kind, container, native, visibleText) {
    setAttr(element, "id", this.elementId(node.k));
    element.k = node.k;
    // A control posts under its key, whatever its kind (L7-F25).
    if (FIELDS.includes(element.t) && getAttr(element, "name") === null) setAttr(element, "name", node.k);
    const display = container.t === "grid" ? "grid" : container.t === "linear" ? "flex" : "revert";
    this.classes(element, node, flow, kind, container, display);
    if (this.disabled) {
      if (FORM_CONTROLS.includes(element.t)) setAttr(element, "disabled", "");
      else setAttr(element, "aria-disabled", "true");
    }
    const policy = gesturePolicy(node.input);
    if (policy) setAttr(element, "data-gestures", policy);
    if (node.masked && element.t !== "input") setAttr(element, "data-rn-secret", "");
    this.accessibility(element, node, native, visibleText);
    return element;
  }

  /** @param {HTMLElement} element @param {any} node @param {unknown} flow @param {string} kind @param {unknown} container @param {unknown} display */
  classes(element, node, flow, kind, container, display) {
    /** @type {any[]} */
    const classes = ["rn", kind];
    const layout = this.sheet.layout(layoutCss(node.layout, flow, container));
    if (layout) classes.push(layout);
    const visual = visualRules(node.style, node.opacity ?? 1, node.cursor);
    if (visual) classes.push(this.sheet.add("v", visual));
    // One class for the node's state styles and all its sets, in the order
    // they were added (`dom.rs`); one set alone keeps its build-time name.
    const declared = (node.sets || []).filter((/** @type {any} */ set) => set.d);
    const states = stateRules(node.states);
    const text = states + declared.map((/** @type {any} */ set) => set.rules).join("");
    if (text) classes.push(this.sheet.add("d", text, states || declared[1] ? undefined : declared[0].d));
    const rules = nodeRules(node.layout, flow, node.sets || [], display);
    if (rules) classes.push(this.sheet.add("n", rules));
    const deduped = classes.filter((name, index) => index === 0 || name !== classes[index - 1]);
    setAttr(element, "class", deduped.join(" "));
    if (node.hidden) setAttr(element, "hidden", "");
    if (node.layout.direction) setAttr(element, "dir", node.layout.direction === "Rtl" ? "rtl" : "ltr");
    if (node.command) setAttr(element, "data-command", node.command);
    if (node.shared) setAttr(element, "data-shared", node.shared);
    if (node.index != null) setAttr(element, "data-index", String(node.index));
    return element;
  }

  /** @param {any} element @param {any} node @param {unknown} native @param {string} visibleText */
  accessibility(element, node, native, visibleText) {
    const a11y = node.a11y;
    /** @param {string} name @param {unknown} value */
    const set = (name, value) => { if (value != null) setAttr(element, name, String(value)); };
    const role = roleKey(a11y);
    const unnamedGroup = a11y.role === "Group" && (a11y.name == null);
    if (role !== native && !unnamedGroup) {
      const name = ARIA_ROLES[a11y.role];
      set("role", name === undefined ? a11y.role.toLowerCase() : name);
    }
    if (a11y.role !== "Heading" || role !== native) set("aria-level", a11y.level);
    if (a11y.name != null && visibleText !== a11y.name && element.t !== "img") setAttr(element, "aria-label", a11y.name);
    set("aria-description", a11y.desc);
    set("data-automation-id", a11y.auto);
    const nativelyFocusable = NATIVE_FOCUSABLE.includes(element.t);
    if (a11y.focusable && !nativelyFocusable && native !== "TabList" && getAttr(element, "tabindex") === null) setAttr(element, "tabindex", "0");
    else if (!a11y.focusable && nativelyFocusable && !FIELDS.includes(element.t)) setAttr(element, "tabindex", "-1");
    const type = element.t === "input" && getAttr(element, "type");
    const nativeValue = ["progress", "select", "textarea"].includes(element.t) || ["range", "number", "text", "password", "date"].includes(type);
    if (a11y.value && !nativeValue) {
      const { range } = a11y.value;
      if (range) ["min", "max", "now"].forEach((which, index) => set("aria-value" + which, fixed3(range[index])));
      else if (!node.masked) set("aria-valuetext", a11y.value.text);
    }
    if (a11y.checked && !ticks(type)) set("aria-checked", a11y.checked);
    set("aria-expanded", a11y.expanded);
    set("aria-selected", a11y.selected);
    // HTML does nothing with `readonly` on a tick, a slider or a select, and
    // ARIA knows no read-only radio.
    if (a11y.readonly) {
      if (type === "radio") set("aria-disabled", true);
      else {
        const held = FORM_CONTROLS.includes(element.t) && element.t !== "select" && !["checkbox", "range"].includes(type);
        if (held) set("readonly", "");
        // Chromium tells nobody of a date that has the first alone.
        if (!held || type === "date") set("aria-readonly", true);
      }
    }
    if (a11y.required) FORM_CONTROLS.includes(element.t) ? set("required", "") : set("aria-required", true);
    if (a11y.busy) set("aria-busy", true);
    if (a11y.live) set("aria-live", a11y.live);
    if (a11y.position) { set("aria-posinset", a11y.position[0]); set("aria-setsize", a11y.position[1]); }
    /** @param {string[]} [keys] */
    const ids = (keys = []) => keys.map((key) => this.related(key)).filter(Boolean).join(" ") || null;
    set("aria-labelledby", a11y.labelledby && ids([a11y.labelledby]));
    set("aria-describedby", ids(a11y.describedby));
    set("aria-controls", ids(a11y.controls));
  }
}

/** @param {any} select @param {any[]} items @param {unknown} selected @param {boolean} held */
function options(select, items, selected, held) {
  if (selected == null) {
    select.c.push(el("option", { value: "", selected: "", disabled: "", hidden: "" }));
  }
  items.forEach((/** @type {string} */ text, /** @type {number} */ index) => {
    select.c.push(el("option", { value: index, ...(selected === index ? { selected: "" } : held && { disabled: "" }) }, text));
  });
  return select;
}

/** @param {any} item */
function asListItem(item) {
  if (["span", "div", "h1", "h2", "h3", "h4", "h5", "h6"].includes(item.t)) {
    item.t = "li";
    item.a = item.a.filter((/** @type {any} */ [name, value]) => !(name === "role" && value === "listitem"));
    return item;
  }
  const wrapper = el("li", { class: "rn" }, item);
  wrapper.k = item.k;
  delete item.k;
  return wrapper;
}

/// The longest content a virtual list is given, its spacers included. A
/// browser makes no element longer than 2^25 pixels of the screen, so this
/// holds where a pixel is up to eight of them (the display's scale times
/// the zoom); past that the list's end is out of reach.
const LONGEST = 2 ** 22;

/// How far into its content each virtual list is scrolled, and where its
/// element stood then: a scroll moves the one by as much as the other. No
/// second one where the element is yet to be put there.
/** @type {WeakMap<HTMLElement, [number, number?]>} */
const places = new WeakMap();

/** @param {Map<any, any>} attrs */
const originOf = (attrs) => attrs.get("data-vlist")?.split(" ")[4];

/// What a virtual list's `data-vlist` says, and how far into its content it
/// is scrolled. One longer than `LONGEST` holds only what is around its
/// items, and neither end of that is the list's own: a scroll bar taken to
/// its end, or End pressed, goes some two million pixels on. A list that is
/// not displayed stands nowhere, and is where it was.
/** @param {HTMLElement} list */
function scrolledTo(list) {
  const [axis, ...numbers] = (list.getAttribute("data-vlist") || "").split(" ");
  const [count = 0, extent = 0, overscan = 0, origin = 0] = numbers.map(Number);
  const [side, view] = axis === "row" ? /** @type {const} */ (["scrollLeft", list.clientWidth]) : /** @type {const} */ (["scrollTop", list.clientHeight]);
  // Right to left, `scrollLeft` runs from zero down (L7-F30).
  const at = () => abs(list[side]);
  let [offset, stood] = places.get(list) ?? [origin + at(), at()];
  if (list.getClientRects().length) {
    if (stood == null) {
      offset = minOf(offset, count * extent - view);
      list[side] = (offset - origin) * (axis === "row" && getComputedStyle(list).direction === "rtl" ? -1 : 1);
      stood = at();
    }
    offset = maxOf(0, offset + at() - stood);
    places.set(list, [offset, at()]);
  }
  return { count, extent, overscan, view, offset };
}

/// Has a virtual list show its content from `offset` on, and ask for the
/// items there, once it has a size: CSS alone may display it, which nothing
/// else tells of. Some browsers tell of a list without one too. The items
/// in a frame of their own: what an observer resizes, others hear of too
/// late, an error on `window`. The list alone holds its observer, which so
/// goes with it. `first` is done to it then, before.
/** @param {HTMLElement} list @param {number} offset @param {(list: HTMLElement) => void} [first] */
function putAt(list, offset, first) {
  places.set(list, [offset]);
  new ResizeObserver((_, observer) => {
    if (!list.clientHeight) return;
    observer.disconnect();
    first?.(list);
    scrolledTo(list);
    requestAnimationFrame(() => list.dispatchEvent(new Event("scroll")));
  }).observe(list);
}

/// What the page was left with that is yet to be given back: the state of
/// each island that has not begun, by its index, and the places of their
/// virtual lists, by element id.
/** @type {{ states: Record<string, any>, lists: Record<string, [number, number?] | undefined>, reloaded?: boolean }} */
let owed = { states: {}, lists: {} };

/// Takes what the page on screen says of itself (`rn-data`), whose it is
/// among it, and then what entry `id` was left with, which it returns: of the
/// same person alone. A reload by the runtime itself is the one there was at
/// the page, whatever a server that was started anew calls them; what it was
/// left with is for the next page to load, or for none.
/** @param {unknown} id @param {any} declared */
function owe(id, declared) {
  Object.assign(config, declared.config);
  forgetOtherOwners();
  let entry = null;
  try {
    const text = sessionStorage.getItem("rn:restore") || "[]";
    // First, since what another build wrote may be no JSON.
    sessionStorage.removeItem("rn:restore");
    const [of, left] = decoded(text);
    if (of === id) entry = left;
  // May fail: storage refused.
  } catch {}
  const reloaded = Boolean(entry);
  try { entry ??= decoded(sessionStorage.getItem(keptAs("entry", id)) || "null"); } catch {}
  owed = { states: {}, lists: {}, ...entry, reloaded };
  return entry;
}

/// What was seen to scroll, and whether it does so by itself: a focus moves
/// what only clips as well. From the page's head on, if the page has a list
/// (`NOTE_SCROLLING` in `page.rs`).
/** @type {Map<HTMLElement, boolean>} */
const scrolled = /** @type {any} */ (globalThis).rnScrolled ?? new Map();

/** @param {HTMLElement} box */
const scrolls = (box) => getComputedStyle(box).overflowY === "auto";

/// Notes that `box` was seen to scroll, and forgets what is gone.
/** @param {any} box */
function saw(box) {
  if (box === document) return;
  if (!scrolled.has(box)) for (const other of scrolled.keys()) if (!other.isConnected) scrolled.delete(other);
  scrolled.set(box, scrolls(box));
}

/// Puts `box` at its start: a browser leaves it where it was while it is
/// `hidden`, and else puts it back there once it scrolls again. What a style
/// sheet says may be important too.
/** @param {HTMLElement} box */
function toStart(box) {
  const own = box.style.cssText;
  box.style.setProperty("overflow", "hidden", "important");
  box.scrollTo(0, 0);
  box.style.cssText = own;
}

/// What stops scrolling is at its start, and is there when it scrolls again;
/// also what is in something hidden, which nothing moves until it is shown.
/// `did` is whether `box` scrolled before.
/** @param {HTMLElement} box @param {boolean} did */
function follow(box, did) {
  const does = scrolls(box);
  if (scrolled.has(box)) scrolled.set(box, does);
  if (did && !does) {
    toStart(box);
    putAt(box, 0, toStart);
  }
}

/// Where `list` is (`places`), or where it was left if nobody has scrolled
/// it since. A browser puts an element back itself, no further than where it
/// stood, which counted from an origin this page does not have: one that
/// stands anywhere else a person has scrolled, and one at its start too if
/// it was seen to scroll.
/** @param {HTMLElement} list @returns {[number, number?]} */
function standing(list) {
  scrolledTo(list);
  const now = places.get(list) ?? [0], was = owed.lists[list.id];
  return was && (now[1] ? abs(now[1] - (was[1] ?? 0)) < 1 : !scrolled.has(list)) ? was : now;
}

/// Notes where the lists of the island `scope` are, and with `put` gives
/// each its place back: at once, before a frame shows it elsewhere or a
/// person scrolls it from there. One that nobody ever scrolled stays where
/// the page has it.
/** @param {string} scope @param {boolean} [put] */
function putBack(scope, put) {
  for (const list of /** @type {NodeListOf<HTMLElement>} */ (document.querySelectorAll(`[data-vlist][id^="${scope}"]`))) {
    owed.lists[list.id] ??= [0];
    const [to, stood] = owed.lists[list.id] = standing(list);
    if (put && (to || stood != null)) { putAt(list, to); scrolledTo(list); }
  }
  if (put) for (const id in owed.lists) if (id.startsWith(scope)) delete owed.lists[id];
}

/// The items a scrolled virtual list should realize: those its viewport
/// shows plus its overscan, as `VirtualRange::compute` computes them.
/** @param {HTMLElement} list */
export function visibleRange(list) {
  const { count, extent, overscan, view, offset } = scrolledTo(list);
  if (!(count > 0) || !(extent > 0)) return null;
  /** @param {number} pixel */
  const itemAt = (pixel) => minOf(count - 1, floor(pixel / extent));
  return { first: maxOf(0, itemAt(offset) - overscan), last_exclusive: minOf(count, itemAt(offset + maxOf(1, view) - 1) + 1 + overscan) };
}

/// Normalizes an element to its serialized form (the form the Rust side's
/// JSON has): no empty attribute or child lists, no undefined key.
/** @param {any} element */
export function normalize(element) {
  if (isText(element)) return element;
  /** @type {Record<string, any>} */
  const out = { t: element.t };
  if (element.k != null) out.k = element.k;
  if (element.a?.length) out.a = element.a.map((/** @type {any} */ [name, value]) => [name, value]);
  // An empty text is no node once parsed: it is no child here either.
  const children = (element.c || []).filter((/** @type {unknown} */ child) => child !== "");
  if (children.length) out.c = children.map(normalize);
  return out;
}

/// Realizes `node` as a tree's root (or, with `flow`, as a child laid out
/// in it) with element ids prefixed by `scope`: `{ element, sheet }`.
/** @param {unknown} node @param {string} [scope] @param {unknown} [flow] */
export function realize(node, scope = "", flow = { t: "root" }) {
  const sheet = new Sheet();
  const realizer = new Realizer(sheet, scope, node);
  // An island in a disabled container is disabled with it.
  realizer.disabled = Boolean(/** @type {any} */ (flow).disabled);
  const element = realizer.element(node, flow);
  return { element: normalize(element), sheet };
}

// ------------------------------------------- node builders (generated) ----

export function layout() { return { width: "Fill", height: "Auto", margin: insets(0, 0, 0, 0), align_self: null, constraints: { min_width: 0, max_width: null, min_height: 0, max_height: null }, direction: null, grid: null }; }
export function containerStyle() { return { padding: insets(24, 24, 24, 24), gap: 12, align_items: "Stretch", overflow: "Clip" }; }
/** @param {string} role @param {boolean} [focusable] @returns {any} */
export function a11y(role, focusable = false) {
  return { role, level: null, name: null, desc: null, auto: null, focusable, value: null, checked: null, expanded: null, selected: null, readonly: false, required: false, busy: false, live: null, position: null, labelledby: null, describedby: [], controls: [] };
}
/** @param {number} level */
export function heading(level) { const info = a11y("Heading"); info.level = level; return info; }

/** @param {string} kind @param {string} key @param {unknown} layoutStyle @param {unknown} info @param {Record<string, unknown>} own @returns {any} */
function base(kind, key, layoutStyle, info, own) {
  return { k: String(key), kind, layout: layoutStyle ?? layout(), a11y: info, style: null, states: null, opacity: 1, cursor: null, hidden: false, disabled: false, command: null, shared: null, index: null, sets: [], ...own };
}

/** @param {string} key @param {string} text @param {unknown} layoutStyle */
export function label(key, text, layoutStyle) { return base("label", key, layoutStyle, a11y("Label"), { text: String(text) }); }
/** @param {string} key @param {string} text @param {unknown} layoutStyle */
export function button(key, text, layoutStyle) { return base("button", key, layoutStyle, a11y("Button", true), { text: String(text) }); }
/** @param {string} key @param {unknown} value @param {unknown} layoutStyle */
export function textInput(key, value, layoutStyle) { return base("input", key, layoutStyle, a11y("TextInput", true), { value: String(value), masked: false }); }
/** @param {string} key @param {any[]} labels @param {unknown} selected @param {unknown} layoutStyle */
export function tabBar(key, labels, selected, layoutStyle) { return base("tabs", key, layoutStyle, a11y("TabList", true), { labels: labels.map(String), selected }); }
/** @param {string} kind @returns {(key: string, children: any[], layoutStyle: unknown, style?: unknown) => any} */
const linear = (kind) => (key, children, layoutStyle, style) => base(kind, key, layoutStyle, a11y("Group"), { col: style ?? containerStyle(), virt: null, children: flatten(children) });
export const column = linear("column"), row = linear("row");
/** @param {string} key @param {unknown} gridStyle @param {unknown} layoutStyle @param {any[]} children */
export function grid(key, gridStyle, layoutStyle, children) { return base("grid", key, layoutStyle, a11y("Group"), { grid: gridStyle, children: flatten(children) }); }
/** @param {string} key @param {any[]} list @param {unknown} layoutStyle @param {any[]} children */
export function virtualList(key, list, layoutStyle, children) { const node = column(key, children, layoutStyle); node.virt = list; return node; }

/// `Control::normalized`: a control's data with only what a host can show.
/** @param {string} kind @param {any} data */
function normalized(kind, data) {
  if (kind === "Slider" || kind === "Spinner") {
    const min = minOf(data.min, data.max), max = maxOf(data.min, data.max);
    return { ...data, value: minOf(maxOf(data.value, min), max), min, max };
  }
  if (kind === "Progress" && data.percent != null) return { ...data, percent: minOf(data.percent, 100) };
  const list = data.options ?? data.items;
  if (list && data.selected != null && data.selected >= list.length) return { ...data, selected: null };
  return data;
}

/// A control node, with the accessibility `Control::accessibility` gives it.
/** @param {string} key @param {any} value @param {unknown} layoutStyle */
export function control(key, value, layoutStyle) {
  const kind = /** @type {string} */ (tag(value));
  const data = isText(value) ? {} : normalized(kind, value[kind]);
  /** @type {Record<string, any>} */
  const roles = { Checkbox: "CheckBox", Toggle: "CheckBox", Radio: "RadioButton", Slider: "Slider", Progress: "ProgressBar", Select: "ComboBox", ListBox: "List", DatePicker: "TextInput", MultilineText: "TextInput", Spinner: "SpinButton", Separator: "Separator", Link: "Link", Image: "Image" };
  const info = a11y(roles[kind], !["Progress", "Separator", "Image"].includes(kind));
  const list = data.options ?? data.items;
  const tick = { Checkbox: "checked", Toggle: "on", Radio: "selected" }[kind];
  if (tick) { info.name = data.label; info.checked = data[tick] ? "true" : "false"; }
  else if (kind === "Slider" || kind === "Spinner") info.value = { range: [fround(data.min), fround(data.max), fround(data.value), 1] };
  else if (kind === "Progress") { if (data.percent != null) info.value = { range: [0, 100, data.percent, 1] }; else info.busy = true; }
  else if (list) { if (data.selected != null) info.value = { text: list[data.selected] }; }
  else if (kind === "DatePicker") info.value = { text: dateText(data.date) };
  else if (kind === "MultilineText") info.value = { text: data.value };
  else if (kind === "Link") info.name = data.text;
  return base("control", key, layoutStyle, info, { control: isText(value) ? value : { [kind]: data } });
}

/// `IntoChildren`: a node, or anything iterable over nodes.
/** @param {any[]} children */
export function flatten(children) {
  /** @type {any[]} */
  const out = [];
  /** @param {unknown} child */
  const visit = (child) => {
    if (child == null) return;
    if (Array.isArray(child)) child.forEach(visit);
    // An iterator of children (`items.iter().map(..)` in markup).
    else if (child instanceof It) for (const item of child) visit(item);
    else out.push(child);
  };
  visit(children);
  return out;
}

/** @param {any} target @param {any[]} children */
export function extendChildren(target, children) { for (const child of flatten(children)) target.push(child); }

// Modifiers: each returns the node, as the builder methods do.
/** @param {string} field @returns {(node: any, value: unknown) => any} */
const setter = (field) => (node, value) => { node[field] = value; return node; };
export const disabled = setter("disabled"), hidden = setter("hidden"), withAccessibility = setter("a11y"), withStyle = setter("style"),
  withCursor = setter("cursor"), withInput = setter("input"), withItemIndex = setter("index");
/** @param {any} node @param {unknown} value */
export function masked(node, value) { if (node.kind === "input" || node.children) node.masked = value; return node; }
/** @param {any} node @param {unknown} set */
export function withClass(node, set) { node.sets.push(set); return node; }
/** @param {any} node @param {any} state @param {unknown} style */
export function withStateStyle(node, state, style) { node.states = node.states ?? { hover: null, focus: null, active: null, disabled: null }; node.states[state] = style; return node; }
/** @param {any} node @param {any} value */
export function withOpacity(node, value) { node.opacity = fround(minOf(1, maxOf(0, value))); return node; }
export function inputInterest() { return { pointer: false, wheel: false, gestures: false, drop_target: false, gamepad: false, policy: "Exclusive" }; }
/** @param {any} node @param {string} key */
export function withSharedId(node, key) { node.shared = String(key); return node; }

// --------------------------------------------------------------- DOM ----

const SVG = "http://www.w3.org/2000/svg";
/** @type {Record<string, any>} */
const PROPERTIES = { value: "value", checked: "checked", selected: "selected", open: "open" };

/// The host objects this runtime has realized: elements created, counted
/// for the inspection protocol's lifetimes (`inspect`). The server's markup
/// an island adopts is counted when the page starts.
/** @type {Record<string, any>} */
const census = { created: 0 };

/// Creates the DOM for an element.
/** @param {any} element @param {boolean} [svg] */
export function create(element, svg = false) {
  if (isText(element)) return document.createTextNode(element);
  if ((element.a || []).some((/** @type {any} */ [name]) => name === "id")) census.created++;
  const tag = tagOf(element.t);
  const inSvg = svg || tag === "svg";
  /** @type {any} */
  const node = inSvg ? document.createElementNS(SVG, tag) : document.createElement(tag);
  for (const [name, given] of element.a || []) {
    const value = name === "xmlns" || isSecret(element, name) ? null : attrValue(tag, name, given);
    if (value !== null) node.setAttribute(name, value);
  }
  for (const child of element.c || []) node.appendChild(create(child, inSvg));
  if (element.t === "input" && getAttr(element, "value") !== null) node.value = getAttr(element, "value");
  return node;
}

/** @param {any} element @param {string} name */
function getAttr(element, name) {
  const pair = (element.a || []).find((/** @type {any} */ entry) => entry[0] === name);
  return pair ? pair[1] : null;
}

/// Whether attribute `name` holds a secret: the value of a password input,
/// which is the input's property only, never an attribute that a copy of the
/// page's markup would hold (`Element::is_secret`).
/** @param {any} element @param {string} name */
function isSecret(element, name) {
  return name === "value" && element.t === "input" && getAttr(element, "type") === "password";
}

/// Whether `element` has in it a password input, empty or not, or a node that
/// draws its own text and says that it is a secret (`Node::masked`).
/** @param {any} element @returns {boolean} */
function hasSecret(element) {
  return !isText(element) && (isSecret(element, "value") || getAttr(element, "data-rn-secret") !== null || (element.c || []).some(hasSecret));
}

/// Gives the password inputs of adopted markup their values, which the
/// markup leaves out; one that was typed in meanwhile keeps what it holds.
/** @param {any} dom @param {any} element */
export function fillSecrets(dom, element) {
  if (isText(element)) return;
  if (isSecret(element, "value")) {
    if (dom.value === "") dom.value = getAttr(element, "value") ?? "";
    return;
  }
  const childNodes = nodesOf(dom);
  (element.c || []).forEach((/** @type {any} */ child, /** @type {number} */ index) => { if (childNodes[index]) fillSecrets(childNodes[index], child); });
}

/// The elements and texts in `dom`: what an element's children stand for.
/** @param {any} dom @returns {any[]} */
function nodesOf(dom) { return [...dom.childNodes].filter((node) => node.nodeType === 1 || node.nodeType === 3); }

/** @param {any} old @param {any} next */
function sameNode(old, next) {
  if (isText(old) || isText(next)) return typeof old === typeof next;
  return old.t === next.t && (old.k ?? null) === (next.k ?? null);
}

/// Told of each node that `patch` takes from the page, before it does.
/** @type {(dom: any) => void} */
let going = () => {};

/// Patches `dom` (realizing `old`) to realize `next`; returns the node now
/// in its place.
/** @param {any} dom @param {any} old @param {any} next @param {boolean} [svg] */
export function patch(dom, old, next, svg = false) {
  if (isText(next)) {
    if (old !== next) dom.nodeValue = next;
    return dom;
  }
  if (!sameNode(old, next)) {
    const replacement = create(next, svg);
    going(dom);
    dom.replaceWith(replacement);
    return replacement;
  }
  const inSvg = svg || next.t === "svg";
  /** @type {Map<any, any>} */
  const oldAttrs = new Map(old.a || []);
  /** @type {Map<any, any>} */
  const nextAttrs = new Map(next.a || []);
  // A virtual list whose origin moves goes on showing what it shows.
  if (originOf(nextAttrs) !== originOf(oldAttrs)) putAt(dom, scrolledTo(dom).offset);
  for (const [name] of oldAttrs) if (!nextAttrs.has(name)) {
    dom.removeAttribute(name);
    // A progress without a value shows none, and one of "" shows nought.
    if (PROPERTIES[name] && name in dom && next.t !== "progress") dom[PROPERTIES[name]] = name === "value" ? "" : false;
  }
  for (const [name, value] of nextAttrs) {
    if (name === "xmlns") continue;
    const allowed = attrValue(tagOf(next.t), name, value);
    if (allowed === null) { dom.removeAttribute(name); continue; }
    if (isSecret(next, name)) dom.removeAttribute(name);
    else if (oldAttrs.get(name) !== value || isSecret(old, name)) {
      // Asked of what may have scrolled alone, as it has the page styled at
      // once. A focus scrolls to its element before any event tells of it.
      const asked = name === "class" && (scrolled.has(dom) || dom.contains(document.activeElement));
      const did = asked && scrolls(dom);
      dom.setAttribute(name, allowed);
      if (asked) follow(dom, did);
    }
    if (name === "value" && dom.value !== value) setValueKeepingSelection(dom, value);
    if (name === "checked" && !dom.checked) dom.checked = true;
    if (name === "selected" && !dom.selected) dom.selected = true;
  }
  if (next.t === "textarea") {
    const text = (next.c || []).join("");
    if (dom.value !== text) setValueKeepingSelection(dom, text);
    return dom;
  }
  patchChildren(dom, old.c || [], next.c || [], inSvg);
  if (places.get(dom)?.length === 1) scrolledTo(dom);
  return dom;
}

/** @param {any} dom @param {any} value */
function setValueKeepingSelection(dom, value) {
  const focused = dom === document.activeElement && typeof dom.selectionStart === "number";
  const [start, end] = focused ? [dom.selectionStart, dom.selectionEnd] : [0, 0];
  dom.value = value;
  if (focused) {
    // May fail: not a text control.
    try { dom.setSelectionRange(minOf(start, value.length), minOf(end, value.length)); } catch {}
  }
}

/** @param {any} parent @param {any} old @param {any} next @param {boolean} svg */
function patchChildren(parent, old, next, svg) {
  /** @type {any[]} */
  const doms = [...parent.childNodes];
  /** @type {Map<any, any>} */
  const byKey = new Map();
  old.forEach((/** @type {any} */ child, /** @type {number} */ index) => {
    if (!isText(child) && child.k != null) byKey.set(child.k, index);
  });
  const used = new Set();
  const placed = next.map((/** @type {any} */ child, /** @type {any} */ position) => {
    let match = -1;
    if (!isText(child) && child.k != null) {
      const index = byKey.get(child.k);
      if (index !== undefined && !used.has(index) && sameNode(old[index], child)) match = index;
    } else if (position < old.length && !used.has(position) && sameNode(old[position], child)
      && (typeof old[position] === "string" || old[position].k == null)) {
      match = position;
    }
    if (match < 0) return create(child, svg);
    used.add(match);
    return patch(doms[match], old[match], child, svg);
  });
  // What is not ours, or no longer, goes. Of the rest as few as can be are
  // moved, and never the child holding the focus: a moved element loses its
  // focus and scroll position, and a frame in it loads again (L7-F31).
  const ours = new Set(placed);
  for (const dom of doms) if (!ours.has(dom)) { going(dom); dom.remove(); }
  /** @type {Map<Node, number>} */
  const places = new Map([...parent.childNodes].map((dom, index) => [dom, index]));
  const active = parent.getRootNode().activeElement;
  const held = active ? placed.findIndex((/** @type {HTMLElement} */ dom) => places.has(dom) && dom.contains(active)) : -1;
  const stay = staying(placed.map((/** @type {HTMLElement} */ dom) => places.get(dom) ?? -1), held);
  // Where the browser can, a move keeps all of that.
  const move = parent.moveBefore ?? parent.insertBefore;
  for (let index = placed.length - 1; index >= 0; index--) {
    const dom = placed[index];
    if (!stay.has(index)) (places.has(dom) ? move : parent.insertBefore).call(parent, dom, placed[index + 1] ?? null);
  }
}

/// The children that need not move, by their new index: the longest run
/// whose old `places` (-1: a new child) already increase, with the child at
/// `held` in it.
/** @param {number[]} places @param {number} held */
function staying(places, held) {
  /** @type {number[]} */
  const ends = [];
  /** @type {number[]} */
  const before = [];
  places.forEach((place, index) => {
    if (place < 0 || (held >= 0 && index !== held && (index < held) !== (place < places[held]))) return;
    let [low, high] = [0, ends.length];
    while (low < high) {
      const middle = (low + high) >> 1;
      if (places[ends[middle]] < place) low = middle + 1; else high = middle;
    }
    before[index] = ends[low - 1] ?? -1;
    ends[low] = index;
  });
  const stay = new Set();
  for (let index = ends[ends.length - 1] ?? -1; index >= 0; index = before[index]) stay.add(index);
  return stay;
}

/// Where a server-rendered element and a realized one first differ, or
/// `null` when they agree (the attach check: a mismatch is a bug in one of
/// the two realizers, reported and repaired, never silent). It names the
/// place, never what is there: that may be what a person typed.
/** @param {any} dom @param {any} element @param {string} [path] @returns {any} */
export function mismatch(dom, element, path = "") {
  if (isText(element)) {
    return dom && dom.nodeType === 3 && dom.nodeValue === element ? null : `${path}: text`;
  }
  if (!dom || dom.nodeType !== 1 || dom.localName !== element.t) return `${path}: <${element.t}>`;
  for (const [name, value] of element.a || []) {
    if (name === "xmlns" || isSecret(element, name)) continue;
    // An image is at an address or in the element, by what room its server had:
    // that alone draws nothing else anew (L7-F17).
    if (dom.getAttribute(name) !== value) return path && /^im.*(src|href)/.test(element.t + name) ? (dom.replaceWith(create(element, dom.href)), null) : `${path}/${element.t}: @${name}`;
  }
  const children = element.c || [];
  const childNodes = nodesOf(dom);
  if (element.t === "textarea") return null;
  if (childNodes.length !== children.length) return `${path}/${element.t}: ${children.length} children but ${childNodes.length}`;
  for (let i = 0; i < children.length; i++) {
    const difference = mismatch(childNodes[i], children[i], `${path}/${element.t}[${i}]`);
    if (difference) return difference;
  }
  return null;
}

// --------------------------------------------------------- islands ----

/** @type {any} */
let styles = null;
const inserted = new Set();

/** @param {any} sheet */
export function applySheet(sheet) {
  if (!has("document")) return;
  if (!styles) {
    styles = new CSSStyleSheet();
    document.adoptedStyleSheets = [...document.adoptedStyleSheets, styles];
  }
  for (const [name, rule] of sheet.entries()) {
    if (inserted.has(name)) continue;
    inserted.add(name);
    try { styles.insertRule(rule, styles.cssRules.length); } catch (error) { console.error("rn: a rule did not parse", rule, error); }
  }
}

const KEYS = "Enter Tab Escape Backspace ArrowLeft ArrowRight ArrowUp ArrowDown Delete Insert Home End PageUp PageDown".split(" ");

/** @param {any} event */
export function keyCode(event) {
  if (event.key === " ") return "Space";
  if (KEYS.includes(event.key)) return event.key;
  const fn = /^F(\d{1,2})$/.exec(event.key);
  if (fn) return { Function: Number(fn[1]) };
  if ([...event.key].length === 1) {
    // `KeyCode::Character`: with a command modifier held, a key that types
    // another script is the Latin letter it has on the keyboard. AltGr is
    // no command modifier: Windows says Ctrl and Alt are held with it.
    const command = (event.ctrlKey || event.altKey || event.metaKey) && !event.getModifierState?.("AltGraph");
    const letter = command && event.key > "\u007f" ? /^Key([A-Z])$/.exec(event.code ?? "") : null;
    return { Character: letter ? letter[1].toLowerCase() : event.key };
  }
  return { Unknown: event.keyCode || 0 };
}

/** @type {Record<string, any>} */
const POINTER_KINDS = { mouse: "Mouse", touch: "Touch", pen: "Pen" };
// `PointerEvent.button`'s numbering; `buttons` is already the framework's
// bit set (primary 1, secondary 2, middle 4, back 8, forward 16).
/** @type {any[]} */
const POINTER_BUTTONS = ["Primary", "Middle", "Secondary", "Back", "Forward"];

/// A DOM pointer event as the framework's `PointerEvent`, in the target's
/// own coordinates.
/** @param {any} event @param {HTMLElement} element @param {unknown} [samples] */
export function pointerOf(event, element, samples = true) {
  const box = rectOf(element);
  const changed = event.type === "pointerdown" || event.type === "pointerup";
  const pen = event.pointerType === "pen";
  const turn = 2 * Math.PI;
  const around = (/** @type {number} */ angle) => fround(((angle % turn) + turn) % turn);
  // Pointer Events level 3: altitude and azimuth where the browser has them,
  // converted from tilt-X/tilt-Y where it has only those.
  /** @type {any} */
  let tilt = null;
  if (pen && typeof event.altitudeAngle === "number") {
    tilt = [fround(event.altitudeAngle), around(event.azimuthAngle)];
  } else if (pen && (event.tiltX || event.tiltY)) {
    const [x, y] = [event.tiltX, event.tiltY].map((angle) => tan(angle * Math.PI / 180));
    tilt = [fround(Math.atan(1 / Math.hypot(x, y))), around(Math.atan2(y, x))];
  }
  /** @param {unknown} list */
  const more = (list) => samples && typeof list === "function" ? list.call(event).map((/** @type {unknown} */ sample) => pointerOf(sample, element, false)) : [];
  return {
    tilt,
    roll: pen && event.twist ? fround(event.twist * Math.PI / 180) : null,
    hover: null,
    coalesced: more(event.getCoalescedEvents),
    predicted: more(event.getPredictedEvents),
    pointer_id: event.pointerId,
    kind: POINTER_KINDS[event.pointerType] ?? "Mouse",
    position: { x: Math.round(event.clientX - box.left), y: Math.round(event.clientY - box.top) },
    button: changed ? POINTER_BUTTONS[event.button] ?? null : null,
    buttons: event.buttons & 31,
    modifiers: modifiersOf(event),
    pressure: pen ? fround(minOf(1, maxOf(0, event.pressure))) : null,
    region: null,
  };
}

/// Whether the pointer button set `bits` holds `button`.
/** @param {number} bits @param {any} button */
export function hasButton(bits, button) {
  return (bits & ((/** @type {any} */ ({ Primary: 1, Secondary: 2, Middle: 4, Back: 8, Forward: 16 }))[button] ?? 0)) !== 0;
}

/** @type {Record<string, any>} */
export const config = { fns: {}, base: "", csrf: null, assets: "/_rn/", version: null };
/** @type {any[]} */
export const islands = [];
/// The page on screen: another one each time a page is left (`teardown`).
let page = 0;

/// Says `name` of the page, for its stylesheet and scripts.
const mark = (/** @type {string} */ name) => document.documentElement.setAttribute(name, "");

/// Tells the page's own scripts of `name`.
/** @param {string} name @param {unknown} [detail] */
const tell = (name, detail) => { document.dispatchEvent(new CustomEvent(name, { detail })); };

/// Puts `host` in its place on the page `of`, whose former host ends. A host
/// that comes once its page was left (its module loaded late) ends instead:
/// nothing else writes `islands`.
/** @param {any} host @param {number} of @returns {boolean} */
function place(host, of) {
  if (of !== page) { host.end?.(); return false; }
  const former = islands[host.index];
  if (former !== host) former?.end?.();
  islands[host.index] = host;
  return true;
}
/** @type {Map<any, any>} */
const topics = new Map();
/// Who hears of which topic, an island of a custom element too, and as what.
/** @type {Set<[any, string, (value: any) => any]>} */
const subscribers = new Set();

/// Whether a person's text goes to `element` itself, a canvas editor: it says
/// it is a text input, is none of the browser's, and takes text now.
/** @param {any} element @returns {boolean} */
const typedIn = (element) => Boolean(element?.matches?.("[role=textbox]:not(a,button,input,textarea,[aria-readonly=true],[aria-disabled=true])"));

/// `text` in the pieces a Backspace takes, which are a person's characters
/// (grapheme clusters), or code points in a browser that cannot tell them.
/// The space an input method's text begins with (`fill`) is one of its own,
/// whatever joins it; one that was typed after it is not.
/** @param {string} text @returns {string[]} */
const letters = (text) => {
  const own = text[0] === " " ? " " : "";
  const rest = text.slice(own.length);
  const { Segmenter } = /** @type {any} */ (Intl);
  return [...own, ...(Segmenter ? Array.from(new Segmenter().segment(rest), (/** @type {any} */ { segment }) => segment) : rest)];
};

/// A field nobody sees, for what is typed in the node `shadow` is of. The
/// first one there is the keyboard's. A composition may still be open in it
/// when its text is of no use any more (a press, the focus gone). Safari takes
/// no more text then if that field is changed, or is gone before it has said
/// that the composition is over: so the field is retired. It stays as it is
/// until then, however long that is, another is the first, and what it says
/// goes nowhere, for good. To end the word Safari gives it the focus back for
/// a moment, which is no person's coming (`gate`): what the person was in gets
/// it again (`person`). The word is right however long that takes (`refuse`).
/** @param {any} shadow */
const hiddenField = (shadow) => {
  const field = create(el("textarea", { spellcheck: false, autocorrect: "off", autocapitalize: "off" }));
  // Whether no composition is open in it.
  field.rests = true;
  field.retire = () => {
    if (field.rests || field.retired) return;
    field.retired = true;
    given = field;
    // The Tab key and a screen reader pass it, and it keeps no room (`edit`).
    field.tabIndex = -1;
    field.ariaHidden = "true";
    // Safari shows it as it gives it the focus: it stays where it was seen.
    field.style.cssText += `;position:fixed;left:0;top:clamp(0px,${rectOf(field).y}px,50%)`;
    const next = hiddenField(shadow);
    shadow.prepend(next);
    if (shadow.activeElement === field) person = next;
  };
  // Gives the focus to what the person was in, if this field has it.
  field.back = () => {
    // The page may have taken it out, or moved it, with the focus.
    if (shadow.activeElement === field || person && document.activeElement === document.body) {
      person?.focus({ preventScroll: true });
      field.blur();
    }
  };
  // A field that goes with the focus takes an iPhone's keyboard with it.
  field.settle = () => {
    field.back();
    if (field.rests) field.remove();
  };
  field.addEventListener("focus", (/** @type {any} */ { relatedTarget }) => {
    if (!field.retired) return;
    given = field;
    if (person === undefined) person = relatedTarget;
    // Nothing need follow. A person sees by then where they are, though they
    // do nothing; no text depends on it.
    setTimeout(field.settle, 100);
  });
  field.addEventListener("focusout", (/** @type {any} */ { relatedTarget }) => {
    if (shadow.contains(relatedTarget)) return;
    field.retire();
    // What was typed does not stay in the page when the focus leaves, whether
    // or not a host still listens, nor does the field keep room there.
    const { firstChild } = shadow;
    firstChild.style.left = firstChild.style.top = firstChild.value = "";
    // The window left, and the focus is here still when it comes back.
    if (field.retired) setTimeout(field.settle, 0);
  });
  for (const type of ["compositionstart", "input", "compositionend", "keydown", "keyup"]) field.addEventListener(type, (/** @type {Event} */ event) => {
    if (type[0] === "c") field.rests = type === "compositionend";
    if (!field.retired) return;
    event.stopPropagation();
    // What a key types goes where the focus is once this is over, and there it
    // is told. Told only: a browser would do for a copy what it does for the
    // key itself (Safari's engine goes back a page for a Backspace).
    if (type === "keydown") {
      field.settle();
      let at = document.activeElement;
      while (at?.shadowRoot?.activeElement) at = at.shadowRoot.activeElement;
      const told = new KeyboardEvent(type, /** @type {any} */ (event));
      told.preventDefault();
      Object.defineProperties(told, { defaultPrevented: { get: () => event.defaultPrevented }, preventDefault: { value: () => event.preventDefault() } });
      if (at !== field) at?.dispatchEvent(told);
    }
    // As the word ends, not after: a busy page lets a timer wait, and an
    // iPhone closes the keyboard if the focus comes back that late. Not from
    // where it is about to go, if the word ends as it leaves.
    if (type === "compositionend" && shadow.activeElement === field) field.back();
    if (!field.rests) return;
    setTimeout(field.settle, 0);
    // Who waits for the word (`wait`).
    field.over?.();
  });
  // Not scrolled by a person: a bar that takes room would leave a browser
  // nothing of it to show.
  // Safari shows no field over an iPhone's keyboard that is wholly
  // transparent (of 0.01 is), and draws a caret of its own in one that is not.
  field.style.cssText = "position:absolute;overflow:hidden;opacity:.02;caret-color:#0000;width:1px;padding:0;border:0;font-size:16px";
  return field;
};

/// The field whose word was given up last, or that Safari is ending one in,
/// until that word has ended.
/** @type {any} */
let given = null;

/// Where the word is that was begun last, while it is open.
/** @type {any} */
let open = null;

/// Safari takes a word that was given up out, and puts it in, wherever the
/// focus is by then. It goes into no field but a retired one, and is over with
/// that. A word that is open where the focus is has the same said of it.
/// What it takes out first cannot be refused on an iPhone, and is the person's
/// selection if they are elsewhere by then: so no render moves the focus while
/// an old field has it (`edit`).
/** @param {any} event */
const refuse = (event) => {
  const { type, inputType } = event;
  const [target] = event.composedPath();
  if (type === "compositionstart") open = target;
  else if (type === "compositionend") {
    if (given === target) given = null;
    if (open === target) open = null;
  } else if (given && !target.retired && target !== open && /^(insertFrom|deleteBy)Composition/.test(inputType)) {
    event.preventDefault();
    if (inputType[0] === "d") return;
    given.rests = "elsewhere";
    given.settle();
    given.over?.();
    given = null;
  }
};

/// Where the person is while an old field has the focus, or is about to be
/// given it: an element, or `null` for nowhere. `undefined` while none has it.
/** @type {any} */
let person;
/// Whether nobody was told that the focus went from there.
let hushed = false;

/// Whether `field` is an old one, and the person is not in its editor.
/** @param {any} field @returns {boolean} */
const lent = (field) => field.retired && !field.getRootNode().contains(person);

/// The event sent last in place of one that the browser did not (`window`).
/** @type {any} */
let unsaid = null;

/// Says at `target` what the browser does not.
/** @param {string} type @param {any} target */
const sayFor = (type, target) => target.dispatchEvent(unsaid = new FocusEvent(type, { bubbles: true, composed: true }));

/// Lets nobody hear of the focus that Safari gives a retired field, nor of its
/// way back. Whose doing it was that the focus went to a node with a retired
/// field that is composed in is seen where it arrives, and told then. What a
/// page's own script sends is not the browser's.
/** @param {any} event */
const gate = (event) => {
  if (!event.isTrusted && event !== unsaid) return;
  const [target] = event.composedPath();
  const { type, relatedTarget } = event;
  const out = type === "focusout";
  const silent = out ? lent(target) : target.retired || hushed && target === person;
  const held = out && !silent && [...relatedTarget?.shadowRoot?.children ?? []].some((/** @type {any} */ field) => field.retired && !field.rests);
  if (silent || held) event.stopImmediatePropagation();
  if (held) {
    if (!target.retired) person = target;
    hushed = true;
  } else if (out ? !silent || !relatedTarget : !target.retired) {
    const left = hushed && (silent || !out) && person;
    hushed = false;
    // The window was left, and the focus comes back to the old field with it.
    if (!out || target.getRootNode().activeElement !== target) person = undefined;
    if (left && left !== target) left.dispatchEvent(new FocusEvent("focusout", { bubbles: true, composed: true, relatedTarget: out ? null : target }));
  }
};

/// The shadow `element` has its hidden fields in.
/** @param {any} element @returns {any} */
const shadowOf = (element) => {
  if (!element.shadowRoot) {
    const shadow = element.attachShadow({ mode: "open", delegatesFocus: true });
    shadow.append(hiddenField(shadow), document.createElement("slot"));
    for (const type of ["focusin", "focusout"]) element.getRootNode().addEventListener(type, gate, true);
    for (const type of ["beforeinput", "compositionstart", "compositionend"]) document.addEventListener(type, refuse, true);
  }
  return element.shadowRoot;
};

/// `at`, or the element of `root` it is in the shadow of.
/** @param {any} at @param {any} root */
const within = (at, root) => {
  while (at && at.getRootNode() !== root) at = at.getRootNode().host;
  return at;
};

/// The element of `root`, a document or a shadow, that a person is in.
/** @param {any} root */
const inFocus = (root) => {
  const at = root.activeElement;
  return at?.shadowRoot?.activeElement?.retired ? within(person, root) : at;
};

/// An island on the page, wherever its logic runs: its element, which of
/// its nodes an event is for, and what the person does there as the
/// framework's events, each given to `dispatch`.
class Host {
  /** @param {number} index @param {string} name @param {HTMLElement} root @param {unknown} [flow] */
  constructor(index, name, root, flow) {
    this.index = index;
    this.name = name;
    this.root = root;
    this.flow = flow ?? { t: "root" };
    this.scope = `i${index}-`;
    /** @type {any} */
    this.tree = null;
    this.listening = new AbortController();
    // Whether it has ever drawn a password input. Its state may hold what is
    // typed there from then on, under any name and also while the input shows
    // it in clear, so it is written to no storage, by the client module that
    // takes over neither.
    this.masked = false;
    // Whether it is over: an ended host does nothing more, whatever still
    // answers it.
    this.ended = false;
    /** @type {Set<() => void>} */
    this.held = new Set();
    /** @type {Map<number, any>} */
    this.captures = new Map();
    // Where an input method is composing, and what (`compositionBegan`).
    /** @type {any} */
    this.composing = null;
    // The text the browser's input method edits for the node `editor`
    // (`edit`): an `EditContext`, or a field nobody sees.
    /** @type {any} */
    this.buffer = null;
    /** @type {any} */
    this.editor = null;
    // What of it the component has been told, the space before it included.
    this.typed = "";
    // What `editor` showed last, and whether it was told of text since.
    this.drew = "";
    this.wrote = false;
    // Where the nodes that draw their own text draw it (`caret`).
    /** @type {Map<string, number[]>} */
    this.carets = new Map();
    // The node that is pressed, until the focus comes or will not, and the
    // key and the caret of the last that was, until it has another caret.
    /** @type {any} */
    this.pressed = null;
    // Whether any node is, and what ends the wait for a lifted finger's click.
    this.down = false;
    /** @type {(() => void) | undefined} */
    this.lifted = undefined;
    /** @type {any[]} */
    this.before = [];
    // The field whose word is waited for (`leave`), and what is told after it.
    /** @type {any} */
    this.word = null;
    /** @type {(() => void)[]} */
    this.unsaid = [];
    // Where hidden fields lie (`lay`).
    /** @type {any[]} */
    this.laid = [];
  }

  /// Keeps `release` to call when the host ends, or calls it at once if it
  /// has; what it answers calls it earlier.
  /** @param {() => void} release */
  hold(release) {
    const once = () => { if (this.held.delete(once)) release(); };
    this.held.add(once);
    if (this.ended) once();
    return once;
  }

  /// Runs `run` after `delay` milliseconds, unless the host has ended; what
  /// it answers cancels it.
  /** @param {() => void} run @param {number} delay */
  later(run, delay) {
    const timer = setTimeout(() => { cancel(); run(); }, delay);
    const cancel = this.hold(() => clearTimeout(timer));
    return cancel;
  }

  /// The end of the host, however it comes: its page is left, it failed, a
  /// client module takes over, or its element is gone. What it held of the
  /// browser is given back (a pointer it captured would otherwise stay
  /// captured), and nothing it started reaches the page, or its kept state,
  /// again.
  end() {
    this.release();
    if (this.ended) return;
    this.ended = true;
    this.listening.abort();
    this.unlay();
    for (const release of [...this.held]) release();
    for (const [pointer, element] of this.captures) {
      // May fail: already released.
      try { element.releasePointerCapture(pointer); } catch {}
    }
    this.captures.clear();
  }

  /// `error` ended the island: its last view stays, marked.
  /** @param {unknown} error */
  fail(error) {
    if (this.ended) return;
    this.end();
    console.error(`rn: island ${this.index} (${this.name}) failed:`, error);
    this.root.setAttribute("data-rn-failed", "");
    tell("rn:failure", { island: this.index, message: errorOf(error) });
  }

  /// `root` is the island's element now.
  /** @param {HTMLElement} root */
  replace(root) {
    if (root === this.root) { this.edit(); return; }
    root.setAttribute("data-rn-i", String(this.index));
    going(this.root);
    if (this.root.parentNode) this.root.replaceWith(root);
    this.root = root;
    this.listen();
  }

  /// Makes the page show `element`. A word that is composed in a node that
  /// is taken from the page ends before that, whatever the browser says of it:
  /// it is committed if the node is still there under its key (in another
  /// one, or moved) and takes text, for the person has seen it; or else it is
  /// cancelled.
  /** @this {any} @param {any} element */
  draw(element) {
    /** @param {any} next @returns {boolean} */
    const takes = (next) => getAttr(next, "id") === this.composing.element.id
      ? getAttr(next, "role") === "textbox" && !["readonly", "disabled"].some((name) => getAttr(next, `aria-${name}`) === "true")
      : (next.c || []).some(takes);
    going = (dom) => {
      const at = this.composing;
      if (!at?.raw || !dom.contains(at.element)) return;
      this.finish(takes(element) ? at.text : "");
      this.drop(at.element);
    };
    try { this.replace(this.tree ? patch(this.root, this.tree, element) : create(element)); } finally { going = () => {}; }
    this.tree = element;
  }

  /// Gives the node in focus the browser's input method, and its keyboard
  /// on a touch screen, if a person types in it (`typedIn`): through an
  /// `EditContext`, or where there is none a field nobody sees in the node's
  /// shadow, whose events are the node's. And ends a composition in a node
  /// that is gone or no longer takes text.
  /** @this {any} */
  edit() {
    const at = this.composing;
    if (at?.raw && !typedIn(at.element)) {
      this.finish("");
      this.drop(at.element);
    }
    // Where a hidden field was, a node that scrolls keeps room for it, also
    // when its text is shorter now.
    this.unlay();
    const element = this.root.getRootNode?.().activeElement;
    if (this.pressed !== element) this.lay(this.pressed);
    const found = typedIn(element) && this.keyOf(element);
    if (!found) return;
    // Safari has given an old field the focus, to end the word there: it goes
    // back when that is done (`hiddenField`). A press gives it to a node only
    // that has it not.
    const old = element.shadowRoot?.activeElement;
    if (old && lent(old)) {
      if (this.pressed) old.settle();
      return;
    }
    const drew = element.textContent + element.ariaValueText;
    // One that another host left is that host's: it tells this one nothing.
    if (!this.buffer || this.editor !== element) {
      if ("editContext" in element) {
        this.buffer = element.editContext = new (/** @type {any} */ (globalThis)).EditContext();
        this.on("compositionstart", () => this.compositionBegan(element), {}, this.buffer);
        this.on("textupdate", () => this.look(), {}, this.buffer);
        this.on("compositionend", () => { this.finish(); this.look(); }, {}, this.buffer);
      } else {
        // A word is open in it that was given up, or is another host's.
        shadowOf(element).firstChild.retire();
        this.buffer = element.shadowRoot.firstChild;
      }
      this.editor = element;
      this.fill();
    } else if (drew !== this.drew) {
      // Text that is not what was typed: the input method's is of another
      // place.
      if (!this.wrote) this.fill();
      this.wrote = this.unacknowledged?.length > 0;
    }
    this.drew = drew;
    const field = this.buffer;
    if (field.updateText) {
      // The input method shows its candidates at the caret the component
      // names (`InputRequest::SetCaretArea`), or else at the node.
      const box = rectOf(element);
      const [x, y, width, height] = this.carets.get(found.key) ?? [0, 0, box.width, box.height];
      field.updateControlBounds(box);
      field.updateSelectionBounds(new DOMRect(box.x + x, box.y + y, width, height));
      return;
    }
    // Safari puts the caret before the space for a press, once
    // `pointerdown` has gone by: the next letter would take a character.
    if (field.selectionStart < 1) this.fill();
    this.lay(element);
    // Again, it would not be shown over an iPhone's keyboard. Nor while
    // another node is pressed: Safari would scroll the page under the finger,
    // to the field of the word that the press gave up, and the press would
    // land on what is there then.
    if (old !== field && (!this.down || this.pressed === element)) field.focus({ preventScroll: true });
  }

  /// A press is over: the focus came, or a click did, or neither will.
  over() {
    this.lifted?.();
    this.down = false;
    this.pressed = null;
    this.edit();
  }

  /// Takes the hidden fields from where they lie.
  unlay() { for (const { retired, style } of this.laid.splice(0)) if (!retired) style.left = style.top = ""; }

  /// Puts the hidden field of `element` where its text is typed. It is in the
  /// node, so that it scrolls with it: a browser shows the place that is typed
  /// at (over an iPhone's keyboard), and that of a field a press gives the
  /// focus. So it is at the caret the component names. A caret that is not
  /// known, or was named before the last press, is taken to be as far down as
  /// the press was, or else at the first of the node that can be seen.
  /** @param {any} element */
  lay(element) {
    const found = typedIn(element) && this.keyOf(element);
    if (!found || "editContext" in element) return;
    const field = shadowOf(element).firstChild;
    field.ariaLabel = element.ariaLabel;
    field.ariaLabelledByElements = element.ariaLabelledByElements;
    const box = rectOf(element);
    const named = this.carets.get(found.key);
    const { before } = this;
    if (before[0] === found.key && before[1] !== String(named)) before[0] = null;
    let [x, y, , height] = named ?? [0, 0, 0, box.height];
    height = minOf(height, 20);
    if (!named || before[0] === found.key) {
      let [left, top, right, bottom] = [0, 0, innerWidth, innerHeight];
      for (let at = element; at = at.parentElement;) {
        const seen = rectOf(at);
        left = maxOf(left, seen.x + at.clientLeft);
        top = maxOf(top, seen.y + at.clientTop);
        // The page's own box is not what is seen of it.
        if (!at.parentElement) continue;
        right = minOf(right, seen.x + at.clientLeft + at.clientWidth);
        bottom = minOf(bottom, seen.y + at.clientTop + at.clientHeight);
      }
      // Safari shows a caret with the pixel before it.
      left = minOf(left + 1, box.right - 20) - box.x;
      top = minOf(top, box.bottom - 20) - box.y;
      x = x > right - 20 - box.x ? left : maxOf(x, left);
      // A press in the last line that is seen has no room for the field below it.
      if (before[0] === found.key) y = minOf(before[2], bottom - 20 - box.y);
      y = y > bottom - 20 - box.y ? top : maxOf(y, top);
    }
    // The pixel before a caret, which Safari shows too, is the editor's own.
    Object.assign(field.style, {
      left: `calc(${element.scrollLeft}px + clamp(1px,${x}px,100% - 1px))`,
      top: `calc(${element.scrollTop}px + clamp(0px,${y}px,100% - ${height}px))`,
      height: `${height}px`,
    });
    this.laid.push(field);
  }

  /** @param {any} element */
  drop(element) {
    this.buffer = null;
    // A browser may say nothing of an element that goes.
    element.shadowRoot?.firstChild?.retire?.();
    if (element.editContext) element.editContext = null;
  }

  /// The input method starts from nothing: what is before the caret is no
  /// longer what was typed last. A space, which the component is never told
  /// of, is there for a Backspace to take: a keyboard that finds nothing
  /// before the caret may say nothing of the key. `kept` of what was typed
  /// stays.
  fill(kept = "") {
    const { buffer } = this;
    if (!buffer || buffer.retired || this.composing) return;
    const text = this.typed = " " + kept;
    if (buffer.updateText) {
      buffer.updateText(0, buffer.text.length, text);
      buffer.updateSelection(text.length, text.length);
    } else {
      // The caret goes to the end of a value that is another.
      buffer.value = "";
      buffer.value = text;
    }
  }

  /// Tells the component how the input method changed its text: a Backspace
  /// for each character that is gone, then the new text, or what is composed
  /// of it. So a keyboard that corrects a word, or replaces a letter by the
  /// syllable it became, does to the component's text what it did to its own.
  /** @this {any} */
  look() {
    const { buffer, typed, composing: at } = this;
    const found = buffer && typedIn(this.editor) && this.keyOf(this.editor);
    // Nothing is told of what a node that takes no text now was typed, also
    // once it takes text again.
    if (!found) { this.fill(); return; }
    const text = buffer.text ?? buffer.value;
    let kept = typed;
    let gone = 0;
    if (!text.startsWith(typed)) {
      const [old, now] = [typed, text].map(letters);
      let same = 0;
      while (old[same] === now[same]) same++;
      kept = old.slice(0, same).join("");
      gone = old.length - same;
    }
    const rest = text.slice(kept.length);
    this.typed = at ? kept : text;
    this.wrote = true;
    if (gone) {
      if (at) { this.step("Cancelled"); at.text = ""; }
      for (; gone; gone--) this.say("KeyDown", found.key, { key: "Backspace", modifiers: { shift: false, ctrl: false, alt: false, meta: false } });
      if (at) this.step("Started");
    }
    if (!at) {
      if (rest) this.say("TextInput", found.key, { text: rest });
      this.trim();
    } else if (rest !== at.text) {
      this.step({ Updated: { text: at.text = rest, cursor: [...text.slice(kept.length, buffer.selectionStart)].length } });
    }
  }

  /// Keeps the input method's text short, and its space before it: past 99
  /// units the word being typed stays with the spaces after it, or the last
  /// 30 characters of that, so that no cut falls in a character.
  trim() {
    const { typed } = this;
    if (typed[0] !== " " || typed.length > 99) this.fill(letters((/** @type {any} */ (/[^ ]* *$/.exec(typed)))[0]).slice(-30).join(""));
  }

  /// The caret of node `key` is at `area` in it: left, top, width, height.
  /** @param {string} key @param {number[]} area */
  caret(key, area) { this.carets.set(key, area); this.edit(); }

  /// An input method began to compose in `element`. What it says makes the
  /// sessions core makes of it (`rustnative_core::Composition`): a client
  /// module has no core. A field of the browser's own owns its input, and
  /// nothing is kept or said of what is composed there.
  /** @param {any} element */
  compositionBegan(element) {
    this.finish();
    const found = this.keyOf(element);
    if (!found) return;
    this.composing = { ...found, raw: typedIn(element), text: "" };
    this.step("Started");
    // The page may have scrolled since the focus came.
    this.edit();
  }

  /** @this {any} @param {string} type @param {string | null} target @param {object} [more] */
  say(type, target, more) { this.inTurn(() => this.dispatch({ type, target, ...more })); }

  /// Does `what` after all that waits for a word, or at once.
  /** @param {() => void} what */
  inTurn(what) { if (this.word) this.unsaid.push(what); else what(); }

  /// The person leaves the word that is composed in `element`, if one is. The
  /// letter typed last may still be on its way (an iPhone's keyboard is
  /// another process), and comes to the field that is given up. So the word is
  /// told once the browser has ended it, as it is then, and after it what the
  /// person did meanwhile: that press may move the caret, or send the text.
  /** @param {any} element */
  leave(element) {
    const { buffer } = this;
    buffer?.retire?.();
    this.finish(undefined, buffer);
    this.drop(element);
  }

  /// Waits until the word in `field` is over, but not for good: for so many
  /// turns of the page, not for a time, which a busy page would use up: Safari
  /// ended a word up to 1.6 s after the press. For half as many while a finger
  /// is down, which may draw or drag.
  /** @param {any} field */
  wait(field, turns = 120) {
    if (field.rests) return;
    this.word = field;
    const look = field.over = () => {
      if (this.word !== field) return;
      // Of a field that left the page a browser says nothing more.
      if (field.rests || !field.isConnected || --turns <= (this.down ? 60 : 0)) this.goOn(); else this.later(look, 25);
    };
    this.later(look, 25);
  }

  /// Tells what waited for a word, up to the next that is waited for. What
  /// throws takes nothing with it that a person did after it.
  goOn() {
    this.word = null;
    for (const what of this.unsaid.splice(0)) try { this.inTurn(what); } catch (error) { reportError(error); }
  }

  /// Tells all that waits, now.
  release() { while (this.word) this.goOn(); }

  /** @this {any} @param {unknown} composition */
  step(composition) {
    if (this.composing.raw) this.say("Composition", this.composing.key, { composition });
  }

  /// The composition is over, with `text`, or what there was of it: the
  /// focus left. Or with what the field `left` has of it in the end.
  /** @param {string} [text] @param {any} [left] */
  finish(text, left) {
    const { composing: at, typed } = this;
    if (!at) return;
    text ??= at.text;
    this.composing = null;
    // Given up with a word in it, and with none it rests.
    const late = left?.retired;
    if (late) this.inTurn(() => this.wait(left));
    this.inTurn(() => {
      if (late && left.value.startsWith(typed)) {
        const rest = left.value.slice(typed.length);
        // Safari may have taken the word out there, and not put it in again.
        if (rest || left.rests === true) text = rest;
      }
      if (at.raw) this.say("Composition", at.key, { composition: text && typedIn(at.element) ? { Committed: { text } } : "Cancelled" });
    });
    this.typed += text;
    this.trim();
  }

  /// Shows the values of the last render again.
  /** @this {any} */
  putBack() { if (this.tree) this.syncControlled(this.root, this.tree); }

  // A control shows what `element` says, even when the state refused
  // the person's change (a controlled input).
  /** @param {any} dom @param {any} element */
  syncControlled(dom, element) {
    if (!dom || isText(element)) return;
    if (element.t === "input") {
      const type = getAttr(element, "type");
      if (ticks(type)) {
        const checked = getAttr(element, "checked") !== null;
        if (dom.checked !== checked) dom.checked = checked;
      } else {
        const value = getAttr(element, "value") ?? "";
        if (dom.value !== value) setValueKeepingSelection(dom, value);
      }
      return;
    }
    if (element.t === "select") {
      const option = (element.c || []).findIndex((/** @type {unknown} */ child) => getAttr(child, "selected") !== null);
      if (option >= 0 && dom.selectedIndex !== option) dom.selectedIndex = option;
    }
    const children = element.c || [];
    /** @type {any[]} */
    const nodes = [...dom.childNodes];
    for (let i = 0; i < children.length && i < nodes.length; i++) this.syncControlled(nodes[i], children[i]);
  }

  /// The node `target` is in. What a person does to a control's `<label>`
  /// they do to the control (L7-F32).
  /** @param {any} target */
  keyOf(target) {
    for (let node = target; node && node !== this.root.parentNode; node = node.parentNode) {
      const element = (node.localName === "label" && node.control) || node;
      if (!element.id || !element.id.startsWith(this.scope)) continue;
      const key = element.id.slice(this.scope.length);
      const tab = element.getAttribute("role") === "tab" && /\.\d+$/.exec(key);
      return tab ? { key: key.slice(0, tab.index), tab: Number(element.getAttribute("data-i")), element } : { key, element };
    }
    return null;
  }

  /// `handler` for `type` in the island, or at `to`, until the host ends.
  /** @param {string} type @param {(event: any) => void} handler @param {any} [options] @param {any} [to] */
  on(type, handler, options = {}, to = this.root) { to.addEventListener(type, handler, { ...options, signal: this.listening.signal }); }

  /// `handler` for `type` in one of the island's nodes, with the node.
  /** @param {string} type @param {(found: any, event: any) => void} handler @param {any} [options] */
  at(type, handler, options) {
    this.on(type, (event) => { const found = this.keyOf(event.target); if (found) handler(found, event); }, options);
  }

  /// `type`'s handler: the key, unless an input method is composing with it.
  /** @this {any} @param {string} type */
  key(type) {
    return (/** @type {any} */ event) => {
      // A press that was no click (a drag, a long one) moved the caret too.
      if (type === "KeyDown") this.edit();
      if (event.isComposing || event.keyCode === 229) return;
      const { key, altKey, ctrlKey, metaKey } = event;
      // What a Backspace takes of what is typed in the hidden field is the
      // browser's to say (of a Hangul syllable a letter), and the component
      // hears of the change (`look`). Not one a session has a command for, nor
      // one in another node, or in one that takes no text now.
      if (type === "KeyDown" && key === "Backspace" && typedIn(event.target) && this.buffer?.value?.[1] && !(altKey || ctrlKey || metaKey || event.shiftKey || json([this.shortcuts]).includes(key))) return;
      const found = this.keyOf(event.target);
      const say = () => this.dispatch({ type, target: found?.key ?? null, key: keyCode(event), modifiers: modifiersOf(event) }, event);
      // Whether a session has it is said at once, and what is sent waits.
      const unheard = this instanceof LiveIsland ? say() : this.inTurn(say);
      // The keys that edit or move the caret are the component's, not the
      // input method's text's. A Backspace a session has no command for is
      // left to that text, and so told as any other (`look`). Off a Mac back,
      // forward, home and another tab are the browser's. On a Mac these
      // letters with Ctrl move and delete in any field, also in one nobody
      // sees; H is its Backspace.
      const mac = /^(Mac|iP)/.test(navigator.platform);
      if (type !== "KeyDown" || !typedIn(event.target) || !(/^(Arrow|Back|Del|En|Home|Page)/.test(key) || (ctrlKey || metaKey) && (mac && !metaKey ? /^[abdefhknopt]$/i : /^a$/i).test(key))) return;
      const left = altKey && /^[AH]/.test(key) || ctrlKey && key[0] === "P" ? !mac : unheard && /^(Backspace|h)$/i.test(key);
      if (!left) event.preventDefault();
      this.fill();
    };
  }

  /// A window that is left takes the focus from what has it, and gives it
  /// back as a person returns. Safari 27 sends that element `blur` and `focus`
  /// alone, no `focusout` and `focusin`: they are said for it, once the
  /// window's own event has come without them.
  window() {
    /** @param {string} type @param {(event: any) => void} handler */
    const on = (type, handler) => this.on(type, handler, { capture: true }, globalThis);
    /** @returns {any} */
    const root = () => this.root.getRootNode();
    /** @type {any} */
    let left;
    // The node, not the field in its shadow: a word that was open there ends
    // as it is left, and the focus comes back to another field.
    /** @type {any} */
    let away;
    on("blur", (event) => {
      if (event.target !== globalThis) left = event.composedPath();
      else if (left?.includes(this.root)) {
        away = within(left[0], root());
        sayFor("focusout", left[0]);
      }
    });
    on("focusout", () => left = null);
    // It went elsewhere in the meantime, which Safari does say.
    on("focusin", () => away = null);
    on("focus", (event) => {
      if (event.target === globalThis && away && root().activeElement === away) sayFor("focusin", away.shadowRoot?.activeElement ?? away);
    });
  }

  /** @this {any} */
  listen() {
    this.window();
    // A virtual element (a chart's bar) that declares actions: assistive
    // technology, or the keyboard, activating it sends the action it asks
    // for.
    /** @param {any} element @param {string[]} preferred */
    const act = (element, preferred) => {
      const declared = element.getAttribute("data-actions").split(" ");
      const action = preferred.find((/** @type {string} */ name) => declared.includes(name));
      const name = element.getAttribute("data-element");
      const at = name.lastIndexOf("~");
      if (action) this.say("AccessibilityAction", name.slice(0, at), { element: name.slice(at + 1), action });
      return Boolean(action);
    };
    /** @param {any} target */
    const virtualOf = (target) => target.closest?.("[data-element][data-actions]");
    /** @param {HTMLElement} element */
    const activate = (element) => act(element, ["invoke", "toggle", "select", element.getAttribute("aria-expanded") === "true" ? "collapse" : "expand"]);
    this.on("click", (/** @type {Event} */ event) => {
      const virtual = virtualOf(event.target);
      if (virtual) { activate(virtual); return; }
      const found = this.keyOf(event.target);
      if (!found) return;
      if (found.tab !== undefined) { this.say("TabSelected", found.key, { index: found.tab }); return; }
      const element = found.element;
      if (FIELDS.includes(element.localName)) return;
      if (element.localName === "a" && element.getAttribute("href") === "#") event.preventDefault();
      this.say("Click", found.key);
    });
    this.at("input", (/** @type {any} */ found) => {
      const { type, value } = found.element;
      if (found.element === this.editor) this.look();
      if (["textarea", "text", "search", "email", "password"].includes(type)) { this.say("TextChanged", found.key, { value }); return; }
      const number = type === "date" ? null : said(found.element);
      if (number != null) this.say("ValueChanged", found.key, { value: number });
    });
    this.on("focusout", (/** @type {any} */ event) => {
      if (event.target === this.pressed) this.pressed = null;
      // Left with what no event says, it shows its value again.
      if (said(event.target) === null) this.later(() => this.putBack(), 0);
      this.leave(event.target);
    });
    this.on("focusin", () => this.over());
    this.on("rn:size", () => this.edit());
    this.on("compositionstart", (/** @type {any} */ { target }) => this.compositionBegan(target));
    // The second look forgets what a node that takes no text was composed,
    // which stays in the field until the word is over.
    this.on("compositionend", () => { this.look(); this.finish(); this.look(); });
    // A press may move the caret: what is composed is committed first, where
    // it was, and what the input method still says of it is of no node.
    // The field of the node that is pressed lies in sight before the browser
    // gives it the focus.
    this.on("pointerdown", (/** @type {any} */ { target, clientY }) => {
      const at = this.composing;
      if (at?.raw) this.leave(at.element); else this.fill();
      this.lifted?.();
      this.down = true;
      this.pressed = target.closest?.("[role=textbox]");
      const key = this.keyOf(this.pressed)?.key;
      this.before = [key, String(this.carets.get(key)), clientY - this.pressed?.getBoundingClientRect().y];
      this.edit();
    });
    this.on("click", () => this.over());
    // The end of a press may come to another node, or be kept from this one: a
    // press without an end keeps the focus from the field that is typed in.
    this.on("pointercancel", () => { if (this.down) this.over(); }, { capture: true }, globalThis);
    // A finger that moved a little lifts with neither: Safari has given the
    // focus and the click long before this, if there are any.
    this.on("pointerup", () => {
      this.lifted?.();
      if (this.down) this.lifted = this.later(() => this.over(), 400);
    }, { capture: true }, globalThis);
    // The hidden field takes text, and none of the browser's own commands.
    // Safari deletes what is composed to commit it (`deleteByComposition`, on
    // an iPhone `deleteCompositionText`).
    this.on("beforeinput", (/** @type {any} */ event) => {
      if (typedIn(event.target) && !/^(insert(T|Rep|Com|FromC)|delete([CW]|ByCo))/.test(event.inputType)) event.preventDefault();
    });
    this.at("change", (/** @type {any} */ found) => {
      const { type, value, checked, localName } = found.element;
      const target = found.key;
      if (ticks(type)) this.say("Toggled", target, { on: checked });
      else if (localName === "select") this.say("SelectionChanged", target, { index: value === "" ? null : Number(value) });
      else if (type === "date") {
        const date = said(found.element);
        if (date) this.say("DateChanged", target, { date });
      }
    });
    // The tabs of a list and the buttons of a toolbar are one stop of Tab, and
    // the arrows go along them and choose a tab (core's `next_in_group`).
    /** @param {any} element @returns {any[]} */
    const beside = (element) => element.matches?.("[role=tablist]>button,[role=toolbar]>button") ? [...element.parentElement.querySelectorAll(":scope>button:enabled:not([hidden])")] : [];
    /** @param {any} event */
    const along = (event) => {
      const { key, target } = event;
      const all = beside(target), at = all.indexOf(target);
      if (at < 0 || event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
      if (key === "Tab") {
        // The browser goes on from here, past the others.
        const others = all.filter((other) => other !== target).map((other) => [other, other.getAttribute("tabindex")]);
        for (const [other] of others) other.tabIndex = -1;
        setTimeout(() => { for (const [other, was] of others) if (was) other.setAttribute("tabindex", was); else other.removeAttribute("tabindex"); });
      }
      const bar = target.parentElement, ahead = getComputedStyle(bar).direction === "rtl" ? -1 : 1;
      const step = (/** @type {any} */ ({ ArrowRight: ahead, ArrowLeft: -ahead, ArrowDown: 1, ArrowUp: -1 }))[key];
      const next = all[(at + step + all.length) % all.length];
      // Not across a row or along a column, nor where the key moved the focus.
      if (!step || bar.matches(/[RL]/.test(key) ? ".rn-col" : ".rn-row") || event.shiftKey || next === target || !target.matches(":focus")) return;
      event.preventDefault();
      next.focus();
      if (bar.getAttribute("role") === "tablist") next.click();
    };
    // Tab comes to the bar's stop; any other focus stays where it was put,
    // also one that follows a Tab at once.
    let tabbed = false;
    this.on("keydown", (/** @type {any} */ { key }) => {
      tabbed = key === "Tab";
      setTimeout(() => { tabbed = false; });
    }, { capture: true }, globalThis);
    this.on("focusin", (/** @type {any} */ event) => {
      const { target } = event, all = beside(target);
      const stop = tabbed && (all.find((tab) => tab.getAttribute("aria-selected") === "true") ?? all[0]);
      tabbed = false;
      if (stop && stop !== target) stop.focus();
      // Everybody has heard of the stop by now, and would hear of `target` last.
      if (stop && !target.matches(":focus")) event.stopImmediatePropagation();
    });
    const down = this.key("KeyDown");
    this.on("keydown", (/** @type {any} */ event) => {
      const virtual = virtualOf(event.target);
      const handled = virtual && (event.key === "Enter" || event.key === " " ? activate(virtual)
        : event.key === "ArrowUp" || event.key === "ArrowRight" ? act(virtual, ["increment"])
        : event.key === "ArrowDown" || event.key === "ArrowLeft" ? act(virtual, ["decrement"])
        : false);
      if (handled) event.preventDefault(); else { down(event); along(event); }
    });
    // A node whose gestures win (`data-gestures="exclusive"`) keeps the
    // host's long-press menu from taking its long press.
    this.on("contextmenu", (/** @type {any} */ event) => {
      if (event.target.closest?.("[data-gestures=exclusive]")) event.preventDefault();
    });
    // A virtual list asks for the items its viewport now shows. `scroll`
    // does not bubble, so it is caught on the way down.
    /** @type {Map<any, any>} */
    const ranges = new Map();
    this.on("scroll", (/** @type {any} */ event) => {
      const list = event.target;
      saw(list);
      const found = list.hasAttribute("data-vlist") && this.keyOf(list);
      const range = found && visibleRange(list);
      if (!range) return;
      const last = ranges.get(found.key);
      if (last?.first === range.first && last.last_exclusive === range.last_exclusive) return;
      ranges.set(found.key, range);
      this.say("VisibleRangeChanged", found.key, { range });
    }, { capture: true, passive: true });
    this.edit();
    // An item held at the end of what its list holds has the browser scroll
    // there: the list goes on to where the item is. Some browsers have
    // scrolled by now, and some do next. One that does not was not asked to:
    // a person came back to the window, say.
    this.on("focusin", (/** @type {any} */ event) => {
      const item = event.target.closest?.("[data-far]");
      if (!item) return;
      const list = item.parentElement, at = Number(item.dataset.far), { extent, view, offset } = scrolledTo(list);
      const [one, box] = [item, list].map((of) => of.getBoundingClientRect());
      const seen = one.bottom > box.top && one.top < box.bottom && one.right > box.left && one.left < box.right;
      const stood = () => list.scrollTop + list.scrollLeft, was = stood();
      requestAnimationFrame(() => { if (seen || stood() !== was) putAt(list, at > offset ? at + extent - view : at); });
    });
  }
}

export class Island extends Host {
  /** @param {number} index @param {any} module @param {unknown} state @param {HTMLElement} root @param {unknown} flow */
  constructor(index, module, state, root, flow) {
    super(index, module.name, root, flow);
    this.module = module;
    this.state = state;
    /** @type {any[]} */
    this.effects = [];
    this.scheduled = false;
    this.renders = 0;
    // Where the component was told the focus is: the node's key, and the
    // element in it.
    /** @type {any} */
    this.focused = null;
    // Whether the page's markup shows another state than the island's.
    this.fresh = false;
    // Where a persistent island keeps its state (`localStorage`), if it is one.
    /** @type {any} */
    this.persist = null;
    // What it began with, or last kept there.
    this.saved = "";
  }

  realize() {
    const node = this.module.view(this.state);
    const { element, sheet } = realize(node, this.scope, this.flow);
    applySheet(sheet);
    return element;
  }

  /// Takes its place on the page.
  begin() { this.attach(this.fresh); }

  /// Takes over the server's markup. `fresh`: the server left the island
  /// for the browser to render (a client-only page), so there is nothing
  /// to compare.
  /** @param {unknown} [fresh] */
  attach(fresh = false) {
    if (this.ended) return;
    if (this.persist) this.saved = json(this.kept());
    const element = this.realize();
    const difference = fresh ? "fresh" : mismatch(this.root, element);
    if (difference) {
      if (!fresh) {
        console.error(`rn:mismatch island ${this.index} (${this.name}) ${difference}`);
        tell("rn:mismatch", { island: this.index, at: difference });
      }
      this.replace(create(element));
    } else {
      fillSecrets(this.root, element);
      this.listen();
    }
    this.tree = element;
    this.masked ||= hasSecret(element);
    if (this.masked) this.keep();
    if (this.module.init) this.run(() => this.keepState(this.module.init(this.state, this.fx())));
    // The person may be in one of its fields already (they typed before the
    // page's code arrived), and `focusin` has come and gone: every kind of
    // island hears where the focus is here, as it takes over.
    const target = inFocus(this.root.getRootNode());
    const found = this.keyOf(target);
    if (found) this.gained(found, target);
  }

  /// The focus is at `target`, in the node `found`.
  /** @param {any} found @param {any} target */
  gained({ key }, target) {
    this.focused = { key, target };
    this.say("FocusGained", key);
  }

  /// The focus is no longer where the component was told, once however many
  /// say so: an event, and a render that took the element away, of which
  /// Safari has no event.
  lost() {
    const { focused } = this;
    this.focused = null;
    if (focused) this.say("FocusLost", focused.key);
  }

  /// The island was taken from its place, by the page, and may be put in
  /// another one: a word that is composed ends as it is, and the component
  /// hears that the focus went, of which a browser may say nothing.
  gone() {
    if (this.root.contains(inFocus(this.root.getRootNode()))) return;
    this.release();
    const at = this.composing;
    this.finish();
    if (at) this.drop(at.element);
    this.lost();
  }

  /// Keeps the state a step returns: `update`, `message` and `init` take
  /// the state as a `&mut` cell and give back what it holds after the call
  /// (`*self = ..` replaces it).
  /** @param {unknown} next */
  keepState(next) { if (next !== undefined) this.state = next; }

  fx() {
    const queue = this.effects;
    /** @param {string} kind */
    const make = (kind) => (/** @type {any} */ ...args) => { queue.push([kind, args]); };
    return new Proxy({}, { get: (_, kind) => make(/** @type {any} */ (kind)) });
  }

  /** @param {() => any} step */
  run(step) {
    if (this.ended) return;
    try {
      step();
    } catch (error) {
      this.fail(error);
      return;
    }
    this.schedule();
  }

  /** @param {any} event */
  dispatch(event) {
    this.run(() => this.keepState(this.module.update(this.state, event, this.fx())));
    // The text a composition ends with is typed text, as core has it.
    const text = event.composition?.Committed?.text;
    if (text) this.say("TextInput", event.target, { text });
  }

  /** @param {unknown} message */
  deliver(message) {
    if (!this.module.message) return;
    this.run(() => this.keepState(this.module.message(this.state, message, this.fx())));
  }

  /** @this {any} */
  schedule() {
    // Once the word is told: a view of before it would put a field's old
    // value back.
    this.inTurn(() => {
      if (this.scheduled) return;
      this.scheduled = true;
      queueMicrotask(() => {
        this.scheduled = false;
        if (this.ended) return;
        try { this.render(); } catch (error) { this.fail(error); return; }
        const effects = this.effects.splice(0);
        for (const [kind, args] of effects) {
          // One that this browser refuses takes none of the others with it.
          try {
            // A custom element's published values are DOM events on it.
            if (this.element && kind === "publish") this.element.dispatchEvent(new CustomEvent(args[0], { detail: clone(args[1]), bubbles: true, composed: true }));
            perform(this, kind, args);
          } catch (error) { console.error(`rn: the effect ${kind} failed`, error); }
        }
      });
    });
  }

  render() {
    const element = this.realize();
    this.draw(element);
    this.renders++;
    this.masked ||= hasSecret(element);
    this.syncControlled(this.root, element);
    this.keep();
    if (this.focused?.target.isConnected === false) this.lost();
  }

  /// Keeps the state of a persistent island, or nothing of a `masked` one.
  /// Only if it changed here: a page that is hidden, shown or left renders,
  /// and what another page kept since is newer.
  keep() {
    if (!this.persist) return;
    // May fail: storage refused.
    try {
      const now = json(this.kept());
      if (this.masked) localStorage.removeItem(this.persist);
      else if (now !== this.saved) { localStorage.setItem(this.persist, now); this.saved = now; }
    } catch {}
  }

  /// The state, and the shape it has: what it is read back by (`stateOf`).
  kept() { return { shape: this.module.shape, state: this.state }; }

  /** @this {any} */
  listen() {
    // What is pressed may copy, or open a window, which a browser allows
    // during the press alone, and a form is sent as it is: no wait for a word.
    for (const type of ["click", "submit"]) this.on(type, (/** @type {any} */ { target }) => { if (!target.closest?.("[role=textbox],input,textarea")) this.release(); });
    super.listen();
    const on = this.on.bind(this);
    on("keyup", this.key("KeyUp"));
    this.at("focusin", (/** @type {any} */ found, /** @type {any} */ { target }) => this.gained(found, target));
    this.on("focusout", () => this.lost());
    // Within a tab bar the pointer is the browser's.
    /** @param {string} type @param {(found: any, event: any) => void} handler @param {any} [options] */
    const pointed = (type, handler, options) => this.at(type, (/** @type {any} */ found, /** @type {any} */ event) => { if (found.tab === undefined) handler(found, event); }, options);
    // Pointers: a captured pointer's events keep coming to the node that
    // captured it, wherever the pointer goes.
    for (const name of ["PointerDown", "PointerMove", "PointerUp", "PointerCancel"]) {
      pointed(name.toLowerCase(), ({ key, element }, event) => this.say(name, key, { pointer: pointerOf(event, element) }));
    }
    for (const [type, name] of [["pointerover", "PointerEnter"], ["pointerout", "PointerLeave"]]) {
      pointed(type, ({ key, element }, { relatedTarget }) => { if (!relatedTarget || !element.contains(relatedTarget)) this.say(name, key); });
    }
    pointed("wheel", (found, event) => {
      // Lines are in 1/120ths of a notch; a page is three lines.
      const scale = event.deltaMode === 0 ? 1 : event.deltaMode === 1 ? 120 : 360;
      /** @type {Record<string, any>} */
      const amount = { x: Math.round(event.deltaX * scale), y: Math.round(event.deltaY * scale) };
      this.say("Wheel", found.key, { delta: event.deltaMode === 0 ? { Pixels: amount } : { Lines: amount } });
    }, { passive: true });
    /** @param {any} make */
    const clipboard = (make) => (/** @type {Event} */ event) => {
      const found = this.keyOf(event.target);
      this.say("Clipboard", found?.key ?? null, { action: make(event) });
    };
    on("copy", clipboard(() => "Copy"));
    on("cut", clipboard(() => "Cut"));
    on("paste", clipboard((/** @type {any} */ event) => ({ Paste: { text: event.clipboardData ? event.clipboardData.getData("text/plain") : null } })));
  }
}

export function csrfToken() {
  if (config.csrf) return config.csrf;
  // A plain space alone, which a browser puts between two: any other is part
  // of the name, of a cookie that a neighbouring site may set.
  const match = (config.dev ? /(?:^|; )dev-csrf=([^;]+)/ : /(?:^|; )__Host-csrf=([^;]+)/).exec(!has("document") ? "" : document.cookie);
  return match ? match[1] : null;
}

/// What the JSON `text` holds. The browser's own error quotes the text, which
/// may be what a person typed.
/** @param {string} text */
export function decoded(text) { try { return JSON.parse(text); } catch { throw new Error("it is not JSON"); } }

/// The answer to a request and all of its text. One that may write makes old
/// what was fetched ahead before its answer is there.
/** @param {string | URL} url @param {any} init @returns {Promise<[Response, string]>} */
async function answerOf(url, init) {
  const wrote = () => { if (init.method !== "GET") prefetched.clear(); };
  wrote();
  try {
    const response = await fetch(url, { ...init, credentials: "same-origin" });
    return [response, await response.text()];
  } finally {
    wrote();
  }
}

/// Calls a server function: `Ok(output)` or `Err(ServerFnError)`.
/** @param {string} path @param {unknown} input */
export async function callServer(path, input) {
  /** @type {Record<string, any>} */
  const headers = { "content-type": "application/json", accept: "application/json" };
  const token = csrfToken();
  if (token) headers["x-csrf-token"] = token;
  if (config.version) headers["x-rn-fn-version"] = config.version;
  // A call the service worker may queue carries a key fixed now, the same
  // on every attempt: the server runs it once (`rustnative_server::deferred`).
  // A page that is not from a secure origin has neither a worker nor this.
  if (config.sw && crypto.randomUUID) headers["idempotency-key"] = crypto.randomUUID();
  /** @type {any} */
  let response, text;
  try {
    [response, text] = await answerOf(`${config.base}/_fn/${path}`, { method: "POST", headers, body: json(input) });
  } catch (error) {
    return { Err: { Transport: errorOf(error) } };
  }
  if (response.status === 409) {
    // A new build is deployed: reload rather than speak an old wire format.
    /** @type {any} */
    let body = null;
    // May fail: not JSON.
    try { body = decoded(text); } catch {}
    // Once for each version: a page that still has it after a reload (a
    // cached one) would reload for ever (L7-F16), and so would two that
    // instances of the server answer with in turn.
    if (body && body.error === "version" && has("location")) {
      try {
        const reloaded = decoded(sessionStorage.getItem("rn:reloads") || "[]");
        if (!reloaded.includes(config.version)) {
          sessionStorage.setItem("rn:reloads", json([...reloaded, config.version]));
          location.reload();
        }
      // May fail: storage refused: the call's error says it.
      } catch {}
    }
  }
  if (!response.ok) {
    let message = "";
    // May fail: not JSON.
    try { message = decoded(text).error ?? ""; } catch {}
    return { Err: { Server: { status: response.status, message } } };
  }
  try { return { Ok: decoded(text) }; } catch (error) { return { Err: { Decode: errorOf(error) } }; }
}

/// Carries out one effect for `island`; replies arrive as messages.
/** @param {Island} island @param {string} kind @param {any[]} args */
export function perform(island, kind, args) {
  if (island.ended) return;
  /** @param {unknown} message */
  const reply = (message) => island.deliver(message);
  switch (kind) {
    case "call": {
      const [fn, input, answer] = args;
      const path = config.fns[fn] ?? fn;
      callServer(path, input).then((result) => reply(answer(result)));
      break;
    }
    case "after": island.later(() => reply(args[1]), args[0]); break;
    case "navigate": navigate(args[0]); break;
    case "back": history.back(); break;
    case "focus": {
      // A tab bar's focus is its chosen tab's.
      const at = byId(island.scope + args[0]);
      (at?.querySelector(":scope>[role=tab][tabindex='0']") ?? at)?.focus();
      break;
    }
    case "copy": navigator.clipboard?.writeText(args[0]).catch(() => {}); break;
    case "notify":
      if (has("Notification") && Notification.permission === "granted") {
        const more = { body: args[1] };
        // Chrome on Android has the service worker's alone (`caps`).
        try { new Notification(args[0], more); } catch (error) {
          if (!registration) throw error;
          registration.showNotification(args[0], more);
        }
      }
      break;
    case "publish": {
      topics.set(args[0], args[1]);
      for (const [other, topic, map] of subscribers) if (topic === args[0]) other.deliver(map(clone(args[1])));
      break;
    }
    case "subscribe": {
      const [topic, map] = args;
      /** @type {[any, string, (value: any) => any]} */
      const hears = [island, topic, map];
      subscribers.add(hears);
      island.hold(() => subscribers.delete(hears));
      if (topics.has(topic)) queueMicrotask(() => island.deliver(map(clone(topics.get(topic)))));
      break;
    }
    case "download": {
      const url = URL.createObjectURL(new Blob([args[1]], { type: "text/plain" }));
      const link = document.createElement("a");
      link.href = url; link.download = args[0]; link.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      break;
    }
    case "setCaretArea": island.caret(args[0], args.slice(1)); break;
    case "capturePointer": case "releasePointer": {
      const target = byId(island.scope + args[0]);
      try {
        if (kind === "capturePointer") {
          target?.setPointerCapture(args[1]);
          if (target) island.captures.set(args[1], target);
        } else {
          island.captures.delete(args[1]);
          target?.releasePointerCapture(args[1]);
        }
      // May fail: the pointer is no longer active.
      } catch {}
      break;
    }
    default:
      if (asked[kind]) settle(args.at(-1), reply, () => asked[kind](args, island));
      else if (capabilityEffects[kind]) capabilityEffects[kind](island, args, reply);
      else if (extraEffects[kind]) extraEffects[kind](island, args, reply);
      else console.error("rn: unknown effect", kind);
  }
}

// ------------------------------------------------- capabilities (E) ----

/** @param {any} error */
export const errorOf = (error) => String((error && error.message) || error);
const unsupported = "Unavailable";
/** @param {unknown} value */
const ok = (value) => ({ Ok: value === undefined ? null : value });
/// A `CapabilityError`: what `need` and `http` throw is one already.
/** @param {any} error */
const err = (error) => ({ Err: error === unsupported || error?.Status ? error : { Failed: errorOf(error) } });
/// Refuses what this browser cannot do.
/** @param {unknown} have */
const need = (have) => { if (!have) throw unsupported; };
/// Does `work` now, and replies with what it gave or why it failed: every
/// effect that can fail answers this way (L7-F9, L7-F17).
/** @param {any} answer @param {(answer?: any) => any} reply @param {() => any} work */
async function settle(answer, reply, work) {
  /** @type {any} */
  let result;
  try { result = ok(await work()); } catch (error) { result = err(error); }
  reply(answer(result));
}

function openDatabase() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open("rn", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("kv");
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

/** @param {unknown} mode @param {any} act */
async function database(mode, act) {
  const db = await openDatabase();
  try {
    return await new Promise((resolve, reject) => {
      const transaction = db.transaction("kv", mode);
      const request = act(transaction.objectStore("kv"));
      transaction.oncomplete = () => resolve(request.result);
      transaction.onerror = transaction.onabort = () => reject(transaction.error);
    });
  } finally {
    db.close();
  }
}

/** @param {any} state */
function permissionName(state) {
  return (/** @type {any} */ ({ granted: "Granted", denied: "Denied", prompt: "Prompt", default: "Prompt" }))[state] ?? "Unsupported";
}

/** @param {any} name */
async function queryPermission(name) {
  if (name === "notifications" && has("Notification")) return permissionName(Notification.permission);
  try { return permissionName((await navigator.permissions.query({ name })).state); } catch { return "Unsupported"; }
}

/** @type {Record<string, any>} */
const SENSORS = { accelerometer: "Accelerometer", gyroscope: "Gyroscope", magnetometer: "Magnetometer", "ambient-light": "AmbientLightSensor", "linear-acceleration": "LinearAccelerationSensor", gravity: "GravitySensor" };

/** @param {any} sensor */
function sensorValues(sensor) { return "illuminance" in sensor ? [sensor.illuminance] : [sensor.x, sensor.y, sensor.z]; }

/// Whether a sensor actually delivers here: a desktop browser may have the
/// API and no sensor behind it.
/** @param {string} name */
function probeSensor(name) {
  const Sensor = /** @type {any} */ (globalThis)[SENSORS[name]];
  if (typeof Sensor !== "function") return Promise.resolve(false);
  return new Promise((resolve) => {
    /** @type {any} */
    let sensor;
    /** @param {unknown} value */
    // May fail: already stopped.
    const done = (value) => { try { sensor?.stop(); } catch {} resolve(value); };
    try {
      sensor = new Sensor();
      sensor.onreading = () => done(true);
      sensor.onerror = () => done(false);
      sensor.start();
      setTimeout(() => done(false), 500);
    } catch {
      done(false);
    }
  });
}

/// What this browser can do, in this security context, under this page's
/// permissions policy: the effect names the application can use.
export async function caps() {
  const secure = has("isSecureContext") && isSecureContext;
  /** @type {any} */
  const nav = has("navigator") ? navigator : {};
  const storage = (() => { try { localStorage.setItem("rn:probe", "1"); localStorage.removeItem("rn:probe"); return true; } catch { return false; } })();
  /** @type {any} */
  const policy = has("document") ? document.permissionsPolicy ?? document.featurePolicy : null;
  /** @param {string} feature */
  const allowed = (feature) => !policy || policy.allowsFeature(feature);
  let bluetooth = false;
  if (secure && nav.bluetooth && allowed("bluetooth")) {
    try { bluetooth = await nav.bluetooth.getAvailability(); } catch {}
  }
  const sensor = secure && allowed("accelerometer") && (await probeSensor("accelerometer") || await probeSensor("ambient-light"));
  const database = has("indexedDB"), cache = secure && has("caches"), page = has("document");
  /** @type {Record<string, any>} */
  const have = {
    fetch: has("fetch"),
    store: storage,
    load: storage,
    db_put: database,
    db_get: database,
    cache_put: cache,
    cache_get: cache,
    copy: secure && nav.clipboard?.writeText,
    read_clipboard: secure && nav.clipboard?.readText && allowed("clipboard-read"),
    notify: has("Notification") && (config.sw || !/Android.*Chrome/.test(nav.userAgent)),
    permission: nav.permissions,
    request_permission: nav.permissions,
    share: secure && typeof nav.share === "function" && allowed("web-share"),
    locate: secure && nav.geolocation && allowed("geolocation"),
    open_file: page,
    save_file: page,
    download: page,
    socket_open: has("WebSocket"),
    worker: has("Worker"),
    vibrate: typeof nav.vibrate === "function",
    online: true,
    media: secure && nav.mediaDevices?.getUserMedia && (allowed("camera") || allowed("microphone")),
    bluetooth,
    sensor,
    history: has("history"),
    service_worker: secure && nav.serviceWorker,
  };
  return Object.keys(have).filter((name) => have[name]).sort();
}

/** @param {string} url @param {any} init */
async function http(url, init) {
  /** @type {Record<string, any>} */
  const headers = { ...init.headers };
  const target = local(url);
  const token = target.origin === location.origin && csrfToken();
  if (token) headers["x-csrf-token"] = token;
  const [response, text] = await answerOf(target, { ...init, headers });
  if (!response.ok) throw { Status: response.status };
  return text;
}

/// Where `key` of object store `store` is kept: each part escaped, so
/// ("a/b", "c") and ("a", "b/c") never share a name, as natively (L7-F9).
/** @param {...any} parts */
const dbName = (...parts) => parts.map((part) => part.replace(/[%/]/g, encodeURIComponent)).join("/");

/// The effects that answer once, with what they give or how they failed
/// (`settle`): the message to answer with is their last argument.
/** @type {Record<string, any>} */
const asked = {
  store: (/** @type {any[]} */ [name, value]) => localStorage.setItem(name, json(value)),
  load: (/** @type {any[]} */ [name]) => decoded(/** @type {any} */ (localStorage.getItem(name))),
  js: async (/** @type {any[]} */ [url, name, input]) => (await import(url))[name](input),
  httpGet: (/** @type {any[]} */ [url]) => http(url, { method: "GET" }),
  httpPost(/** @type {any[]} */ [url, body]) {
    let json = true;
    try { decoded(body); } catch { json = false; }
    return http(url, { method: "POST", body, headers: { "content-type": json ? "application/json" : "text/plain" } });
  },
  share: (/** @type {any[]} */ [title, text, url]) => { need(navigator.share); return navigator.share({ title, text, url: url || undefined }).then(() => null); },
  locate: async () => {
    need(navigator.geolocation);
    const { coords } = await new Promise((resolve, reject) => navigator.geolocation.getCurrentPosition(resolve, reject));
    return { latitude: coords.latitude, longitude: coords.longitude, accuracy: coords.accuracy };
  },
  openFile: async (/** @type {any[]} */ [accept]) => {
    const input = document.createElement("input");
    input.type = "file";
    if (accept) input.accept = accept;
    const file = await new Promise((resolve) => {
      input.onchange = () => resolve(/** @type {any} */ (input.files)[0]);
      input.oncancel = () => resolve(null);
      input.click();
    });
    return file ? { name: file.name, text: await file.text() } : null;
  },
  saveFile: async (/** @type {any[]} */ [name, text], /** @type {Island} */ island) => {
    if (typeof showSaveFilePicker !== "function") { perform(island, "download", [name, text]); return; }
    const writable = await (await showSaveFilePicker({ suggestedName: name })).createWritable();
    await writable.write(text);
    await writable.close();
  },
  dbPut: (/** @type {any[]} */ [store, key, value]) => database("readwrite", (/** @type {any} */ kv) => kv.put(clone(value), dbName(store, key))).then(() => null),
  dbGet: (/** @type {any[]} */ [store, key]) => database("readonly", (/** @type {any} */ kv) => kv.get(dbName(store, key))),
  cachePut: async (/** @type {any[]} */ [url]) => (await caches.open("rn-data")).add(url),
  cacheGet: async (/** @type {any[]} */ [url]) => (await caches.match(url))?.text(),
  readClipboard: () => { need(navigator.clipboard?.readText); return navigator.clipboard.readText(); },
  worker: (/** @type {any[]} */ [url, input], /** @type {Island} */ island) => new Promise((resolve, reject) => {
      const worker = new Worker(local(url), { type: "module" });
      /** @param {(value: any) => any} then */
      const end = (then) => (/** @type {Event} */ event) => { stop(); then(event); };
      const stop = island.hold(() => worker.terminate());
      worker.onmessage = end((/** @type {any} */ message) => resolve(message.data));
      worker.onerror = end((/** @type {any} */ error) => reject(error.message || "the worker failed"));
      worker.postMessage(input);
    }),
  media: async (/** @type {any[]} */ [audio, video]) => {
    need(navigator.mediaDevices?.getUserMedia);
    const tracks = (await navigator.mediaDevices.getUserMedia({ audio, video })).getTracks();
    return tracks.map((track) => { track.stop(); return track.kind; });
  },
  bluetooth: async (/** @type {any[]} */ [service]) => {
    need(navigator.bluetooth);
    return (await navigator.bluetooth.requestDevice({ filters: [{ services: [service] }] })).name || "";
  },
};

/** @type {Record<string, any>} */
const capabilityEffects = {
  /** @param {Island} island @param {unknown} arg1 @param {(answer?: any) => any} reply */
  permission(island, [name, answer], reply) { queryPermission(name).then((state) => reply(answer(state))); },
  /** @param {Island} island @param {unknown} arg1 @param {(answer?: any) => any} reply */
  async requestPermission(island, [name, answer], reply) {
    try {
      if (name === "notifications" && has("Notification")) await Notification.requestPermission();
      else if (name === "geolocation") await new Promise((resolve) => navigator.geolocation.getCurrentPosition(resolve, resolve));
      else if (name === "camera" || name === "microphone") {
        const stream = await navigator.mediaDevices.getUserMedia(name === "camera" ? { video: true } : { audio: true });
        stream.getTracks().forEach((track) => track.stop());
      } else if (name === "clipboard-read") await navigator.clipboard.readText();
    // May fail: the answer is the state.
    } catch {}
    reply(answer(await queryPermission(name)));
  },
  /** @param {any} island @param {unknown} arg1 @param {(answer?: any) => any} reply */
  socketOpen(island, [name, url, answer], reply) {
    island.sockets = island.sockets || {};
    /** @type {any} */
    let socket;
    try { socket = new WebSocket(local(url)); } catch (error) { reply(answer({ Failed: errorOf(error) })); return; }
    const former = island.sockets[name];
    island.sockets[name] = socket;
    const drop = island.hold(() => socket.close());
    // It takes the name of the one before, of which nothing more is heard.
    if (former) { former.onclose = former.onerror = null; former.close(); }
    // What is sent before it is open goes out first of all: before what the
    // island sends as it hears of that.
    /** @type {string[]} */
    const early = socket.early = [];
    socket.onopen = () => { early.forEach((text) => socket.send(text)); reply(answer("Opened")); };
    socket.onmessage = (/** @type {any} */ message) => reply(answer({ Message: String(message.data) }));
    socket.onerror = () => reply(answer({ Failed: "the connection failed" }));
    socket.onclose = () => { drop(); if (island.sockets[name] === socket) delete island.sockets[name]; reply(answer("Closed")); };
  },
  /** @param {any} island @param {unknown} arg1 */
  socketSend(island, [name, text]) {
    const socket = island.sockets?.[name];
    // One that is still connecting takes nothing yet.
    if (socket?.readyState === 0) socket.early.push(text);
    else socket?.send(text);
  },
  /** @param {any} island @param {unknown} arg1 */
  socketClose(island, [name]) { island.sockets?.[name]?.close(); },
  /** @param {Island} island @param {unknown} arg1 */
  vibrate(island, [milliseconds]) { if (typeof navigator.vibrate === "function") navigator.vibrate(milliseconds); },
  /** @param {Island} island @param {unknown} arg1 @param {(answer?: any) => any} reply */
  online(island, [answer], reply) {
    const tell = () => reply(answer(navigator.onLine));
    tell();
    island.on("online", tell, {}, window);
    island.on("offline", tell, {}, window);
  },
  /** @param {Island} island @param {unknown} arg1 @param {(answer?: any) => any} reply */
  sensor(island, [name, answer], reply) {
    const Sensor = /** @type {any} */ (globalThis)[SENSORS[name]];
    if (typeof Sensor !== "function") { reply(answer(err(unsupported))); return; }
    try {
      const sensor = new Sensor();
      sensor.onreading = () => reply(answer(ok(sensorValues(sensor))));
      sensor.onerror = (/** @type {any} */ event) => reply(answer(err(event.error || "the sensor failed")));
      island.listening.signal.addEventListener("abort", () => sensor.stop());
      sensor.start();
    } catch (error) {
      reply(answer(err(error)));
    }
  },
  /** @param {Island} island @param {unknown} arg1 @param {(answer?: any) => any} reply */
  capabilities(island, [answer], reply) { caps().then((names) => reply(answer(names))); },
};

/// Effects other runtime modules add (capabilities, Web milestone E).
/** @type {Record<string, any>} */
export const extraEffects = {};

/// Navigation (Web milestone G adds the in-page swap; this is the fallback).
/** @param {string} url */
export let navigate = (url) => { if (safeUrl(url) !== null) location.assign(url); };
/** @param {(event: any) => void} handler */
export function setNavigate(handler) { navigate = handler; }

// ------------------------------------------------------ live islands ----

/// A subtree held on the server (`C33`): its events go there over a
/// WebSocket (`rustnative-sync`'s frames), and the trees it renders come
/// back and are patched in. A dropped connection reconnects with the
/// session id and secret (only the connection that started a session may
/// resume it), resending what was not acknowledged, and offers the sealed
/// state the server last sent, which only the server can open; in `Auto`
/// mode, the client module takes over from the session's last state once
/// loaded.
export class LiveIsland extends Host {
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
    // Whether a control was let go: what it shows is the server's to say
    // again.
    this.owed = false;
    /** @type {any[]} */
    this.unacknowledged = [];
    /** @type {any} */
    this.socket = null;
    // The last value of each control past `UNACKNOWLEDGED`, until there is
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

  /// Connects again, later each time since a server last had this.
  retry() { this.later(() => this.connect(), minOf(5000, 100 * 2 ** minOf(this.retries++, 6))); }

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
      if (this.unacknowledged.length >= UNACKNOWLEDGED) break;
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
    this.syncControlled(this.root, element);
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
          this.owed = true;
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
      case "shortcuts":
        this.shortcuts = frame.keys;
        this.given = frame.given;
        break;
      case "drain":
        // The session and secret stay: the sealed state opens only with them.
        this.acknowledge(frame);
        if (frame.to) {
          // A part of a page stays at its page's address there.
          const { searchParams, pathname, search } = local(this.spec.url);
          this.spec.url = searchParams.has("_rn_live") ? local(frame.to).origin + pathname + search : frame.to;
        }
        this.socket?.close();
        this.socket = null;
        // One that never had this only sends it on, perhaps in a circle.
        if (this.welcomed) this.later(() => this.connect(), frame.after_ms || 0); else this.retry();
        this.welcomed = false;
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
      const box = rectOf(element);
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
      /** @param {unknown} a @param {unknown} b */
      const same = (a, b) => json(a).toLowerCase() === json(b).toLowerCase();
      /** @param {any} modifiers */
      const held = (modifiers) => Object.keys(event.modifiers).every((name) => Boolean(modifiers[name]) === event.modifiers[name]);
      const is = (/** @type {any} */ [key, modifiers]) => same(key, event.key) && held(modifiers);
      if (!this.shortcuts?.some(is)) return true;
      if (this.given?.some(is)) {
        // As core's `enter_of`: a control in the dialog on top, or in a page
        // without one, that answers Enter keeps it, a button once for each
        // press. And a key that is held on answers no dialog.
        const at = from.target, once = from.repeat && at.matches("button,a,select");
        if (event.key === "Enter" && !Object.values(event.modifiers).includes(true) && !once && ([...this.root.querySelectorAll("dialog,[role=dialog]")].filter((dialog) => !dialog.closest("[hidden]")).pop() ?? this.root).contains(at) && !at.matches("input:not([type=date],[role=combobox]),textarea[readonly]")) return true;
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
    if (queue.length < UNACKNOWLEDGED) { this.push(event); return; }
    // Past the bound a control's value waits, the last one only, and what
    // else is done is not sent: the page has to say so.
    if (whole) {
      const control = `${event.event} ${event.target}`;
      this.waiting.delete(control);
      this.waiting.set(control, event);
    } else {
      this.refuse(event);
      if (config.dev) console.warn(`rn: island ${this.index} refused ${event.event} on ${event.target}: the server has not answered ${UNACKNOWLEDGED} events`);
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
    const runtime = await import(import.meta.url);
    // A browser remembers a module that failed to load under its URL: a
    // retry asks under another.
    const attempt = this.attempts = (this.attempts ?? 0) + 1;
    const loaded = await import(attempt === 1 ? this.spec.m : `${this.spec.m}?retry=${attempt}`);
    const module = loaded.default(runtime, this.spec.fns ?? {});
    this.ready = (/** @type {any[]} */ undone) => {
      if (this.frames > 0 && this.snapshot === null) {
        console.error(`rn: island ${this.index} stays on the server, which hands over no state (LiveApp::handoff)`);
        return;
      }
      const island = new Island(this.index, module, this.snapshot, this.root, this.flow);
      island.masked = this.masked;
      if (!place(island, page)) return;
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
const UNACKNOWLEDGED = 128;

/// The events that are the whole new value of a control: only the last one of
/// a control counts, and it shows on the screen at once. `WireEvent::value_of`
/// has the same ones.
const VALUES = ["text_changed", "value_changed", "toggled", "selection_changed", "tab_selected", "date_changed"];

// A person can change a read-only tick, slider or select all the same: it shows
// what it was given again before the page sees it, or any island hears of it.
if (has("document")) for (const type of ["click", "input", "change"]) document.addEventListener(type, (/** @type {any} */ event) => {
  const at = event.target;
  if (!at.matches?.("select[aria-readonly=true],input:is([aria-readonly=true],[type=radio][aria-disabled=true])")) return;
  if (type === "click") { if (ticks(at.type)) event.preventDefault(); return; }
  if (at.type === "range") at.value = at.defaultValue;
  for (const option of at.options ?? []) option.selected = option.defaultSelected;
  event.stopImmediatePropagation();
}, true);

/// What the event of a number, slider or date field says is in it; `null`
/// where that is no whole number both sides count exactly, one out of the
/// control's range, or no date (yet):
/// no event is sent of it. `undefined` for another control.
/** @param {any} control */
function said({ type, value, validity }) {
  if (type === "date") {
    const match = /^(\d{4,})-(\d{2})-(\d{2})$/.exec(value);
    return match && { year: Number(match[1]), month: Number(match[2]), day: Number(match[3]) };
  }
  if (type !== "number" && type !== "range") return undefined;
  // The 1 of a 15, where 10 is the least, is not a value yet.
  if (validity?.rangeUnderflow || validity?.rangeOverflow) return null;
  return /^-?\d+$/.test(value) && Number.isSafeInteger(Number(value)) ? Number(value) : null;
}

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

/// The state `saved` keeps (`Island.kept`), if it was a state of `module`
/// as it is now: a new build's may have other fields (L7-F16). What was
/// kept before a state said its shape (2026-12) is read if it has the
/// fields `now` has.
/** @param {any} module @param {any} saved @param {unknown} now */
function stateOf(module, saved, now) {
  if (!saved || typeof saved !== "object") return undefined;
  if (saved.shape === module.shape && "state" in saved) return saved.state;
  return String(Object.keys(saved).sort()) === String(Object.keys(now ?? {}).sort()) ? saved : undefined;
}

/// Attaches every island the page declares; `restored` holds island states
/// to start from instead of the page's (a page returned to). Whether the
/// page is still there once they have. A virtual list goes back to where it
/// was as its island begins, or as it is displayed, and has its items a
/// frame later.
/** @param {any} [restored] */
export async function start(restored = null) {
  const of = page;
  const data = byId("rn-data");
  if (!data) return true;
  /** @type {any} */
  const declared = decoded(data.textContent ?? "");
  // The page's own elements: by the time a module has loaded, those of
  // another page may be there.
  const roots = (declared.islands || []).map((/** @type {any} */ spec) => document.querySelector(`[data-rn-i="${spec.i}"]`));
  Object.assign(config, declared.config || {});
  for (const { m } of declared.islands || []) if (m) modules.set(moduleName(m), m);
  census.created += document.querySelectorAll("[data-rn-i] [id], [data-rn-i][id]").length;
  // Generated modules receive this runtime's own namespace.
  const runtime = await import(import.meta.url);
  navigation();
  serviceWorker();
  development();
  if (restored === null && history.state?.rn && (arrivedByHistory() || owed.reloaded)) restored = owed.states;
  owed.states = { ...restored };
  /// The host of `spec`, for `place` to put on the page.
  /** @param {any} spec @param {HTMLElement} root @returns {Promise<any>} */
  const make = async (spec, root) => {
    if (spec.kind === "client") {
      const loaded = await import(spec.m);
      const module = loaded.default(runtime, spec.fns ?? {});
      let state = spec.s;
      if (spec.persist) {
        // May fail: storage refused.
        try { const kept = localStorage.getItem(keptAs("persist", spec.name)); if (kept !== null) state = stateOf(module, decoded(kept), spec.s) ?? state; } catch {}
      }
      if (restored) state = stateOf(module, restored[spec.i], spec.s) ?? state;
      const island = new Island(spec.i, module, state, root, spec.flow);
      island.persist = spec.persist ? keptAs("persist", spec.name) : null;
      island.fresh = Boolean(spec.fresh) || state !== spec.s;
      return island;
    }
    if (spec.kind === "live") return new LiveIsland(spec, root);
    // Loaded only here, as the module is as it begins: a page with no
    // WebAssembly subtree fetches neither. The file beside this one.
    if (spec.kind === "wasm") {
      const { WasmIsland, WorkerIsland } = (await import(import.meta.url.replace(/rn(?=[^/]*$)/, "rn-wasm"))).default(runtime);
      return spec.worker ? new WorkerIsland(spec, root) : new WasmIsland(spec, root);
    }
    return extraIslands[spec.kind]?.(spec, root, runtime);
  };
  // One island that does not start leaves the others, and the page.
  await Promise.all((declared.islands || []).map(async (/** @type {any} */ spec, /** @type {number} */ at) => {
    const root = roots[at];
    if (!root) return;
    /** @type {any} */
    let host = null;
    try {
      host = await make(spec, root);
      if (host && place(host, of)) {
        delete owed.states[spec.i];
        // Twice: what begins may replace the server's elements, or load
        // for as long as a person scrolls them.
        putBack(host.scope);
        await host.begin?.();
        if (of === page) putBack(host.scope, true);
      }
    } catch (error) {
      host ??= new Host(spec.i, spec.name ?? spec.component, root);
      if (place(host, of)) host.fail(error);
    }
  }));
  if (of !== page) return false;
  mark("data-rn-ready");
  tell("rn:ready");
  return true;
}

/// Island kinds other runtime modules add (WebAssembly subtrees).
/** @type {Record<string, any>} */
export const extraIslands = {};

// ------------------------------------------------ navigation (G) ----

let navigating = false;
const adopted = new Set();
// The history entry the page on screen belongs to (`history.state` has
// already moved on when `popstate` fires).
/** @type {any} */
let current = null;
// The address of that page, without its fragment, and how many navigations
// began: one overtaken by a later one does nothing.
/** @type {any} */
let shown = null;
let journeys = 0;

const address = () => location.pathname + location.search;

/// The element a fragment names, as it is written or percent-decoded.
/** @param {string} hash */
function anchor(hash) {
  const name = hash.slice(1);
  let decoded = name;
  // May fail: a `%` of its own.
  try { decoded = decodeURIComponent(name); } catch {}
  return byId(name) ?? byId(decoded);
}

/** @returns {boolean} */
const arrivedByHistory = () => /** @type {any} */ (performance.getEntriesByType("navigation")[0])?.type === "back_forward";

function newEntry() {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

/// Names the entry the page is at, if nothing has yet.
function nameEntry() { if (!history.state?.rn) history.replaceState({ ...history.state, rn: newEntry() }, ""); }

/// What the islands of the page being left hold, and where its virtual lists
/// are scrolled, for a return to it; of an island that has not begun, what it
/// was to be given.
function entry() {
  const states = { ...owed.states }, lists = { ...owed.lists };
  // An island whose state may hold a password starts again, as does one
  // that keeps none (`WasmIsland`).
  islands.forEach((island, index) => { if (island instanceof Island && !island.masked) states[index] = island.kept(); });
  for (const list of /** @type {NodeListOf<HTMLElement>} */ (document.querySelectorAll("[data-vlist][id]"))) lists[list.id] = standing(list);
  return { states, lists, scroll: [scrollX, scrollY] };
}

function saveEntry() {
  // May fail: storage refused.
  try { if (current) sessionStorage.setItem(keptAs("entry", current), json(entry())); } catch {}
}

/// The page is left: what it started is over.
function teardown() {
  page++;
  for (const island of islands) island?.end?.();
  islands.length = 0;
  topics.clear();
}

/// Where the browser keeps `name` — a persistent island's state, or a
/// history entry of this tab: per owner (who is signed in, as the server names
/// them), so the next person at a shared browser starts afresh (`L7-F9`).
/** @param {string} kind @param {unknown} name */
const keptAs = (kind, name) => `rn:${kind}:${config.owner ? `${config.owner}:` : ""}${name}`;

/// Drops what is kept of other owners than the page's, and what was kept
/// before it was kept per owner: it belongs to whoever used the browser
/// before. A page that names no owner (a static export) says nothing of who
/// is there.
function forgetOtherOwners() {
  if (!config.owner) return;
  try {
    for (const [store, kind] of /** @type {[Storage, string][]} */ ([[localStorage, "persist"], [sessionStorage, "entry"]])) {
      for (const key of Object.keys(store)) if (key.startsWith(`rn:${kind}:`) && !key.startsWith(keptAs(kind, ""))) store.removeItem(key);
    }
  // May fail: storage refused.
  } catch {}
}

/** @param {string} text */
function sheetOf(text) {
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(text);
  return sheet;
}

/// A stylesheet from another document, through the CSS object model: the
/// page's policy allows it with no nonce.
/** @param {string} text */
function adoptCss(text) {
  if (adopted.has(text) || !has("CSSStyleSheet")) return;
  adopted.add(text);
  document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheetOf(text)];
}

/// The stylesheets of the page client navigation showed last, by text: the
/// next navigation replaces them with its page's, so an earlier page's rules
/// never apply to a later one (`L7-F9`).
/** @type {Map<any, any>} */
const pageSheets = new Map();

/** @param {any[]} texts */
function adoptPageCss(texts) {
  if (!has("CSSStyleSheet")) return;
  const keep = new Set(texts);
  const stale = new Set();
  for (const [text, sheet] of pageSheets) if (!keep.has(text)) { stale.add(sheet); pageSheets.delete(text); }
  /** @type {any[]} */
  const added = [];
  for (const text of keep) {
    if (pageSheets.has(text)) continue;
    const sheet = sheetOf(text);
    pageSheets.set(text, sheet);
    added.push(sheet);
  }
  document.adoptedStyleSheets = [...document.adoptedStyleSheets.filter((sheet) => !stale.has(sheet)), ...added];
}

/** @type {any[]} */
const HEAD_KEYED = ['meta[name="description"]', 'meta[property^="og:"]', 'meta[name^="twitter:"]', 'link[rel="canonical"]', 'link[rel="alternate"]', 'script[type="application/ld+json"]'];

/// The client modules this document's pages have named, each by its address
/// without its hash: a browser keeps one it has loaded.
/** @type {Map<string, string>} */
const modules = new Map();

/** @param {string} url */
function moduleName(url) { return url.replace(/\.[^.]*\.js$/, ""); }

/// Client-side navigation: the next page's document replaces this one's
/// body and head metadata, and its islands attach, while the runtime and
/// its modules stay loaded. Anything else — another origin, a download, a
/// failure — is an ordinary navigation.
/** @param {string} url @param {unknown} [push] */
export async function go(url, push = true) {
  // `fx.navigate` carries application data: a `javascript:` address must
  // not reach `location.assign` (L7-F1).
  if (safeUrl(url) === null) return;
  const target = local(url);
  if (target.origin !== location.origin) { location.assign(target.href); return; }
  const journey = ++journeys;
  /** @type {any} */
  let response;
  let text = null;
  try {
    // A page fetched ahead is for one navigation: its body is read once.
    const early = prefetched.get(target.href);
    prefetched.delete(target.href);
    response = (early && await early) || await fetchPage(target.href);
    if ((response.headers.get("content-type") || "").includes("text/html")) text = await response.text();
  // May fail: the browser goes there itself, and says what is wrong.
  } catch {}
  if (journey !== journeys) return;
  if (text === null) { location.assign(target.href); return; }
  const next = new DOMParser().parseFromString(text, "text/html");
  // A page of another build is not for this one's runtime: the browser
  // loads it, with its own. Every page says its build, one with no island
  // too; and a module here under another hash is another build's, whatever
  // the page says.
  const declared = decoded(next.getElementById("rn-data")?.textContent || "{}");
  /** @type {any[]} */
  const islands = declared.islands ?? [];
  if (next.documentElement.dataset.rnBuild !== document.documentElement.dataset.rnBuild
    || islands.some(({ m }) => m && (modules.get(moduleName(m)) ?? m) !== m)) {
    if (push) location.assign(target.href);
    if (address() === target.pathname + target.search) location.reload();
    return;
  }
  prefetched.clear();
  prefetches = 0;
  saveEntry();
  teardown();
  // The first page's own styles (the framework's, `data-rn`) leave with
  // it; each later page's are adopted in place of the one before. Styles
  // other code inserted stay.
  document.querySelectorAll("style[data-rn]").forEach((style) => style.remove());
  adoptPageCss([...next.querySelectorAll("style")].map((style) => style.textContent));
  // A stylesheet the next page links (a static export's): linked here too,
  // once.
  for (const link of next.querySelectorAll('link[rel="stylesheet"]')) {
    const href = link.getAttribute("href");
    if (href && !document.head.querySelector(`link[rel="stylesheet"][href="${CSS.escape(href)}"]`)) document.head.appendChild(document.importNode(link, true));
  }
  // A streamed page's boundaries came as templates for its own scripts to
  // put in place, and an imported script does not run (`FILL`).
  for (const filled of /** @type {NodeListOf<HTMLTemplateElement>} */ (next.querySelectorAll('template[id^="rn-f-"]'))) {
    next.getElementById(filled.id.slice(5))?.replaceWith(filled.content);
    filled.remove();
  }
  document.title = next.title;
  for (const selector of HEAD_KEYED) {
    document.head.querySelectorAll(selector).forEach((node) => node.remove());
    next.head.querySelectorAll(selector).forEach((node) => document.head.appendChild(document.importNode(node, true)));
  }
  for (const name of ["lang", "dir"]) {
    const value = next.documentElement.getAttribute(name);
    if (value === null) document.documentElement.removeAttribute(name); else document.documentElement.setAttribute(name, value);
  }
  const at = response.redirected ? response.url + target.hash : target.href;
  if (push) history.pushState({ rn: newEntry() }, "", at);
  else nameEntry();
  current = history.state.rn;
  shown = address();
  // Before the body: a custom element begins as it is put in.
  const saved = owe(current, declared);
  document.body.replaceWith(document.importNode(next.body, true));
  if (!await start(saved ? saved.states : null)) return;
  if (saved) scrollTo(saved.scroll[0], saved.scroll[1]);
  else if (target.hash) anchor(target.hash)?.scrollIntoView();
  else if (push) scrollTo(0, 0);
  tell("rn:navigated", { url: at });
}

// Prefetching (`C42-3`): a same-origin link is fetched ahead when the
// pointer rests on it or it scrolls into view — at most a few per page, and
// never when the person asked to save data.
/** @type {Map<any, any>} */
export const prefetched = new Map();
const PREFETCH_LIMIT = 6;
let prefetches = 0;
/** @type {any} */
let observer = null;

/** @param {any} link */
function prefetch(link) {
  if (!link || !link.href || link.target || link.hasAttribute("download")) return;
  if (/** @type {any} */ (navigator).connection?.saveData) return;
  const url = local(link.href);
  url.hash = "";
  if (url.origin !== location.origin || url.href === new URL(location.href).href || prefetched.has(url.href) || prefetches >= PREFETCH_LIMIT) return;
  prefetches++;
  prefetched.set(url.href, fetchPage(url.href).catch(() => null));
  // Used soon or not at all: the page may have changed since (L7-F16).
  setTimeout(() => prefetched.delete(url.href), 30000);
  tell("rn:prefetch", { url: url.href });
}

function watchLinks() {
  if (!has("IntersectionObserver")) return;
  observer?.disconnect();
  observer = new IntersectionObserver((entries) => {
    for (const entry of entries) if (entry.isIntersecting) { prefetch(entry.target); observer.unobserve(entry.target); }
  });
  for (const link of document.querySelectorAll("a[href]")) if (!/** @type {any} */ (link.getAttribute("href")).startsWith("#")) observer.observe(link);
}

/// Installs navigation once: links and `fx.navigate` stay in the page,
/// back and forward restore each page with its islands' state, and the
/// islands hear when the page is hidden and shown again.
function navigation() {
  if (navigating) return;
  navigating = true;
  nameEntry();
  current = history.state.rn;
  shown = address();
  setNavigate((/** @type {string} */ url) => { go(url, true); });
  document.addEventListener("click", (event) => {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    const link = /** @type {any} */ (event.target).closest?.("a[href]") ?? null;
    if (!link || link.target || link.hasAttribute("download")) return;
    if (!link.getAttribute("href")) return;
    const url = local(link.href);
    // To a part of the page on screen the browser goes itself.
    if (url.href.includes("#") && url.pathname + url.search === address()) return;
    if (url.origin !== location.origin) return;
    event.preventDefault();
    go(url.href, true);
  });
  window.addEventListener("popstate", (event) => {
    // An entry this runtime did not make (a fragment's) is the page on
    // screen if it has its address, and otherwise a page to go to (L7-F27).
    if (!event.state?.rn && address() === shown) history.replaceState({ ...event.state, rn: current }, "");
    if (history.state?.rn !== current || address() !== shown) go(location.href, false);
    else journeys++;
  });
  document.addEventListener("pointerover", (event) => { prefetch(/** @type {any} */ (event.target).closest?.("a[href]")); });
  document.addEventListener("rn:ready", watchLinks);
  document.addEventListener("scroll", ({ target }) => saw(target), { capture: true, passive: true });
  // The head's listener has noted what scrolled up to now. It stays, and is
  // to put nothing in the map first: `saw` forgets what is gone as it adds.
  /** @type {any} */ (globalThis).rnScrolled = { set() {} };
  // The style sheet may stop a box as well: of what it goes by, a page hears
  // of the window's size and of the colour scheme. Now of what it stopped
  // before this.
  const stopped = () => { for (const [box, did] of scrolled) follow(box, did); };
  stopped();
  const settle = () => {
    stopped();
    // The editor in focus has its hidden field where it was before that: the
    // next letter would scroll back what is at its start now.
    /** @type {any} */
    let at = document;
    while (at = (at.shadowRoot ?? at).activeElement) at.dispatchEvent(new Event("rn:size", { bubbles: true }));
  };
  window.addEventListener("resize", settle);
  globalThis.matchMedia?.("(prefers-color-scheme: dark)").addEventListener("change", settle);
  window.addEventListener("pagehide", saveEntry);
  document.addEventListener("visibilitychange", () => {
    const value = document.hidden ? "Suspending" : "Resuming";
    for (const island of islands) {
      // A page that is hidden may not run again.
      island?.release();
      if (island instanceof Island) island.dispatch({ type: "Lifecycle", value });
    }
  });
}

// ---------------------------------------------- custom elements (C43) ----

/** @param {string} field */
function attributeName(field) {
  return field.replace(/_/g, "-");
}

/** @param {any} value @param {unknown} like */
function parseAttribute(value, like) {
  if (typeof like === "number") return value === null ? like : Number(value);
  if (typeof like === "boolean") return value !== null && value !== "false";
  if (isText(like)) return value ?? "";
  try { return value === null ? like : decoded(value); } catch { return like; }
}

/// Defines `<tag>` over a client component: its state's fields are the
/// element's attributes (kebab-case) and properties, its published values
/// (`fx.publish`) are DOM events on it, and it renders in light DOM, so
/// labels and `aria-*` references keep working across it.
/** @param {string} tag @param {any} make @param {any} initial @param {unknown} [fns] @param {string} [css] */
export async function defineElement(tag, make, initial, fns = {}, css = "") {
  const runtime = await import(import.meta.url);
  if (css) adoptCss(css);
  const module = make(runtime, fns);
  const fields = Object.keys(initial);
  // The page its elements are counted on: each is to be called there what
  // it was called when the page was left.
  let of = page, elements = 0;
  class RustNativeElement extends HTMLElement {
    static get observedAttributes() { return fields.map(attributeName); }

    /** @this {any} */
    connectedCallback() {
      if (this.island && !this.island.ended) return;
      // Put back into a document: it goes on from the state it had.
      const state = clone(this.island ? this.island.state : initial);
      this.island?.root.remove();
      for (const field of this.island ? [] : fields) {
        const value = this.getAttribute(attributeName(field));
        if (value !== null) state[field] = parseAttribute(value, initial[field]);
      }
      for (const field of fields) {
        // A property set before the element was defined.
        if (Object.hasOwn(this, field)) { state[field] = this[field]; delete this[field]; }
      }
      const root = document.createElement("div");
      this.appendChild(root);
      /** @type {any} */
      const island = new Island(-1, module, state, root, { t: "root" });
      if (of !== page) { of = page; elements = 0; }
      island.page = page;
      island.scope = this.island?.page === page ? this.island.scope : `${tag}-${elements++}-`;
      island.element = this;
      this.island = island;
      island.attach(true);
      putBack(island.scope, true);
    }

    /** @this {any} */
    disconnectedCallback() {
      this.island?.gone();
      // Not one that only moves within the document.
      queueMicrotask(() => { if (!this.isConnected) this.island?.end(); });
    }

    /** @this {any} @param {string} name @param {unknown} old @param {unknown} value */
    attributeChangedCallback(name, old, value) {
      if (!this.island || old === value) return;
      /** @type {any} */
      const field = fields.find((candidate) => attributeName(candidate) === name);
      this.island.state[field] = parseAttribute(value, initial[field]);
      this.island.schedule();
    }
  }
  for (const field of fields) {
    Object.defineProperty(RustNativeElement.prototype, field, {
      get() { return this.island ? this.island.state[field] : undefined; },
      /** @param {unknown} value */
      set(value) { if (this.island) { this.island.state[field] = value; this.island.schedule(); } },
      configurable: true,
    });
  }
  if (!customElements.get(tag)) customElements.define(tag, RustNativeElement);
}

// ------------------------------------------------ user metrics (C42) ----

/** @type {Record<string, any>} */
const vitals = { lcp: null, cls: 0, inp: null, ready: null };
if (has("PerformanceObserver") && has("document")) {
  /** @param {string} type @param {any} take @param {any} [options] */
  const observe = (type, take, options = {}) => {
    // May fail: not measured here.
    try { new PerformanceObserver((list) => { for (const entry of list.getEntries()) take(entry); }).observe({ type, buffered: true, ...options }); } catch {}
  };
  observe("largest-contentful-paint", (/** @type {any} */ entry) => { vitals.lcp = entry.renderTime || entry.loadTime || entry.startTime; });
  observe("layout-shift", (/** @type {any} */ entry) => { if (!entry.hadRecentInput) vitals.cls += entry.value; });
  observe("event", (/** @type {any} */ entry) => { if (entry.interactionId) vitals.inp = maxOf(vitals.inp ?? 0, entry.duration); }, { durationThreshold: 16 });
  document.addEventListener("rn:ready", () => { vitals.ready ??= performance.now(); });
}

/// The page's user-centric metrics so far: largest contentful paint,
/// cumulative layout shift, interaction to next paint (all in
/// milliseconds but the shift), and when its islands were ready.
/// Changes theme tokens in place, as a theme or scheme change does on the
/// native backends: every element reading one restyles, none is re-rendered,
/// and nothing reloads. `tokens` maps a token name (`color-blue-500`) to its
/// new CSS value.
/** @param {any[]} tokens */
export function applyTokens(tokens) {
  const style = document.documentElement.style;
  for (const [name, value] of Object.entries(tokens)) style.setProperty(`--${name}`, String(value));
}

/// Answers the inspection protocol (Milestone 44) for this page, in the
/// shapes a native backend's inspection server replies with: `hello`,
/// `realized` (each framework element, its tag, and its rectangle in its
/// parent's), `lifetimes` (the element census), and `capabilities` (what
/// this browser offers, against the Web's capability and style tables).
/// Any DevTools-protocol client reaches it by evaluating
/// `(await import(runtime)).inspect("realized")`.
/** @param {any} request */
export async function inspect(request) {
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
      return { created: maxOf(census.created, live), destroyed: maxOf(0, census.created - live), live, recent: [] };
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

export function metrics() {
  return { ...vitals };
}

// ------------------------------------------------- development (J) ----

/// Under `rustnative dev web`: a rebuild reloads the page with its islands'
/// state. What listens for one is a script that no other page loads.
function development() {
  if (config.dev && has("EventSource")) import("./rebuild.js").then(({ listen }) => listen(reloadKeepingState));
}

/// Keeps the page's state for the reload to come.
function saveForReload() {
  // May fail: storage refused: the state starts again.
  try { sessionStorage.setItem("rn:restore", json([current, entry()])); } catch {}
}

function reloadKeepingState() {
  saveForReload();
  location.reload();
}

// ----------------------------------------------------- offline (I) ----

/** @type {any} */
let registration = null;
let updating = false;

/// Registers the application's service worker, announces a new build's
/// waiting worker (`rn:update`), and has the worker deliver calls queued
/// offline whenever the page is online.
function serviceWorker() {
  const worker = has("navigator") && navigator.serviceWorker;
  if (!config.sw || !worker || registration) return;
  const announce = () => {
    mark("data-rn-update");
    tell("rn:update");
  };
  worker.register(config.sw, { scope: `${config.base}/` }).then((found) => {
    registration = found;
    if (found.waiting && worker.controller) announce();
    found.addEventListener("updatefound", () => {
      const next = found.installing;
      if (next) next.addEventListener("statechange", () => { if (next.state === "installed" && worker.controller) announce(); });
    });
  }, (error) => console.error("rn: the service worker did not register", error));
  worker.addEventListener("controllerchange", () => { if (updating) location.reload(); });
  // A call queued for an earlier build never runs: the worker tells the
  // open pages once (`rn:stale-calls`, its address and body in `detail`),
  // or, with none open, this page when it starts and asks for the queue
  // (below), so the page may tell the person. So too for a call that may or
  // may not have taken effect (`rn:unknown-calls`).
  worker.addEventListener("message", (event) => {
    const { type, url, body } = event.data ?? {};
    if (type === "rn:stale-calls" || type === "rn:unknown-calls") tell(type, { url, body });
  });
  const replay = () => { worker.controller?.postMessage("rn:replay"); };
  window.addEventListener("online", replay);
  if (navigator.onLine) replay();
}

/// Asks the server for a new build now (the browser also checks on its own).
export async function checkUpdate() {
  if (!registration) return;
  await registration.update();
  // A check the browser had already begun (its own, after a navigation)
  // answers for this one too, with the script it fetched before the new
  // build was there: one that found nothing is asked again, now that it
  // has settled.
  if (!registration.installing && !registration.waiting) await registration.update();
}

/// Applies a waiting build: the page reloads, and its islands come back
/// with the state they had.
export function applyUpdate() {
  if (!registration?.waiting) return false;
  updating = true;
  saveForReload();
  registration.waiting.postMessage("rn:apply-update");
  return true;
}

if (has("document") && byId("rn-data")) {
  owe(history.state?.rn, decoded(byId("rn-data").textContent));
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", () => { start(); });
  else start();
}