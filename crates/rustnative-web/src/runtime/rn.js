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

// ---------------------------------------------------------------- hash --

export function cyrb53(text) {
  let h1 = 0xdeadbeef, h2 = 0x41c6ce57;
  for (let i = 0; i < text.length; i++) {
    const ch = text.charCodeAt(i);
    h1 = Math.imul(h1 ^ ch, 2654435761);
    h2 = Math.imul(h2 ^ ch, 1597334677);
  }
  h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507);
  h1 ^= Math.imul(h2 ^ (h2 >>> 13), 3266489909);
  h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507);
  h2 ^= Math.imul(h1 ^ (h1 >>> 13), 3266489909);
  return 4294967296 * (2097151 & h2) + (h1 >>> 0);
}

export function className(prefix, text) {
  return prefix + cyrb53(text).toString(36);
}

// ------------------------------------------------------- integers ----

export const MAX_SAFE = 9007199254740991;

/// A panic in client logic: the error Rust raises for the same operation.
export class Panic extends Error {
  constructor(message) { super(message); this.name = "Panic"; }
}

export function panic(message) { throw new Panic(message); }

const RANGES = {
  i8: [-128, 127], i16: [-32768, 32767], i32: [-2147483648, 2147483647],
  u8: [0, 255], u16: [0, 65535], u32: [0, 4294967295],
  i64: [-MAX_SAFE, MAX_SAFE], isize: [-MAX_SAFE, MAX_SAFE],
  u64: [0, MAX_SAFE], usize: [0, MAX_SAFE],
};
const BITS = { i8: 8, i16: 16, i32: 32, i64: 64, isize: 64, u8: 8, u16: 16, u32: 32, u64: 64, usize: 64 };
const SIGNED = { i8: true, i16: true, i32: true, i64: true, isize: true };

function inRange(value, kind, operation) {
  const range = RANGES[kind];
  if (!(value >= range[0] && value <= range[1])) panic(`attempt to ${operation} with overflow`);
  return value + 0; // never -0
}

export function add(a, b, kind) { return inRange(a + b, kind, "add"); }
export function sub(a, b, kind) { return inRange(a - b, kind, "subtract"); }
export function mul(a, b, kind) {
  const product = a * b;
  if (Math.abs(product) > MAX_SAFE) panic("attempt to multiply with overflow");
  return inRange(product, kind, "multiply");
}
export function div(a, b, kind) {
  if (b === 0) panic("attempt to divide by zero");
  if (Math.abs(a) > 2147483647 || Math.abs(b) > 2147483647) {
    return inRange(Number(BigInt(a) / BigInt(b)), kind, "divide");
  }
  return inRange(Math.trunc(a / b), kind, "divide");
}
export function rem(a, b, kind) {
  if (b === 0) panic("attempt to calculate the remainder with a divisor of zero");
  if (b === -1 && a === RANGES[kind][0] && SIGNED[kind]) panic("attempt to calculate the remainder with overflow");
  return (a % b) + 0;
}
export function neg(a, kind) { return inRange(-a, kind, "negate"); }

/// `value as kind` for an integer target, from the source type the
/// translator knows (`from`: "int", "float", "bool", or "char"); never
/// guessed from the value, since a whole-number float is still a float
/// (L7-F28). From an integer, Rust's wrapping cast; from a float, its
/// saturating one (NaN is zero). Either way a result beyond ±(2^53 − 1) is
/// an overflow, as `rt::cast` and `rt::cast_float` make it in Rust.
const FULL = {
  i64: [-(2n ** 63n), 2n ** 63n - 1n], isize: [-(2n ** 63n), 2n ** 63n - 1n],
  u64: [0n, 2n ** 64n - 1n], usize: [0n, 2n ** 64n - 1n],
};
export function castInt(value, kind, from) {
  const bits = BITS[kind];
  let result;
  if (from === "float") {
    if (Number.isNaN(value)) return 0;
    if (bits === 64) {
      const [min, max] = FULL[kind];
      const truncated = Number.isFinite(value) ? BigInt(Math.trunc(value)) : value > 0 ? max : min;
      result = Number(truncated < min ? min : truncated > max ? max : truncated);
    } else {
      const range = RANGES[kind];
      result = Math.min(range[1], Math.max(range[0], Math.trunc(value)));
    }
  } else {
    if (from === "bool") value = value ? 1 : 0;
    else if (from === "char") value = value.codePointAt(0);
    const wide = BigInt(value);
    result = Number(SIGNED[kind] ? BigInt.asIntN(bits, wide) : BigInt.asUintN(bits, wide));
  }
  if (Math.abs(result) > MAX_SAFE) panic("attempt to cast with overflow");
  return result + 0;
}

export function castFloat(value, kind) {
  if (typeof value === "boolean") value = value ? 1 : 0;
  return kind === "f32" ? Math.fround(value) : value;
}

export function charFromU8(value) { return String.fromCodePoint(value); }

// ---------------------------------------------------- formatting ----

/// A float as Rust's `Display` writes it: the shortest digits that read
/// back to the same value, never in exponent form.
export function float(value, kind) {
  if (Number.isNaN(value)) return "NaN";
  if (value === Infinity) return "inf";
  if (value === -Infinity) return "-inf";
  if (value === 0) return Object.is(value, -0) ? "-0" : "0";
  let text;
  if (kind === "f32") {
    // At a power of two the interval above is twice as wide as below, so
    // where the nearest decimal of a length lies below and does not read
    // back, the next one up may. Elsewhere it is farther than the nearest.
    const magnitude = Math.abs(value);
    const power = magnitude === 2 ** Math.round(Math.log2(magnitude));
    for (let precision = 1; precision <= 9; precision++) {
      text = value.toPrecision(precision);
      if (Math.fround(Number(text)) === value) break;
      if (power && Math.abs(Number(text)) < magnitude) {
        const [digits, exponent] = Math.abs(Number(text)).toExponential(precision - 1).replace(".", "").split("e");
        const up = `${value < 0 ? "-" : ""}${Number(digits) + 1}e${Number(exponent) - precision + 1}`;
        if (Math.fround(Number(up)) === value) { text = up; break; }
      }
    }
    text = String(Number(text));
  } else {
    text = String(value);
    // Where two shortest forms are equally near, JavaScript takes the even
    // one and Rust the one away from zero, as `toPrecision` does. A tie is
    // m / 2^s whose exact decimal has 17 or 18 digits (so s <= 25), written
    // in 16 or 17 digits; JavaScript has then picked an even last digit.
    if (!Number.isInteger(value) && Math.abs(value) >= 2 ** -25) {
      const digits = text.replace(/e.*|\D/g, "").replace(/^0+|0+$/g, "");
      if (digits.length >= 16 && digits.charCodeAt(digits.length - 1) % 2 === 0) {
        const away = value.toPrecision(digits.length);
        if (Number(away) === value) text = away;
      }
    }
  }
  return positional(text);
}

function positional(text) {
  const match = /^(-?)(\d+)(?:\.(\d+))?e([+-]\d+)$/.exec(text);
  if (!match) return text;
  const [, sign, whole, fraction = "", exponentText] = match;
  const exponent = Number(exponentText);
  const digits = whole + fraction;
  const point = whole.length + exponent;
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
export function fixed(value, precision) {
  if (Number.isNaN(value)) return "NaN";
  if (!Number.isFinite(value)) return value > 0 ? "inf" : "-inf";
  const negative = value < 0 || Object.is(value, -0);
  const view = new DataView(new ArrayBuffer(8));
  view.setFloat64(0, Math.abs(value));
  const bits = view.getBigUint64(0);
  const exponentBits = Number((bits >> 52n) & 0x7ffn);
  let mantissa = bits & 0xfffffffffffffn;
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
export function display(value, kind) {
  if (kind === "f64" || kind === "f32") return float(value, kind);
  if (typeof value === "number") return Number.isInteger(value) ? String(value + 0) : float(value, "f64");
  if (typeof value === "boolean") return value ? "true" : "false";
  if (typeof value === "string") return value;
  if (value && typeof value === "object" && value.__display) return value.__display();
  return String(value);
}

const ESCAPES = { '"': '\\"', "\\": "\\\\", "\n": "\\n", "\r": "\\r", "\t": "\\t", "\0": "\\0" };

/// A string as `{:?}` writes it.
// Rust's `is_printable` is false for control, format, surrogate,
// private-use, and unassigned characters, and separators other than the
// space; `Debug` also escapes every grapheme extender.
const UNPRINTABLE = /^(?:[\p{Cc}\p{Cf}\p{Cs}\p{Co}\p{Cn}\p{Zl}\p{Zp}]|(?! )\p{Zs})$/u;

export function debugString(text, quote) {
  let out = quote;
  for (const ch of text) {
    const code = ch.codePointAt(0);
    if (ch === quote || (ch in ESCAPES && ch !== (quote === '"' ? "'" : '"'))) out += ESCAPES[ch] ?? "\\" + ch;
    else if (UNPRINTABLE.test(ch) || /^\p{Grapheme_Extend}$/u.test(ch)) out += "\\u{" + code.toString(16) + "}";
    else out += ch;
  }
  return out + quote;
}

/// Applies a format spec: `{ fill, align, sign, width, zero, radix, upper }`.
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
    if (spec.alternate) prefix = { 16: "0x", 2: "0b", 8: "0o" }[spec.radix];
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
  const left = Math.floor(missing / 2);
  return fill.repeat(left) + text + fill.repeat(missing - left);
}

// --------------------------------------------------------- strings ----

export function utf8len(text) {
  let length = 0;
  for (const ch of text) {
    const code = ch.codePointAt(0);
    length += code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;
  }
  return length;
}

export function charCount(text) { return [...text].length; }

const WHITE = /^[\p{White_Space}]+|[\p{White_Space}]+$/gu;
export function trim(text) { return text.replace(WHITE, ""); }
export function trimStart(text) { return text.replace(/^[\p{White_Space}]+/u, ""); }
export function trimEnd(text) { return text.replace(/[\p{White_Space}]+$/u, ""); }
export function splitWhitespace(text) { return text.split(/[\p{White_Space}]+/u).filter((part) => part !== ""); }
/// `str::lines`: a line ends at `\n` or `\r\n`; a `\r` not before a `\n`
/// stays, and a final empty line is not one.
export function lines(text) {
  if (text === "") return [];
  const parts = text.split("\n");
  const last = parts.pop();
  const out = parts.map((line) => (line.endsWith("\r") ? line.slice(0, -1) : line));
  if (last !== "") out.push(last);
  return out;
}
/// `str::split` by a string: an empty separator matches at every
/// character boundary, both ends included (`"ab"` gives `"", "a", "b", ""`).
export function split(text, separator) {
  return separator === "" ? ["", ...text, ""] : text.split(separator);
}
export function replaceAll(text, from, to) { return split(text, from).join(to); }
export function isWhitespace(ch) { return /^\p{White_Space}$/u.test(ch); }
export function isAlphabetic(ch) { return /^\p{Alphabetic}$/u.test(ch); }
export function isNumeric(ch) { return /^\p{N}$/u.test(ch); }
export function isAlphanumeric(ch) { return isAlphabetic(ch) || isNumeric(ch); }

/// Orders two strings by code point, as Rust does (JavaScript's `<`
/// compares UTF-16 units, which differs for characters past U+FFFF).
export function compareStrings(a, b) {
  const left = [...a], right = [...b];
  for (let i = 0; i < Math.min(left.length, right.length); i++) {
    const difference = left[i].codePointAt(0) - right[i].codePointAt(0);
    if (difference !== 0) return difference < 0 ? -1 : 1;
  }
  return left.length === right.length ? 0 : left.length < right.length ? -1 : 1;
}

/// `a.cmp(b)` for numbers, strings, booleans, and arrays of them.
export function cmp(a, b) {
  if (typeof a === "string") return compareStrings(a, b);
  if (Array.isArray(a)) {
    for (let i = 0; i < Math.min(a.length, b.length); i++) {
      const order = cmp(a[i], b[i]);
      if (order !== 0) return order;
    }
    return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
  }
  if (a === null || b === null) return a === b ? 0 : a === null ? -1 : 1;
  return a < b ? -1 : a > b ? 1 : 0;
}

export function parseInt_(text, kind) {
  if (text === "") return { Err: { parse: "cannot parse integer from empty string" } };
  const signed = SIGNED[kind];
  if (!(signed ? /^[+-]?\d+$/ : /^\+?\d+$/).test(text)) {
    if (!signed && /^-\d+$/.test(text)) return { Err: { parse: "invalid digit found in string" } };
    return { Err: { parse: /^[+-]$/.test(text) ? "invalid digit found in string" : "invalid digit found in string" } };
  }
  const value = BigInt(text);
  // Rust's range of the type, not the browser's (`RANGES` stops 64-bit kinds at 2^53 - 1).
  const bits = BigInt(BITS[kind]);
  const high = signed ? (1n << (bits - 1n)) - 1n : (1n << bits) - 1n;
  const low = signed ? -(1n << (bits - 1n)) : 0n;
  if (value > high) return { Err: { parse: "number too large to fit in target type" } };
  if (value < low) return { Err: { parse: "number too small to fit in target type" } };
  // A 64-bit value the browser cannot hold exactly (L7-F12).
  if (value > BigInt(MAX_SAFE) || value < -BigInt(MAX_SAFE)) panic("attempt to parse with overflow");
  return { Ok: Number(value) };
}

export function parseFloat_(text, kind) {
  if (text === "") return { Err: { parse: "cannot parse float from empty string" } };
  const match = /^[+-]?(?:(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?|inf|infinity|nan)$/i.test(text);
  if (!match) return { Err: { parse: "invalid float literal" } };
  const lower = text.toLowerCase().replace(/^\+/, "");
  let value;
  if (/^-?(inf|infinity)$/.test(lower)) value = lower.startsWith("-") ? -Infinity : Infinity;
  else if (/^-?nan$/.test(lower)) value = NaN;
  else value = Number(text);
  return { Ok: kind === "f32" ? Math.fround(value) : value };
}

export function parseBool(text) {
  if (text === "true") return { Ok: true };
  if (text === "false") return { Ok: false };
  return { Err: { parse: "provided string was not `true` or `false`" } };
}

/// The text of an error value (`to_string()` of a parse or server error).
export function errorText(error) {
  if (error && typeof error === "object") {
    if ("parse" in error) return error.parse;
    if ("Transport" in error) return `the call did not complete: ${error.Transport}`;
    if ("Server" in error) return `${error.Server.status}: ${error.Server.message}`;
    if ("Decode" in error) return `unexpected answer: ${error.Decode}`;
  }
  return display(error, "any");
}

// ------------------------------------------------ values and data ----

export function clone(value) {
  if (value === null || typeof value !== "object") return value;
  if (typeof structuredClone === "function") return structuredClone(value);
  return JSON.parse(JSON.stringify(value));
}

export function eq(a, b) {
  if (a === b) return true;
  if (typeof a === "number" && typeof b === "number") return a === b;
  if (a === null || b === null || typeof a !== "object" || typeof b !== "object") return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  if (Array.isArray(a)) return a.length === b.length && a.every((item, i) => eq(item, b[i]));
  const keys = Object.keys(a);
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((key) => Object.prototype.hasOwnProperty.call(b, key) && eq(a[key], b[key]));
}

/// `v[i]`, with Rust's bounds check.
export function at(array, index) {
  if (index < 0 || index >= array.length) {
    panic(`index out of bounds: the len is ${array.length} but the index is ${index}`);
  }
  return array[index];
}

export function unwrap(option, what) {
  if (option === null || option === undefined) panic(what ?? "called `Option::unwrap()` on a `None` value");
  return option;
}

/// `result.unwrap()`, and `result.expect(what)`: the panic shows the
/// error as `{:?}` writes it, `debug` (L7-F12).
export function unwrapOk(result, what, debug = debugError) {
  if (!("Ok" in result)) {
    const shown = debug(result.Err);
    panic(what === undefined || what === null ? `called \`Result::unwrap()\` on an \`Err\` value: ${shown}` : `${what}: ${shown}`);
  }
  return result.Ok;
}

const PARSE_ERRORS = {
  "cannot parse integer from empty string": "ParseIntError { kind: Empty }",
  "invalid digit found in string": "ParseIntError { kind: InvalidDigit }",
  "number too large to fit in target type": "ParseIntError { kind: PosOverflow }",
  "number too small to fit in target type": "ParseIntError { kind: NegOverflow }",
  "cannot parse float from empty string": "ParseFloatError { kind: Empty }",
  "invalid float literal": "ParseFloatError { kind: Invalid }",
  "provided string was not `true` or `false`": "ParseBoolError",
  "out of range integral type conversion attempted": "TryFromIntError(())",
};

/// A parse or conversion error as `{:?}` writes it; another error as its
/// text.
export function debugError(error) {
  if (error && typeof error === "object" && "parse" in error) return PARSE_ERRORS[error.parse] ?? error.parse;
  return errorText(error);
}

/// `a.abs_diff(b)`: beyond ±(2^53 − 1) an overflow, as in `rt` (L7-F12).
export function absDiff(a, b, kind) {
  const difference = Math.abs(a - b);
  if (difference > MAX_SAFE) panic("attempt to subtract with overflow");
  return castInt(difference, kind, "int");
}

/// `Iterator::sum`: integers checked; floats start from -0.0, so an empty
/// sum is -0.0 as in Rust (L7-F22), and an `f32` sum rounds to `f32` at
/// every step, as Rust adds `f32`s (L7-F12). `kind` is an integer kind,
/// or `"f32"`/`"f64"`.
export function sum(values, kind) {
  const float = kind === "f32" || kind === "f64";
  let total = float ? -0 : 0;
  for (const value of values) {
    total = !float ? add(total, value, kind) : kind === "f32" ? Math.fround(total + value) : total + value;
  }
  return total;
}

export function vecRemove(array, index) {
  if (index >= array.length) panic(`removal index (is ${index}) should be < len (is ${array.length})`);
  return array.splice(index, 1)[0];
}

export function vecInsert(array, index, value) {
  if (index > array.length) panic(`insertion index (is ${index}) should be <= len (is ${array.length})`);
  array.splice(index, 0, value);
}

export function retain(array, keep) {
  let write = 0;
  for (let read = 0; read < array.length; read++) {
    if (keep(array[read])) array[write++] = array[read];
  }
  array.length = write;
}

export function sortBy(array, compare) {
  array.sort(compare);
}

export function minMax(values, pick) {
  let found = false, best = null;
  for (const value of values) {
    if (!found || (pick > 0 ? cmp(value, best) >= 0 : cmp(value, best) < 0)) { found = true; best = value; }
  }
  return best;
}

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
  constructor(next, back = null, size = null) {
    this.next = next;
    this.back = back ?? (() => panic("this iterator cannot be read from the back"));
    this.size = size ?? (() => panic("this iterator has no exact length"));
  }
  [Symbol.iterator]() {
    return { next: () => { const x = this.next(); return x === END ? { done: true, value: undefined } : { done: false, value: x }; } };
  }
  map(f) { return new It(() => { const x = this.next(); return x === END ? END : f(x); }, () => { const x = this.back(); return x === END ? END : f(x); }, () => this.size()); }
  filter(f) {
    const pull = (step) => () => { for (;;) { const x = step(); if (x === END || f(x)) return x; } };
    return new It(pull(() => this.next()), pull(() => this.back()));
  }
  filterMap(f) {
    const pull = (step) => () => { for (;;) { const x = step(); if (x === END) return END; const y = f(x); if (y !== null) return y; } };
    return new It(pull(() => this.next()), pull(() => this.back()));
  }
  /// `flat_map`/`flatten`; `option`: the items are `Option`s (`null` is
  /// none), not iterables.
  flatMap(f, option) {
    const inner = (x) => { const y = f(x); return option ? it(y === null ? [] : [y]) : it(y); };
    let front = null, rear = null;
    const next = () => {
      for (;;) {
        if (front) { const x = front.next(); if (x !== END) return x; front = null; }
        const outer = this.next();
        if (outer === END) { if (!rear) return END; const x = rear.next(); if (x === END) rear = null; return x; }
        front = inner(outer);
      }
    };
    const back = () => {
      for (;;) {
        if (rear) { const x = rear.back(); if (x !== END) return x; rear = null; }
        const outer = this.back();
        if (outer === END) { if (!front) return END; const x = front.back(); if (x === END) front = null; return x; }
        rear = inner(outer);
      }
    };
    return new It(next, back);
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
  skip(n) {
    const skipFront = () => { for (; n > 0; n--) if (this.next() === END) { n = 0; return; } };
    const size = () => Math.max(0, this.size() - n);
    return new It(() => { skipFront(); return this.next(); }, () => (size() > 0 ? this.back() : END), size);
  }
  take(n) {
    return new It(
      () => { if (n === 0) return END; n--; return this.next(); },
      () => {
        if (n === 0) return END;
        const extra = Math.max(0, this.size() - n);
        n--;
        for (let i = 0; i < extra; i++) if (this.back() === END) return END;
        return this.back();
      },
      () => Math.min(n, this.size()),
    );
  }
  stepBy(step) {
    if (step === 0) panic("assertion failed: step != 0");
    let first = true;
    const nth = (pull, k) => { for (let i = 0; i < k; i++) if (pull() === END) return END; return pull(); };
    const size = () => {
      const n = this.size();
      return first ? (n === 0 ? 0 : 1 + Math.floor((n - 1) / step)) : Math.floor(n / step);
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
  chain(other) {
    let a = this, b = it(other);
    return new It(
      () => { if (a) { const x = a.next(); if (x !== END) return x; a = null; } return b.next(); },
      () => { const x = b.back(); if (x !== END) return x; return a ? a.back() : END; },
      () => (a ? a.size() : 0) + b.size(),
    );
  }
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
      () => Math.min(this.size(), b.size()),
    );
  }
  cloned() { return this.map(clone); }
  count() { let n = 0; while (this.next() !== END) n++; return n; }
  last() { let last = null; for (let x = this.next(); x !== END; x = this.next()) last = x; return last; }
  nth(n) { for (let i = 0; i < n; i++) if (this.next() === END) return null; const x = this.next(); return x === END ? null : x; }
  any(f) { for (let x = this.next(); x !== END; x = this.next()) if (f(x)) return true; return false; }
  all(f) { for (let x = this.next(); x !== END; x = this.next()) if (!f(x)) return false; return true; }
  find(f) { for (let x = this.next(); x !== END; x = this.next()) if (f(x)) return x; return null; }
  position(f) { let i = 0; for (let x = this.next(); x !== END; x = this.next(), i++) if (f(x)) return i; return null; }
  fold(initial, f) { let acc = initial; for (let x = this.next(); x !== END; x = this.next()) acc = f(acc, x); return acc; }
  forEach(f) { for (let x = this.next(); x !== END; x = this.next()) f(x); }
  collect() { const out = []; for (let x = this.next(); x !== END; x = this.next()) out.push(x); return out; }
}

/// An iterator over an array (read live, as a borrowed slice is), or
/// `values` itself when it is one.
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
export function itMut(array) {
  return it(array.map((_, index) => cellAt(array, index)));
}

/// A cell over `array[index]`.
export function cellAt(array, index) {
  return { get $v() { return array[index]; }, set $v(value) { array[index] = value; } };
}

/// `start..end` and `start..=end`, counted as they are pulled.
export function range(start, end, inclusive = false) {
  let front = start, rear = inclusive ? end + 1 : end;
  return new It(
    () => (front < rear ? front++ : END),
    () => (front < rear ? --rear : END),
    () => Math.max(0, rear - front),
  );
}

// ------------------------------------------ generated-code helpers ----

/// A variant's name: a unit variant is a string, one with data an object
/// with one key.
export function tag(value) {
  if (typeof value === "string") return value;
  if (value && typeof value === "object") return Object.keys(value)[0];
  return null;
}

export function idx(array, index) {
  if (index < 0 || index >= array.length) panic(`index out of bounds: the len is ${array.length} but the index is ${index}`);
  return index;
}

export function w(object, field, value) { object[field] = value; return object; }
export function push(object, field, value) { object[field] = [...(object[field] || []), value]; return object; }
export function or(option, fallback) { return option === null || option === undefined ? fallback : option; }
export function orElse(option, make) { return option === null || option === undefined ? make() : option; }

export function round(value) { return value < 0 ? -Math.round(-value) : Math.round(value); }
export function signum(value) { return Number.isNaN(value) ? NaN : value > 0 || Object.is(value, 0) ? 1 : -1; }
export function fract(value) { return value - Math.trunc(value); }
// `f64::min`/`max`: for 0.0 and -0.0 Rust leaves either answer open; this
// is what it gives on x86-64 (`minsd`/`maxsd`: the second operand when equal).
export function fmin(a, b) { return Number.isNaN(a) ? b : Number.isNaN(b) ? a : a < b ? a : b; }
export function fmax(a, b) { return Number.isNaN(a) ? b : Number.isNaN(b) ? a : a > b ? a : b; }

/// `base.pow(exponent)`, exact (BigInt), never looping per unit of the
/// exponent; beyond the type's range, Rust's overflow.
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
export function clamp(value, min, max, float) {
  if (float) {
    if (!(min <= max)) panic(`min > max, or either was NaN. min = ${debugFloat(min)}, max = ${debugFloat(max)}`);
    return value < min ? min : value > max ? max : value;
  }
  if (min > max) panic(`min > max. min = ${min}, max = ${max}`);
  return Math.min(max, Math.max(min, value));
}

/// A float as `{:?}` writes it: like `Display`, with `.0` on whole
/// numbers, and in exponent form below 1e-4 and from 1e16.
export function debugFloat(value, kind = "f64") {
  if (!Number.isFinite(value) || value === 0) {
    const text = float(value, kind);
    return value === 0 ? text + ".0" : text;
  }
  const magnitude = Math.abs(value);
  if (magnitude < 1e-4 || magnitude >= 1e16) {
    // `float`'s own digits, moved into exponent form without rounding again.
    const [, sign, whole, fraction] = /^(-?)(\d+)\.?(\d*)$/.exec(float(value, kind));
    const exponent = whole === "0" ? -1 - fraction.search(/[1-9]/) : whole.length - 1;
    const digits = (whole + fraction).replace(/^0+|0+$/g, "");
    return `${sign}${digits[0]}${digits.length > 1 ? "." + digits.slice(1) : ""}e${exponent}`;
  }
  const text = float(value, kind);
  return text.includes(".") ? text : text + ".0";
}

const OPERATIONS = { add, sub, mul, div, rem };

/// `a.checked_op(b)`: the result, or `null` where Rust's is `None`.
// `a op b` exactly, the type's full bounds, and the word Rust's overflow
// message uses for the operation.
const WORDS = { add: "add", sub: "subtract", mul: "multiply" };
function exact(operation, a, b) {
  const [x, y] = [BigInt(a), BigInt(b)];
  return operation === "add" ? x + y : operation === "sub" ? x - y : x * y;
}
function bounds(kind) {
  return FULL[kind] ?? RANGES[kind].map(BigInt);
}

/// `a.checked_op(b)`: `null` where Rust's is `None` (beyond the type), and,
/// as `rt::Checked` makes it in Rust, an overflow where the result fits the
/// type but not ±(2^53 − 1).
export function checked(operation, a, b, kind) {
  if (operation in WORDS) {
    const result = exact(operation, a, b);
    const [min, max] = bounds(kind);
    if (result < min || result > max) return null;
    if (result > BigInt(MAX_SAFE) || result < -BigInt(MAX_SAFE)) panic(`attempt to ${WORDS[operation]} with overflow`);
    return Number(result) + 0;
  }
  try { return OPERATIONS[operation](a, b, kind); } catch (error) { if (error instanceof Panic) return null; throw error; }
}

/// `a.saturating_op(b)`: clamped to the type's bounds, then, as in Rust's
/// `rt::Checked`, an overflow beyond ±(2^53 − 1).
export function saturating(operation, a, b, kind) {
  const [min, max] = bounds(kind);
  let result = exact(operation, a, b);
  result = result < min ? min : result > max ? max : result;
  if (result > BigInt(MAX_SAFE) || result < -BigInt(MAX_SAFE)) panic(`attempt to ${WORDS[operation]} with overflow`);
  return Number(result) + 0;
}

export function remEuclid(a, b, kind) {
  const r = rem(a, b, kind);
  return r < 0 ? add(r, Math.abs(b), kind) : r;
}

/// `Iterator::step_by`: every `step`th item from the first; a zero step is
/// Rust's assertion.
export function isPowerOfTwo(value) {
  return value > 0 && (BigInt(value) & (BigInt(value) - 1n)) === 0n;
}

export function tryFrom(value, kind) {
  const range = RANGES[kind];
  return value >= range[0] && value <= range[1] ? { Ok: value } : { Err: { parse: "out of range integral type conversion attempted" } };
}

export function charFromU32(code) {
  return code > 0x10ffff || (code >= 0xd800 && code <= 0xdfff) ? null : String.fromCodePoint(code);
}

export function asciiUpper(text) { return text.replace(/[a-z]/g, (c) => c.toUpperCase()); }
export function asciiLower(text) { return text.replace(/[A-Z]/g, (c) => c.toLowerCase()); }

export function toDigit(ch, radix) {
  if (radix < 2 || radix > 36) panic("to_digit: radix is too high (maximum 36)");
  const value = /^[0-9a-zA-Z]$/.test(ch) ? parseInt(ch, 36) : NaN;
  return Number.isNaN(value) || value >= radix ? null : value;
}

/// `max_by_key` (the last greatest) and `min_by_key` (the first least).
export function byKey(values, key, direction) {
  let found = false, best = null, bestKey = null;
  for (const item of values) {
    const itemKey = key(item);
    if (!found || (direction > 0 ? cmp(itemKey, bestKey) >= 0 : cmp(itemKey, bestKey) < 0)) { found = true; best = item; bestKey = itemKey; }
  }
  return best;
}

export function product(values, kind) {
  const float = kind === "f32" || kind === "f64";
  let total = 1;
  for (const value of values) {
    total = !float ? mul(total, value, kind) : kind === "f32" ? Math.fround(total * value) : total * value;
  }
  return total;
}

export function dedup(array) {
  let write = 0;
  for (let read = 0; read < array.length; read++) {
    if (write === 0 || !eq(array[read], array[write - 1])) array[write++] = array[read];
  }
  array.length = write;
}

export function swap(array, i, j) {
  idx(array, i); idx(array, j);
  [array[i], array[j]] = [array[j], array[i]];
}

export function swapRemove(array, index) {
  if (index >= array.length) panic(`swap_remove index (is ${index}) should be < len (is ${array.length})`);
  const value = array[index];
  array[index] = array[array.length - 1];
  array.length -= 1;
  return value;
}

export function insets(top, end, bottom, start) { return { top, end, bottom, start }; }

export function constrain(constraints, field, value) {
  const next = { ...constraints };
  value = Math.max(0, value);
  if (field === "min_width" || field === "min_height") {
    next[field] = value;
    const max = field === "min_width" ? "max_width" : "max_height";
    if (next[max] !== null && next[max] < value) next[max] = value;
  } else {
    const min = field === "max_width" ? "min_width" : "min_height";
    next[field] = value > next[min] ? value : next[min];
  }
  return next;
}

export function span(placement, rows, columns) {
  return { ...placement, row_span: Math.max(1, rows), column_span: Math.max(1, columns) };
}

export function a11yOf(role) {
  if (role && typeof role === "object") { const info = a11y("Heading"); info.level = role.Heading; return info; }
  return a11y(role);
}

export function a11yRange(info, min, max, current) {
  const low = Math.min(min, max), high = Math.max(max, min);
  info.value = { range: [Math.fround(min), Math.fround(max), Math.fround(Math.min(Math.max(current, low), high)), 1] };
  return info;
}

export function visual() { return { fg: null, bg: null, border: null, radius: null, font: null, padding: null, shadow: null }; }

export function date(year, month, day) {
  const leap = (year % 4 === 0 && year % 100 !== 0) || year % 400 === 0;
  const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][month - 1];
  return days !== undefined && day >= 1 && day <= days ? { year, month, day } : null;
}

export function dateText(value) {
  const year = value.year < 0 ? "-" + String(-value.year).padStart(4, "0") : String(value.year).padStart(4, "0");
  return `${year}-${String(value.month).padStart(2, "0")}-${String(value.day).padStart(2, "0")}`;
}

// ------------------------------------------- CSS (mirror of css.rs) ----

function roundHalfAway(value) { return value < 0 ? -Math.round(-value) : Math.round(value); }

/// A number with at most three decimals and no trailing zeros.
export function fixed3(value) {
  const milli = roundHalfAway(value * 1000);
  const sign = milli < 0 ? "-" : "";
  const magnitude = Math.abs(milli);
  const whole = Math.floor(magnitude / 1000);
  const fraction = magnitude % 1000;
  if (fraction === 0) return sign + whole;
  return sign + whole + "." + String(fraction).padStart(3, "0").replace(/0+$/, "");
}

export function hex(r, g, b, a = 255) {
  const two = (value) => value.toString(16).padStart(2, "0");
  return "#" + two(r) + two(g) + two(b) + (a === 255 ? "" : two(a));
}

const ALIGN = { Start: "flex-start", Center: "center", End: "flex-end", Stretch: "stretch" };
const OVERFLOW = { Visible: "visible", Clip: "hidden", Scroll: "auto" };

function insetCss(property, value) {
  if (!value || (value.top === 0 && value.end === 0 && value.bottom === 0 && value.start === 0)) return "";
  return `${property}-block:${value.top}px ${value.bottom}px;${property}-inline:${value.start}px ${value.end}px;`;
}

function mode(value) {
  if (value === "Auto" || value === "Fill") return value;
  return { Fixed: value.Fixed };
}

// A fixed size in CSS pixels, saturating at i32::MAX as `SizeMode::px`
// does, so a size past it reads as css.rs writes it.
function px(fixed) {
  return Math.min(fixed, 2147483647);
}

function mainAxis(property, size) {
  if (size === "Auto") return "flex:0 0 auto;";
  if (size === "Fill") return "flex:1 0 auto;";
  return `flex:0 0 auto;${property}:${px(size.Fixed)}px;`;
}

function crossAxis(property, size, alignment) {
  if ((alignment === "Stretch" && size === "Auto") || size === "Fill") return "align-self:stretch;";
  if (size === "Auto") return `align-self:${ALIGN[alignment]};`;
  const effective = alignment === "Stretch" ? "Start" : alignment;
  return `${property}:${px(size.Fixed)}px;max-${property}:100%;align-self:${ALIGN[effective]};`;
}

/// `css::layout_css`: `flow` is `{t: "column"|"row", a}`, `{t: "grid"}`, or
/// `{t: "root"}`; `container` is `{t: "none"}`, `{t: "linear", ...}`, or
/// `{t: "grid", grid}`.
export function layoutCss(layout, flow, container) {
  let out = "";
  const width = mode(layout.width), height = mode(layout.height);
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
      out += `grid-area:${placement.row + 1} / ${placement.column + 1} / span ${Math.max(1, placement.row_span)} / span ${Math.max(1, placement.column_span)};`;
    }
  } else {
    out += height.Fixed !== undefined ? `flex:0 0 auto;height:${px(height.Fixed)}px;` : "flex:1 0 auto;";
    out += width.Fixed !== undefined ? `width:${px(width.Fixed)}px;align-self:flex-start;` : "align-self:stretch;";
  }
  out += insetCss("margin", layout.margin);
  const constraints = layout.constraints || {};
  if (constraints.min_width > 0) out += `min-width:${constraints.min_width}px;`;
  if (constraints.max_width !== null && constraints.max_width !== undefined) out += `max-width:${constraints.max_width}px;`;
  if (constraints.min_height > 0) out += `min-height:${constraints.min_height}px;`;
  if (constraints.max_height !== null && constraints.max_height !== undefined) out += `max-height:${constraints.max_height}px;`;
  if (container.t === "linear") {
    const style = container.style;
    out += insetCss("padding", style.padding);
    out += `gap:${Math.max(0, style.gap)}px;align-items:${ALIGN[style.align_items]};overflow:${OVERFLOW[style.overflow]};`;
  } else if (container.t === "grid") {
    const grid = container.grid;
    const tracks = (list) => list.map((track) => (track === "Auto" ? "auto" : track.Fixed !== undefined ? `${Math.max(0, track.Fixed)}px` : `${track.Fraction}fr`)).join(" ");
    if (grid.columns.length) out += `grid-template-columns:${tracks(grid.columns)};`;
    if (grid.rows.length) out += `grid-template-rows:${tracks(grid.rows)};`;
    out += insetCss("padding", grid.padding);
    out += `gap:${Math.max(0, grid.gap)}px;`;
  }
  return out;
}

function visualDeclarations(style) {
  if (!style) return "";
  let out = "";
  if (style.fg) out += `color:${style.fg};`;
  if (style.bg) out += `background-color:${style.bg};`;
  if (style.border) out += `border:1px solid ${style.border};`;
  if (style.radius !== null && style.radius !== undefined) out += `border-radius:${style.radius}px;`;
  if (style.font) out += `font-family:${style.font.family};font-size:${style.font.size}px;font-weight:${style.font.weight};`;
  if (style.padding) out += insetCss("padding", style.padding);
  if (style.shadow) out += `box-shadow:${style.shadow};`;
  return out;
}

const CURSORS = {
  Default: "default", Pointer: "pointer", Text: "text", Crosshair: "crosshair", Move: "move", NotAllowed: "not-allowed",
  ResizeVertical: "ns-resize", ResizeHorizontal: "ew-resize", Wait: "wait", Progress: "progress", Help: "help",
};

const STATE_SELECTORS = [["hover", ":hover"], ["focus", ":focus"], ["active", ":active"], ["disabled", ":is(:disabled,[aria-disabled=true])"]];

/// `css::visual_rules`.
export function visualRules(style, states, opacity, cursor) {
  let normal = visualDeclarations(style);
  if (Math.abs(Math.fround(opacity) - 1) > 1.1920929e-7) normal += `opacity:${fixed3(opacity)};`;
  if (cursor) normal += `cursor:${CURSORS[cursor]};`;
  let rules = normal ? `&{${normal}}` : "";
  for (const [state, selector] of STATE_SELECTORS) {
    const declarations = visualDeclarations(states && states[state]);
    if (declarations) rules += `&${selector}{${declarations}}`;
  }
  return rules || null;
}

function implies(condition, other) {
  const same = (a, b) => b === null || b === undefined || a === b;
  if (!same(condition.state, other.state) || !same(condition.scheme, other.scheme) || !same(condition.dir, other.dir)
    || !same(condition.motion, other.motion) || !same(condition.pointer, other.pointer)) return false;
  if (other.min === null || other.min === undefined) return true;
  return condition.min !== null && condition.min !== undefined && condition.min >= other.min;
}

function conditionKey(condition) {
  return JSON.stringify([condition.state ?? null, condition.scheme ?? null, condition.min ?? null, condition.dir ?? null, condition.motion ?? null, condition.pointer ?? null]);
}

const CONDITION_PARTS = ["state", "scheme", "min", "dir", "motion", "pointer"];
const STATE_SELECTOR = { hover: ":hover", focus: ":focus", "focus-visible": ":focus-visible", active: ":active", disabled: ":is(:disabled,[aria-disabled=true])" };

/// `web::condition_css`: the media query and the selector suffix.
function conditionCss(condition) {
  const media = [];
  if (condition.scheme) media.push(`(prefers-color-scheme: ${condition.scheme})`);
  if (condition.min !== null && condition.min !== undefined) media.push(`(min-width: ${condition.min}px)`);
  if (condition.motion === true) media.push("(prefers-reduced-motion: reduce)");
  else if (condition.motion === false) media.push("(prefers-reduced-motion: no-preference)");
  if (condition.pointer) media.push(`(pointer: ${condition.pointer})`);
  let sel = condition.dir ? `:where(:dir(${condition.dir}))` : "";
  if (condition.state) sel += STATE_SELECTOR[condition.state];
  return { media, sel };
}

/// `Condition::and`: both at once, or null when they contradict.
function conjoin(a, b) {
  const out = {};
  for (const part of CONDITION_PARTS) {
    const x = a[part] ?? null, y = b[part] ?? null;
    if (part === "min") out.min = x === null ? y : y === null ? x : Math.max(x, y);
    else if (x !== null && y !== null && x !== y) return null;
    else out[part] = x ?? y;
  }
  return out;
}

/// `web::conjunctions`.
function conjunctions(conditions) {
  const out = [];
  const has = (condition) => out.some((other) => conditionKey(other) === conditionKey(condition));
  for (const condition of conditions) if (!has(condition)) out.push(condition);
  for (let index = 0; index < out.length; index++) {
    for (let other = 0; other < index; other++) {
      const both = conjoin(out[index], out[other]);
      if (both && !has(both)) out.push(both);
    }
  }
  const parts = (condition) => CONDITION_PARTS.filter((part) => condition[part] !== null && condition[part] !== undefined).length;
  return out
    .map((condition, index) => ({ condition, index }))
    .sort((a, b) => parts(a.condition) - parts(b.condition) || (a.condition.min ?? 0) - (b.condition.min ?? 0) || a.index - b.index)
    .map(({ condition }) => condition);
}

function wrap(media, selector, body) {
  return media.length === 0 ? `&${selector}{${body}}` : `@media ${media.join(" and ")}{&${selector}{${body}}}`;
}

function sizeValueOf(size) {
  if (size === "Auto") return { t: "auto" };
  if (size === "Fill") return { t: "fill" };
  return { t: "len", css: `${px(size.Fixed)}px` };
}

function contextualBody(flow, width, height, alignSelf) {
  let out = "";
  const main = (property, value) => {
    if (value.t === "len") out += `flex:0 0 auto;${property}:${value.css};`;
    else if (value.t === "auto") out += `flex:0 0 auto;${property}:auto;`;
    else out += `flex:1 0 auto;${property}:auto;`;
  };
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
    for (const [property, value] of [["width", width], ["height", height]]) {
      out += value.t === "len" ? `${property}:${value.css};` : `${property}:auto;`;
    }
  }
  return out;
}

const SELF_KEYWORDS = { start: "Start", center: "Center", end: "End", stretch: "Stretch" };

/// `css::node_rules`, from set descriptors.
export function nodeRules(layout, flow, sets, display) {
  const contextual = [];
  for (const set of sets) for (const entry of set.ctx) contextual.push(entry);
  if (contextual.length === 0) return null;
  let rules = "";
  for (const condition of conjunctions(contextual.map((entry) => entry.c))) {
    let width = sizeValueOf(mode(layout.width));
    let height = sizeValueOf(mode(layout.height));
    let alignSelf = layout.align_self ?? null;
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

const LAYERS = ["l", "v", "d", "n"];

/// The rules one render needs (`css::StyleSheet`).
export class Sheet {
  constructor() { this.rules = new Map(LAYERS.map((layer) => [layer, new Map()])); }
  add(layer, text) {
    const name = className(layer, text);
    const rules = this.rules.get(layer);
    if (!rules.has(name)) rules.set(name, `@layer rn-${layer}{${text.split("&").join("." + name)}}`);
    return name;
  }
  addNamed(layer, name, text) {
    const rules = this.rules.get(layer);
    if (!rules.has(name)) rules.set(name, `@layer rn-${layer}{${text.split("&").join("." + name)}}`);
    return name;
  }
  layout(css) { return css ? this.add("l", `&{${css}}`) : null; }
  entries() {
    const out = [];
    for (const layer of LAYERS) for (const [name, rule] of [...this.rules.get(layer)].sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0))) out.push([name, rule]);
    return out;
  }
}

// ------------------------------------------ realizer (mirror of dom.rs) ----

function el(tag) { return { t: tag, a: [], c: [] }; }

// ------------------------------------- output contexts (mirror of html.rs) ----

const URL_SCHEMES = ["http", "https", "mailto", "tel"];

/// `text` if it is an address a page may link, post, or navigate to —
/// `html::SafeUrl`'s check: `http`, `https`, `mailto`, `tel`, or relative,
/// with no control character and no space at either end. Otherwise null.
export function safeUrl(text) {
  if (typeof text !== "string" || /[\u0000-\u001f\u007f-\u009f]/.test(text) || text.startsWith(" ") || text.endsWith(" ")) return null;
  const at = text.search(/[:/?#]/);
  if (at < 0 || text[at] !== ":") return text;
  return URL_SCHEMES.includes(text.slice(0, at).toLowerCase()) ? text : null;
}

const ADDRESS_ATTRIBUTES = new Set(["href", "src", "action", "formaction", "xlink:href", "poster", "cite", "background", "ping", "manifest", "data", "codebase"]);

/// What attribute `name` of a `tag` element may be set to, or null to
/// leave it out — `html::attribute`.
const REFUSED_TAGS = new Set(["script", "style", "base", "meta", "link", "iframe", "frame", "frameset", "object", "embed", "applet", "portal", "noscript", "template", "animate", "set", "animatemotion", "animatetransform", "discard"]);

/// The tag an element is created as — `html::tag_of`: `span` for a tag
/// that is not a plain name or that runs, loads, or animates by itself.
export function tagOf(tag) {
  // No prefix: `createElementNS(SVG, "svg:script")` makes a real script.
  return /^[A-Za-z][A-Za-z0-9_.-]*$/.test(tag) && !REFUSED_TAGS.has(tag.toLowerCase()) ? tag : "span";
}

function attrValue(tag, name, value) {
  const lower = name.toLowerCase();
  if (!/^[A-Za-z][A-Za-z0-9_:.-]*$/.test(name) || lower.startsWith("on") || lower === "srcdoc") return null;
  if (!ADDRESS_ATTRIBUTES.has(lower)) return value;
  const image = (tag === "img" || tag === "image") && (lower === "src" || lower === "href");
  if (safeUrl(value) !== null || (image && value.startsWith("data:image/"))) return value;
  return lower === "href" ? "#" : null;
}
function setAttr(element, name, value) {
  const existing = element.a.find((pair) => pair[0] === name);
  if (existing) existing[1] = value; else element.a.push([name, value]);
}
function getAttr(element, name) {
  const pair = element.a.find((entry) => entry[0] === name);
  return pair ? pair[1] : null;
}

const NATIVE_FOCUSABLE = new Set(["button", "input", "select", "textarea", "a"]);
const FORM_CONTROLS = new Set(["button", "input", "select", "textarea"]);

function nativeRole(tag, type, sized) {
  switch (tag) {
    case "span": case "label": return "Label";
    case "button": return "Button";
    case "input":
      return { checkbox: "CheckBox", radio: "RadioButton", range: "Slider", number: "SpinButton" }[type] ?? "TextInput";
    case "textarea": return "TextInput";
    case "progress": return "ProgressBar";
    case "select": return sized ? "List" : "ComboBox";
    case "hr": return "Separator";
    case "a": return "Link";
    case "img": return "Image";
    case "ul": return "List";
    case "li": return "ListItem";
    case "dialog": return "Dialog";
    case "h1": case "h2": case "h3": case "h4": case "h5": case "h6": return "Heading" + tag[1];
    default: return "None";
  }
}

const ARIA_ROLES = {
  Button: "button", TextInput: "textbox", Group: "group", CheckBox: "checkbox", RadioButton: "radio", Slider: "slider",
  ProgressBar: "progressbar", List: "list", ListItem: "listitem", TabList: "tablist", Tab: "tab", TabPanel: "tabpanel",
  Heading: "heading", Image: "img", Canvas: "img", Link: "link", Dialog: "dialog", Toolbar: "toolbar", Menu: "menu",
  MenuItem: "menuitem", Tree: "tree", TreeItem: "treeitem", Table: "table", Cell: "cell", Status: "status",
  ComboBox: "combobox", SpinButton: "spinbutton", Separator: "separator", Alert: "alert",
};

/// A node's gesture policy as the page states it (`data-gestures`), when it
/// takes pointer input or gestures itself — the browser's side of the
/// arbitration table (`rustnative_core::input::arbitration`).
function gesturePolicy(input) {
  if (!input || !(input.pointer || input.gestures)) return null;
  return { Exclusive: "exclusive", DeferToHost: "defer", Simultaneous: "simultaneous" }[input.policy] ?? "exclusive";
}

function roleKey(a11y) { return a11y.role === "Heading" ? "Heading" + a11y.level : a11y.role; }

/// Converts runtime nodes to elements (`dom::Realizer`).
export class Realizer {
  constructor(sheet, scope, root) {
    this.sheet = sheet;
    this.scope = scope;
    this.keys = new Set();
    // Whether the node being realized is disabled, itself or by a container it is in.
    this.disabled = false;
    const collect = (node) => { this.keys.add(node.k); for (const child of node.children || []) collect(child); };
    collect(root);
  }
  elementId(key) { return this.scope + key; }
  related(key) { return this.keys.has(key) ? this.scope + key : null; }
  root(node) { return this.element(node, { t: "root" }); }

  element(node, flow) {
    const above = this.disabled;
    this.disabled = above || node.disabled;
    const element = this.placed(node, flow);
    this.disabled = above;
    return element;
  }

  placed(node, flow) {
    switch (node.kind) {
      case "label": {
        const level = node.a11y.role === "Heading" && node.a11y.level >= 1 && node.a11y.level <= 6 ? node.a11y.level : 0;
        const element = el(level ? "h" + level : "span");
        element.c.push(node.text);
        return this.decorate(element, node, flow, "rn-label", { t: "none" }, level ? "Heading" + level : "Label", node.text);
      }
      case "button": {
        const element = el("button");
        setAttr(element, "type", "button");
        element.c.push(node.text);
        return this.decorate(element, node, flow, "rn-button", { t: "none" }, "Button", node.text);
      }
      case "input": {
        const element = el("input");
        setAttr(element, "type", node.masked ? "password" : "text");
        setAttr(element, "name", node.k);
        setAttr(element, "value", node.value);
        return this.decorate(element, node, flow, "rn-input", { t: "none" }, "TextInput", null);
      }
      case "tabs": {
        const id = this.elementId(node.k);
        const element = el("div");
        setAttr(element, "role", "tablist");
        node.labels.forEach((label, index) => {
          const tab = el("button");
          setAttr(tab, "type", "button");
          setAttr(tab, "role", "tab");
          setAttr(tab, "id", `${id}.${index}`);
          setAttr(tab, "aria-selected", index === node.selected ? "true" : "false");
          setAttr(tab, "tabindex", index === node.selected ? "0" : "-1");
          setAttr(tab, "data-i", String(index));
          tab.c.push(label);
          element.c.push(tab);
        });
        return this.decorate(element, node, flow, "rn-tabs", { t: "none" }, "TabList", null);
      }
      case "control": return this.control(node, flow);
      case "canvas": {
        const element = el("div");
        element.c.push(node.svg);
        return this.decorate(element, node, flow, "rn-canvas", { t: "none" }, "None", null);
      }
      case "surface": {
        const element = el("div");
        if (node.foreign) setAttr(element, "data-foreign", node.foreign);
        return this.decorate(element, node, flow, "rn-surface", { t: "none" }, "None", null);
      }
      case "grid": {
        const element = el("div");
        for (const child of node.children) element.c.push(this.element(child, { t: "grid" }));
        return this.decorate(element, node, flow, "rn-grid", { t: "grid", grid: node.grid }, "None", null);
      }
      case "column":
      case "row": {
        const inner = { t: node.kind, a: node.col.align_items };
        return this.linear(node, flow, inner, { t: "linear", style: node.col }, node.kind === "column" ? "rn-col" : "rn-row");
      }
      default:
        throw new Error("unknown node kind " + node.kind);
    }
  }

  linear(node, flow, inner, container, kind) {
    const role = node.a11y.role;
    const children = node.children;
    const list = role === "List" && children.length > 0 && children.every((child) => child.a11y.role === "ListItem");
    const [tag, native] = role === "Dialog" ? ["dialog", "Dialog"] : list ? ["ul", "List"] : ["div", "None"];
    const element = el(tag);
    if (tag === "dialog") setAttr(element, "open", "");
    const items = [];
    const realized = [];
    for (const child of children) {
      let item = this.element(child, inner);
      if (list) item = asListItem(item);
      if (child.index !== null && child.index !== undefined) realized.push(child.index);
      items.push(item);
    }
    let classes = kind;
    if (node.virt) {
      classes = kind + " rn-vlist";
      const style = node.virt;
      const first = realized.length ? Math.min(...realized) : 0;
      const end = realized.length ? Math.max(...realized) + 1 : 0;
      const offset = (index) => extentOffset(style, index);
      const before = offset(first);
      const after = Math.max(0, offset(style.item_count) - offset(Math.min(end, style.item_count)));
      const property = style.axis === "Horizontal" ? "width" : "height";
      const spacer = (length) => {
        const spacer = el("div");
        setAttr(spacer, "aria-hidden", "true");
        setAttr(spacer, "class", `rn rn-spacer ${this.sheet.layout(`${property}:${length}px;`) ?? ""}`);
        return spacer;
      };
      element.c.push(spacer(before), ...items, spacer(after));
      // Axis, item count, item extent, and overscan: what a scroll needs to
      // compute the visible range (`visibleRange`).
      setAttr(element, "data-vlist", `${style.axis === "Horizontal" ? "row" : "column"} ${style.item_count} ${style.extent.Fixed ?? style.extent.Estimated} ${style.overscan}`);
    } else {
      element.c.push(...items);
    }
    return this.decorate(element, node, flow, classes, container, native, null);
  }

  control(node, flow) {
    const control = node.control;
    const kind = typeof control === "string" ? control : Object.keys(control)[0];
    const data = typeof control === "string" ? {} : control[kind];
    const decorate = (element, native) => this.decorate(element, node, flow, "rn-control", { t: "none" }, native, null);
    switch (kind) {
      case "Checkbox":
      case "Toggle": {
        const input = el("input");
        setAttr(input, "type", "checkbox");
        if (kind === "Checkbox" ? data.checked : data.on) setAttr(input, "checked", "");
        if (kind === "Toggle") setAttr(input, "role", "switch");
        return this.labelledControl(node, flow, input, data.label, "CheckBox");
      }
      case "Radio": {
        const input = el("input");
        setAttr(input, "type", "radio");
        if (data.selected) setAttr(input, "checked", "");
        return this.labelledControl(node, flow, input, data.label, "RadioButton");
      }
      case "Slider": {
        const element = el("input");
        setAttr(element, "type", "range");
        setAttr(element, "min", String(data.min));
        setAttr(element, "max", String(data.max));
        setAttr(element, "value", String(data.value));
        return decorate(element, "Slider");
      }
      case "Spinner": {
        const element = el("input");
        setAttr(element, "type", "number");
        setAttr(element, "min", String(data.min));
        setAttr(element, "max", String(data.max));
        setAttr(element, "step", "1");
        setAttr(element, "value", String(data.value));
        return decorate(element, "SpinButton");
      }
      case "Progress": {
        const element = el("progress");
        setAttr(element, "max", "100");
        if (data.percent !== null && data.percent !== undefined) setAttr(element, "value", String(data.percent));
        return decorate(element, "ProgressBar");
      }
      case "Select": return decorate(options(el("select"), data.options, data.selected), "ComboBox");
      case "ListBox": {
        const select = el("select");
        setAttr(select, "size", String(Math.min(10, Math.max(2, data.items.length))));
        return decorate(options(select, data.items, data.selected), "List");
      }
      case "DatePicker": {
        const element = el("input");
        setAttr(element, "type", "date");
        const { year, month, day } = data.date;
        setAttr(element, "value", `${String(year).padStart(4, "0")}-${String(month).padStart(2, "0")}-${String(day).padStart(2, "0")}`);
        return decorate(element, "TextInput");
      }
      case "Separator": return decorate(el("hr"), "Separator");
      case "Link": {
        const element = el("a");
        setAttr(element, "href", safeUrl(data.href) ?? "#");
        element.c.push(data.text);
        return this.decorate(element, node, flow, "rn-control", { t: "none" }, "Link", data.text);
      }
      case "MultilineText": {
        const element = el("textarea");
        element.c.push(data.value);
        return this.decorate(element, node, flow, "rn-input", { t: "none" }, "TextInput", null);
      }
      default:
        return decorate(el("div"), "None");
    }
  }

  labelledControl(node, flow, input, label, native) {
    setAttr(input, "id", this.elementId(node.k));
    if (native === "RadioButton") {
      const owner = node.k.includes("~") ? "r" + node.k.split("~")[0] : "r";
      setAttr(input, "name", this.scope + owner);
    }
    if (this.disabled) setAttr(input, "disabled", "");
    this.accessibility(input, node, native, label);
    let wrapper = el("label");
    wrapper.c.push(input, label);
    wrapper = this.classes(wrapper, node, flow, "rn-control rn-check", { t: "none" }, "inline-flex");
    wrapper.k = node.k;
    return wrapper;
  }

  decorate(element, node, flow, kind, container, native, visibleText) {
    setAttr(element, "id", this.elementId(node.k));
    element.k = node.k;
    const display = container.t === "grid" ? "grid" : container.t === "linear" ? "flex" : "revert";
    this.classes(element, node, flow, kind, container, display);
    if (this.disabled) {
      if (FORM_CONTROLS.has(element.t)) setAttr(element, "disabled", "");
      else setAttr(element, "aria-disabled", "true");
    }
    const policy = gesturePolicy(node.input);
    if (policy) setAttr(element, "data-gestures", policy);
    if (element.t === "input" || element.t === "select") {
      native = nativeRole(element.t, getAttr(element, "type"), getAttr(element, "size") !== null);
    }
    this.accessibility(element, node, native, visibleText);
    return element;
  }

  classes(element, node, flow, kind, container, display) {
    const classes = ["rn", kind];
    const layout = this.sheet.layout(layoutCss(node.layout, flow, container));
    if (layout) classes.push(layout);
    const visual = visualRules(node.style, node.states, node.opacity ?? 1, node.cursor);
    if (visual) classes.push(this.sheet.add("v", visual));
    // One class for all the node's sets, in the order they were added
    // (`web::node_declaration_rules`); one set keeps its build-time name.
    const declared = (node.sets || []).filter((set) => set.d);
    if (declared.length === 1) classes.push(this.sheet.addNamed("d", declared[0].d, declared[0].rules));
    else if (declared.length > 1) classes.push(this.sheet.add("d", declared.map((set) => set.rules).join("")));
    const rules = nodeRules(node.layout, flow, node.sets || [], display);
    if (rules) classes.push(this.sheet.add("n", rules));
    const deduped = classes.filter((name, index) => index === 0 || name !== classes[index - 1]);
    setAttr(element, "class", deduped.join(" "));
    if (node.hidden) setAttr(element, "hidden", "");
    if (node.layout.direction) setAttr(element, "dir", node.layout.direction === "Rtl" ? "rtl" : "ltr");
    if (node.command) setAttr(element, "data-command", node.command);
    if (node.shared) setAttr(element, "data-shared", node.shared);
    if (node.index !== null && node.index !== undefined) setAttr(element, "data-index", String(node.index));
    return element;
  }

  accessibility(element, node, native, visibleText) {
    const a11y = node.a11y;
    const role = roleKey(a11y);
    const unnamedGroup = a11y.role === "Group" && (a11y.name === null || a11y.name === undefined);
    if (role !== native && !unnamedGroup) {
      const name = ARIA_ROLES[a11y.role];
      if (name) setAttr(element, "role", name);
      if (a11y.role === "Heading") setAttr(element, "aria-level", String(a11y.level));
    }
    if (a11y.name !== null && a11y.name !== undefined && visibleText !== a11y.name && element.t !== "img") setAttr(element, "aria-label", a11y.name);
    if (a11y.desc !== null && a11y.desc !== undefined) setAttr(element, "aria-description", a11y.desc);
    if (a11y.auto !== null && a11y.auto !== undefined) setAttr(element, "data-automation-id", a11y.auto);
    const nativelyFocusable = NATIVE_FOCUSABLE.has(element.t);
    if (a11y.focusable && !nativelyFocusable && getAttr(element, "tabindex") === null) setAttr(element, "tabindex", "0");
    else if (!a11y.focusable && nativelyFocusable && !["input", "select", "textarea"].includes(element.t)) setAttr(element, "tabindex", "-1");
    const nativeValue = ["progress", "select", "textarea"].includes(element.t)
      || (element.t === "input" && ["range", "number", "text", "password", "date"].includes(getAttr(element, "type")));
    if (a11y.value && !nativeValue) {
      if (a11y.value.range) {
        setAttr(element, "aria-valuemin", fixed3(a11y.value.range[0]));
        setAttr(element, "aria-valuemax", fixed3(a11y.value.range[1]));
        setAttr(element, "aria-valuenow", fixed3(a11y.value.range[2]));
      } else if (a11y.value.text !== undefined) {
        setAttr(element, "aria-valuetext", a11y.value.text);
      }
    }
    const nativeCheck = element.t === "input" && ["checkbox", "radio"].includes(getAttr(element, "type"));
    if (a11y.checked && !nativeCheck) setAttr(element, "aria-checked", a11y.checked);
    if (a11y.expanded !== null && a11y.expanded !== undefined) setAttr(element, "aria-expanded", String(a11y.expanded));
    if (a11y.selected !== null && a11y.selected !== undefined) setAttr(element, "aria-selected", String(a11y.selected));
    if (a11y.readonly) FORM_CONTROLS.has(element.t) ? setAttr(element, "readonly", "") : setAttr(element, "aria-readonly", "true");
    if (a11y.required) FORM_CONTROLS.has(element.t) ? setAttr(element, "required", "") : setAttr(element, "aria-required", "true");
    if (a11y.busy) setAttr(element, "aria-busy", "true");
    if (a11y.live) setAttr(element, "aria-live", a11y.live);
    if (a11y.position) { setAttr(element, "aria-posinset", String(a11y.position[0])); setAttr(element, "aria-setsize", String(a11y.position[1])); }
    const label = a11y.labelledby ? this.related(a11y.labelledby) : null;
    if (label) setAttr(element, "aria-labelledby", label);
    const described = (a11y.describedby || []).map((key) => this.related(key)).filter((id) => id);
    if (described.length) setAttr(element, "aria-describedby", described.join(" "));
    const controls = (a11y.controls || []).map((key) => this.related(key)).filter((id) => id);
    if (controls.length) setAttr(element, "aria-controls", controls.join(" "));
  }
}

function options(select, items, selected) {
  if (selected === null || selected === undefined) {
    const empty = el("option");
    setAttr(empty, "value", "");
    setAttr(empty, "selected", "");
    setAttr(empty, "disabled", "");
    setAttr(empty, "hidden", "");
    select.c.push(empty);
  }
  items.forEach((text, index) => {
    const option = el("option");
    setAttr(option, "value", String(index));
    if (selected === index) setAttr(option, "selected", "");
    option.c.push(text);
    select.c.push(option);
  });
  return select;
}

function asListItem(item) {
  if (["span", "div", "h1", "h2", "h3", "h4", "h5", "h6"].includes(item.t)) {
    item.t = "li";
    item.a = item.a.filter(([name, value]) => !(name === "role" && value === "listitem"));
    return item;
  }
  const wrapper = el("li");
  setAttr(wrapper, "class", "rn");
  wrapper.c.push(item);
  wrapper.k = item.k;
  delete item.k;
  return wrapper;
}

/// The items a scrolled virtual list should realize: those its viewport
/// shows plus its overscan, as `VirtualRange::compute` computes them.
export function visibleRange(list) {
  const [axis, count, extent, overscan] = (list.getAttribute("data-vlist") || "").split(" ");
  const items = Number(count), length = Number(extent), extra = Number(overscan) || 0;
  if (!(items > 0) || !(length > 0)) return null;
  const horizontal = axis === "row";
  const offset = Math.max(0, horizontal ? list.scrollLeft : list.scrollTop);
  const viewport = Math.max(1, horizontal ? list.clientWidth : list.clientHeight);
  const firstVisible = Math.min(items - 1, Math.floor(offset / length));
  const lastVisible = Math.min(items - 1, Math.floor((offset + viewport - 1) / length));
  return { first: Math.max(0, firstVisible - extra), last_exclusive: Math.min(items, lastVisible + 1 + extra) };
}

function extentOffset(style, index) {
  const extent = style.extent.Fixed ?? style.extent.Estimated;
  return extent * index;
}

/// Normalizes an element to its serialized form (the form the Rust side's
/// JSON has): no empty attribute or child lists, no undefined key.
export function normalize(element) {
  if (typeof element === "string") return element;
  const out = { t: element.t };
  if (element.k !== undefined && element.k !== null) out.k = element.k;
  if (element.a && element.a.length) out.a = element.a.map(([name, value]) => [name, value]);
  // An empty text is no node once parsed: it is no child here either.
  const children = (element.c || []).filter((child) => child !== "");
  if (children.length) out.c = children.map(normalize);
  return out;
}

/// Realizes `node` as a tree's root (or, with `flow`, as a child laid out
/// in it) with element ids prefixed by `scope`: `{ element, sheet }`.
export function realize(node, scope = "", flow = { t: "root" }) {
  const sheet = new Sheet();
  const realizer = new Realizer(sheet, scope, node);
  // An island in a disabled container is disabled with it.
  realizer.disabled = Boolean(flow.disabled);
  const element = realizer.element(node, flow);
  return { element: normalize(element), sheet };
}

// ------------------------------------------- node builders (generated) ----

const DEFAULT_LAYOUT = () => ({ width: "Fill", height: "Auto", margin: { top: 0, end: 0, bottom: 0, start: 0 }, align_self: null, constraints: { min_width: 0, max_width: null, min_height: 0, max_height: null }, direction: null, grid: null });
const DEFAULT_CONTAINER = () => ({ padding: { top: 24, end: 24, bottom: 24, start: 24 }, gap: 12, align_items: "Stretch", overflow: "Clip" });

export function layout() { return DEFAULT_LAYOUT(); }
export function containerStyle() { return DEFAULT_CONTAINER(); }
export function a11y(role, focusable = false) {
  return { role, level: null, name: null, desc: null, auto: null, focusable, value: null, checked: null, expanded: null, selected: null, readonly: false, required: false, busy: false, live: null, position: null, labelledby: null, describedby: [], controls: [] };
}
export function heading(level) { const info = a11y("Heading"); info.level = level; return info; }

function base(kind, key, layoutStyle, info) {
  return { k: String(key), kind, layout: layoutStyle ?? DEFAULT_LAYOUT(), a11y: info, style: null, states: null, opacity: 1, cursor: null, hidden: false, disabled: false, command: null, shared: null, index: null, sets: [] };
}

export function label(key, text, layoutStyle) { const node = base("label", key, layoutStyle, a11y("Label")); node.text = String(text); return node; }
export function button(key, text, layoutStyle) { const node = base("button", key, layoutStyle, a11y("Button", true)); node.text = String(text); return node; }
export function textInput(key, value, layoutStyle) { const node = base("input", key, layoutStyle, a11y("TextInput", true)); node.value = String(value); node.masked = false; return node; }
export function tabBar(key, labels, selected, layoutStyle) { const node = base("tabs", key, layoutStyle, a11y("TabList", true)); node.labels = labels.map(String); node.selected = selected; return node; }
export function column(key, children, layoutStyle, style) { const node = base("column", key, layoutStyle, a11y("Group")); node.col = style ?? DEFAULT_CONTAINER(); node.virt = null; node.children = flatten(children); return node; }
export function row(key, children, layoutStyle, style) { const node = base("row", key, layoutStyle, a11y("Group")); node.col = style ?? DEFAULT_CONTAINER(); node.virt = null; node.children = flatten(children); return node; }
export function grid(key, gridStyle, layoutStyle, children) { const node = base("grid", key, layoutStyle, a11y("Group")); node.grid = gridStyle; node.children = flatten(children); return node; }
export function virtualList(key, list, layoutStyle, children) { const node = column(key, children, layoutStyle); node.virt = list; return node; }

/// `Control::normalized`: a control's data with only what a host can show.
function normalized(kind, data) {
  if (kind === "Slider" || kind === "Spinner") {
    const min = Math.min(data.min, data.max), max = Math.max(data.min, data.max);
    return { ...data, value: Math.min(Math.max(data.value, min), max), min, max };
  }
  const given = (value) => value !== null && value !== undefined;
  if (kind === "Progress" && given(data.percent)) return { ...data, percent: Math.min(data.percent, 100) };
  const list = kind === "Select" ? data.options : kind === "ListBox" ? data.items : null;
  if (list && given(data.selected) && data.selected >= list.length) return { ...data, selected: null };
  return data;
}

/// A control node, with the accessibility `Control::accessibility` gives it.
export function control(key, value, layoutStyle) {
  const kind = typeof value === "string" ? value : Object.keys(value)[0];
  const data = typeof value === "string" ? {} : normalized(kind, value[kind]);
  const roles = { Checkbox: "CheckBox", Toggle: "CheckBox", Radio: "RadioButton", Slider: "Slider", Progress: "ProgressBar", Select: "ComboBox", ListBox: "List", DatePicker: "TextInput", MultilineText: "TextInput", Spinner: "SpinButton", Separator: "Separator", Link: "Link", Image: "Image" };
  const info = a11y(roles[kind], !["Progress", "Separator", "Image"].includes(kind));
  const on = (flag) => (flag ? "true" : "false");
  if (kind === "Checkbox") { info.name = data.label; info.checked = on(data.checked); }
  else if (kind === "Toggle") { info.name = data.label; info.checked = on(data.on); }
  else if (kind === "Radio") { info.name = data.label; info.checked = on(data.selected); }
  else if (kind === "Slider" || kind === "Spinner") info.value = { range: [Math.fround(data.min), Math.fround(data.max), Math.fround(data.value), 1] };
  else if (kind === "Progress") { if (data.percent !== null && data.percent !== undefined) info.value = { range: [0, 100, data.percent, 1] }; else info.busy = true; }
  else if (kind === "Select") { if (data.selected !== null && data.selected !== undefined) info.value = { text: data.options[data.selected] }; }
  else if (kind === "ListBox") { if (data.selected !== null && data.selected !== undefined) info.value = { text: data.items[data.selected] }; }
  else if (kind === "DatePicker") { const { year, month, day } = data.date; info.value = { text: `${String(year).padStart(4, "0")}-${String(month).padStart(2, "0")}-${String(day).padStart(2, "0")}` }; }
  else if (kind === "MultilineText") info.value = { text: data.value };
  else if (kind === "Link") info.name = data.text;
  const node = base("control", key, layoutStyle, info);
  node.control = typeof value === "string" ? value : { [kind]: data };
  return node;
}

/// `IntoChildren`: a node, or anything iterable over nodes.
export function flatten(children) {
  const out = [];
  const visit = (child) => {
    if (child === null || child === undefined) return;
    if (Array.isArray(child)) child.forEach(visit);
    // An iterator of children (`items.iter().map(..)` in markup).
    else if (child instanceof It) for (const item of child) visit(item);
    else out.push(child);
  };
  visit(children);
  return out;
}

export function extendChildren(target, children) { for (const child of flatten(children)) target.push(child); }

// Modifiers: each returns the node, as the builder methods do.
export function disabled(node, value) { node.disabled = value; return node; }
export function hidden(node, value) { node.hidden = value; return node; }
export function masked(node, value) { if (node.kind === "input") node.masked = value; return node; }
export function withClass(node, set) { node.sets.push(set); return node; }
export function withAccessibility(node, info) { node.a11y = info; return node; }
export function withStyle(node, style) { node.style = style; return node; }
export function withStateStyle(node, state, style) { node.states = node.states ?? { hover: null, focus: null, active: null, disabled: null }; node.states[state] = style; return node; }
export function withOpacity(node, value) { node.opacity = Math.fround(Math.min(1, Math.max(0, value))); return node; }
export function withCursor(node, cursor) { node.cursor = cursor; return node; }
export function withInput(node, input) { node.input = input; return node; }
export function inputInterest() { return { pointer: false, wheel: false, gestures: false, drop_target: false, gamepad: false, policy: "Exclusive" }; }
export function withItemIndex(node, index) { node.index = index; return node; }
export function withSharedId(node, key) { node.shared = String(key); return node; }

// --------------------------------------------------------------- DOM ----

const SVG = "http://www.w3.org/2000/svg";
const PROPERTIES = { value: "value", checked: "checked", selected: "selected", open: "open" };

/// The host objects this runtime has realized: elements created, counted
/// for the inspection protocol's lifetimes (`inspect`). The server's markup
/// an island adopts is counted when the page starts.
const census = { created: 0 };

/// Creates the DOM for an element.
export function create(element, svg = false) {
  if (typeof element === "string") return document.createTextNode(element);
  if ((element.a || []).some(([name]) => name === "id")) census.created++;
  const tag = tagOf(element.t);
  const inSvg = svg || tag === "svg";
  const node = inSvg ? document.createElementNS(SVG, tag) : document.createElement(tag);
  for (const [name, given] of element.a || []) {
    const value = name === "xmlns" || isSecret(element, name) ? null : attrValue(tag, name, given);
    if (value !== null) node.setAttribute(name, value);
  }
  for (const child of element.c || []) node.appendChild(create(child, inSvg));
  if (element.t === "input" && getAttrOf(element, "value") !== null) node.value = getAttrOf(element, "value");
  return node;
}

function getAttrOf(element, name) {
  const pair = (element.a || []).find((entry) => entry[0] === name);
  return pair ? pair[1] : null;
}

/// Whether attribute `name` holds a secret: the value of a password input,
/// which is the input's property only, never an attribute that a copy of the
/// page's markup would hold (`Element::is_secret`).
function isSecret(element, name) {
  return name === "value" && element.t === "input" && getAttrOf(element, "type") === "password";
}

/// Whether `element` has a password input in it, empty or not.
function hasSecret(element) {
  return typeof element !== "string" && (isSecret(element, "value") || (element.c || []).some(hasSecret));
}

/// Gives the password inputs of adopted markup their values, which the
/// markup leaves out; one that was typed in meanwhile keeps what it holds.
export function fillSecrets(dom, element) {
  if (typeof element === "string") return;
  if (isSecret(element, "value")) {
    if (dom.value === "") dom.value = getAttrOf(element, "value") ?? "";
    return;
  }
  const childNodes = [...dom.childNodes].filter((node) => node.nodeType === 1 || node.nodeType === 3);
  (element.c || []).forEach((child, index) => { if (childNodes[index]) fillSecrets(childNodes[index], child); });
}

function sameNode(old, next) {
  if (typeof old === "string" || typeof next === "string") return typeof old === typeof next;
  return old.t === next.t && (old.k ?? null) === (next.k ?? null);
}

/// Patches `dom` (realizing `old`) to realize `next`; returns the node now
/// in its place.
export function patch(dom, old, next, svg = false) {
  if (typeof next === "string") {
    if (old !== next) dom.nodeValue = next;
    return dom;
  }
  if (!sameNode(old, next)) {
    const replacement = create(next, svg);
    dom.replaceWith(replacement);
    return replacement;
  }
  const inSvg = svg || next.t === "svg";
  const oldAttrs = new Map(old.a || []);
  const nextAttrs = new Map(next.a || []);
  for (const [name] of oldAttrs) if (!nextAttrs.has(name)) {
    dom.removeAttribute(name);
    if (PROPERTIES[name] && name in dom) dom[PROPERTIES[name]] = name === "value" ? "" : false;
  }
  for (const [name, value] of nextAttrs) {
    if (name === "xmlns") continue;
    const allowed = attrValue(tagOf(next.t), name, value);
    if (allowed === null) { dom.removeAttribute(name); continue; }
    if (isSecret(next, name)) dom.removeAttribute(name);
    else if (oldAttrs.get(name) !== value || isSecret(old, name)) dom.setAttribute(name, allowed);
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
  return dom;
}

function setValueKeepingSelection(dom, value) {
  const focused = dom === document.activeElement && typeof dom.selectionStart === "number";
  const [start, end] = focused ? [dom.selectionStart, dom.selectionEnd] : [0, 0];
  dom.value = value;
  if (focused) {
    try { dom.setSelectionRange(Math.min(start, value.length), Math.min(end, value.length)); } catch (_) { /* not a text control */ }
  }
}

function patchChildren(parent, old, next, svg) {
  const doms = [...parent.childNodes];
  const byKey = new Map();
  old.forEach((child, index) => {
    if (typeof child !== "string" && child.k !== undefined && child.k !== null) byKey.set(child.k, index);
  });
  const used = new Set();
  let reference = parent.firstChild;
  const placed = [];
  next.forEach((child, position) => {
    let match = -1;
    if (typeof child !== "string" && child.k !== undefined && child.k !== null) {
      const index = byKey.get(child.k);
      if (index !== undefined && !used.has(index) && sameNode(old[index], child)) match = index;
    } else if (position < old.length && !used.has(position) && sameNode(old[position], child)
      && (typeof old[position] === "string" || old[position].k === undefined || old[position].k === null)) {
      match = position;
    }
    let dom;
    if (match >= 0) {
      used.add(match);
      dom = patch(doms[match], old[match], child, svg);
    } else {
      dom = create(child, svg);
    }
    placed.push(dom);
  });
  old.forEach((_, index) => { if (!used.has(index) && doms[index] && doms[index].parentNode === parent) doms[index].remove(); });
  for (const dom of placed) {
    if (dom !== reference) parent.insertBefore(dom, reference);
    else reference = reference.nextSibling;
    if (dom === reference) reference = reference.nextSibling;
  }
  // Anything after the placed children that is not ours goes.
  while (reference) { const nextSibling = reference.nextSibling; if (!placed.includes(reference)) reference.remove(); reference = nextSibling; }
}

/// Where a server-rendered element and a realized one first differ, or
/// `null` when they agree (the attach check: a mismatch is a bug in one of
/// the two realizers, reported and repaired, never silent).
export function mismatch(dom, element, path = "") {
  if (typeof element === "string") {
    return dom && dom.nodeType === 3 && dom.nodeValue === element ? null : `${path}: text ${JSON.stringify(element)}`;
  }
  if (!dom || dom.nodeType !== 1 || dom.localName !== element.t) return `${path}: <${element.t}>`;
  for (const [name, value] of element.a || []) {
    if (name === "xmlns" || isSecret(element, name)) continue;
    if (dom.getAttribute(name) !== value) return `${path}/${element.t}: @${name}=${JSON.stringify(value)} but ${JSON.stringify(dom.getAttribute(name))}`;
  }
  const children = element.c || [];
  const childNodes = [...dom.childNodes].filter((node) => node.nodeType === 1 || node.nodeType === 3);
  if (element.t === "textarea") return null;
  if (childNodes.length !== children.length) return `${path}/${element.t}: ${children.length} children but ${childNodes.length}`;
  for (let i = 0; i < children.length; i++) {
    const difference = mismatch(childNodes[i], children[i], `${path}/${element.t}[${i}]`);
    if (difference) return difference;
  }
  return null;
}

// --------------------------------------------------------- islands ----

let styles = null;
const inserted = new Set();

function applySheet(sheet) {
  if (typeof document === "undefined") return;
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

const KEYS = {
  Enter: "Enter", " ": "Space", Tab: "Tab", Escape: "Escape", Backspace: "Backspace", ArrowLeft: "ArrowLeft",
  ArrowRight: "ArrowRight", ArrowUp: "ArrowUp", ArrowDown: "ArrowDown", Delete: "Delete", Insert: "Insert",
  Home: "Home", End: "End", PageUp: "PageUp", PageDown: "PageDown",
};

export function keyCode(event) {
  if (KEYS[event.key]) return KEYS[event.key];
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

const POINTER_KINDS = { mouse: "Mouse", touch: "Touch", pen: "Pen" };
// `PointerEvent.button`'s numbering; `buttons` is already the framework's
// bit set (primary 1, secondary 2, middle 4, back 8, forward 16).
const POINTER_BUTTONS = ["Primary", "Middle", "Secondary", "Back", "Forward"];

/// A DOM pointer event as the framework's `PointerEvent`, in the target's
/// own coordinates.
export function pointerOf(event, element, samples = true) {
  const box = element.getBoundingClientRect();
  const changed = event.type === "pointerdown" || event.type === "pointerup";
  const pen = event.pointerType === "pen";
  const tau = 2 * Math.PI;
  // Pointer Events level 3: altitude and azimuth where the browser has them,
  // converted from tilt-X/tilt-Y where it has only those.
  let tilt = null;
  if (pen && typeof event.altitudeAngle === "number") {
    tilt = [Math.fround(event.altitudeAngle), Math.fround(((event.azimuthAngle % tau) + tau) % tau)];
  } else if (pen && (event.tiltX || event.tiltY)) {
    const [x, y] = [event.tiltX * Math.PI / 180, event.tiltY * Math.PI / 180];
    const azimuth = ((Math.atan2(Math.tan(y), Math.tan(x)) % tau) + tau) % tau;
    tilt = [Math.fround(Math.atan(1 / Math.hypot(Math.tan(x), Math.tan(y)))), Math.fround(azimuth)];
  }
  const more = (list) => samples && typeof list === "function" ? list.call(event).map((sample) => pointerOf(sample, element, false)) : [];
  return {
    tilt,
    roll: pen && event.twist ? Math.fround((event.twist * Math.PI) / 180) : null,
    hover: null,
    coalesced: more(event.getCoalescedEvents),
    predicted: more(event.getPredictedEvents),
    pointer_id: event.pointerId,
    kind: POINTER_KINDS[event.pointerType] ?? "Mouse",
    position: { x: Math.round(event.clientX - box.left), y: Math.round(event.clientY - box.top) },
    button: changed ? POINTER_BUTTONS[event.button] ?? null : null,
    buttons: event.buttons & 31,
    modifiers: { shift: event.shiftKey, ctrl: event.ctrlKey, alt: event.altKey, meta: event.metaKey },
    pressure: event.pointerType === "pen" ? Math.fround(Math.min(1, Math.max(0, event.pressure))) : null,
    region: null,
  };
}

/// Whether the pointer button set `bits` holds `button`.
export function hasButton(bits, button) {
  return (bits & ({ Primary: 1, Secondary: 2, Middle: 4, Back: 8, Forward: 16 }[button] ?? 0)) !== 0;
}

export const config = { fns: {}, base: "", csrf: null, assets: "/_rn/", version: null };
export const islands = [];
const topics = new Map();

export class Island {
  constructor(index, module, state, root, flow) {
    this.index = index;
    this.module = module;
    this.state = state;
    this.root = root;
    this.flow = flow;
    this.scope = `i${index}-`;
    this.tree = null;
    this.effects = [];
    this.scheduled = false;
    this.failed = null;
    this.renders = 0;
    this.subscriptions = [];
    this.listening = new AbortController();
    // Where a persistent island keeps its state (`localStorage`), if it is one.
    this.persist = null;
    // Whether it has ever drawn a password input. Its state may hold what is
    // typed there from then on, under any name and also while the input shows
    // it in clear, so it is written to no storage.
    this.masked = false;
  }

  realize() {
    const node = this.module.view(this.state);
    const { element, sheet } = realize(node, this.scope, this.flow);
    applySheet(sheet);
    return element;
  }

  /// Takes over the server's markup. `fresh`: the server left the island
  /// for the browser to render (a client-only page), so there is nothing
  /// to compare.
  attach(fresh = false) {
    const element = this.realize();
    const difference = fresh ? "fresh" : mismatch(this.root, element);
    if (difference) {
      if (!fresh) {
        console.error(`rn:mismatch island ${this.index} (${this.module.name}) ${difference}`);
        document.dispatchEvent(new CustomEvent("rn:mismatch", { detail: { island: this.index, at: difference } }));
      }
      const replacement = create(element);
      replacement.setAttribute("data-rn-i", String(this.index));
      this.root.replaceWith(replacement);
      this.root = replacement;
    } else fillSecrets(this.root, element);
    this.tree = element;
    this.masked ||= hasSecret(element);
    if (this.masked) this.keep();
    this.listen();
    if (this.module.init) this.run(() => this.step(this.module.init(this.state, this.fx())));
    // The person may be in one of its fields already (they typed before the
    // page's code arrived), and `focusin` has come and gone: every kind of
    // island hears where the focus is here, as it takes over.
    const found = this.keyOf(this.root.getRootNode().activeElement);
    if (found) this.dispatch({ type: "FocusGained", target: found.key });
  }

  /// Keeps the state a step returns: `update`, `message` and `init` take
  /// the state as a `&mut` cell and give back what it holds after the call
  /// (`*self = ..` replaces it).
  step(next) { if (next !== undefined) this.state = next; }

  fx() {
    const queue = this.effects;
    const make = (kind) => (...args) => { queue.push([kind, args]); };
    return new Proxy({}, { get: (_, kind) => make(kind) });
  }

  run(step) {
    if (this.failed) return;
    try {
      step();
    } catch (error) {
      this.failed = error;
      // What the island held of the host is given back: a pointer it
      // captured would otherwise stay captured by a dead island.
      for (const [pointer, element] of this.captures ?? []) {
        try { element.releasePointerCapture(pointer); } catch (_) { /* already released */ }
      }
      this.captures?.clear();
      console.error(`rn: island ${this.index} (${this.module.name}) failed:`, error);
      this.root.setAttribute("data-rn-failed", "");
      document.dispatchEvent(new CustomEvent("rn:failure", { detail: { island: this.index, message: String(error && error.message || error) } }));
      return;
    }
    this.schedule();
  }

  dispatch(event) { this.run(() => this.step(this.module.update(this.state, event, this.fx()))); }

  deliver(message) {
    if (!this.module.message) return;
    this.run(() => this.step(this.module.message(this.state, message, this.fx())));
  }

  schedule() {
    if (this.scheduled) return;
    this.scheduled = true;
    queueMicrotask(() => {
      this.scheduled = false;
      this.render();
      const effects = this.effects.splice(0);
      for (const [kind, args] of effects) {
        // A custom element's published values are DOM events on it.
        if (this.element && kind === "publish") this.element.dispatchEvent(new CustomEvent(args[0], { detail: clone(args[1]), bubbles: true, composed: true }));
        perform(this, kind, args);
      }
    });
  }

  render() {
    const element = this.realize();
    this.root = patch(this.root, this.tree, element);
    this.tree = element;
    this.renders++;
    this.masked ||= hasSecret(element);
    this.syncControlled(this.root, element);
    this.keep();
  }

  /// Keeps the state of a persistent island, or nothing of a `masked` one.
  keep() {
    if (!this.persist) return;
    try {
      if (this.masked) localStorage.removeItem(this.persist);
      else localStorage.setItem(this.persist, JSON.stringify(this.state));
    } catch (_) { /* storage refused */ }
  }

  // A control shows what the state says, even when the state refused the
  // person's change (a controlled input).
  syncControlled(dom, element) {
    if (!dom || typeof element === "string") return;
    if (element.t === "input") {
      const type = getAttrOf(element, "type");
      if (type === "checkbox" || type === "radio") {
        const checked = getAttrOf(element, "checked") !== null;
        if (dom.checked !== checked) dom.checked = checked;
      } else {
        const value = getAttrOf(element, "value") ?? "";
        if (dom.value !== value) setValueKeepingSelection(dom, value);
      }
      return;
    }
    if (element.t === "select") {
      const option = (element.c || []).findIndex((child) => getAttrOf(child, "selected") !== null);
      if (option >= 0 && dom.selectedIndex !== option) dom.selectedIndex = option;
    }
    const children = element.c || [];
    const nodes = [...dom.childNodes];
    for (let i = 0; i < children.length && i < nodes.length; i++) this.syncControlled(nodes[i], children[i]);
  }

  keyOf(target) {
    for (let node = target; node && node !== this.root.parentNode; node = node.parentNode) {
      if (node.nodeType === 1 && node.id && node.id.startsWith(this.scope)) {
        const key = node.id.slice(this.scope.length);
        return /\.\d+$/.test(key) && node.getAttribute("role") === "tab" ? { key: key.replace(/\.\d+$/, ""), tab: Number(node.getAttribute("data-i")) } : { key, element: node };
      }
    }
    return null;
  }

  listen() {
    const root = this.root;
    const on = (type, handler, options = {}) => root.addEventListener(type, handler, { ...options, signal: this.listening.signal });
    on("click", (event) => {
      const found = this.keyOf(event.target);
      if (!found) return;
      if (found.tab !== undefined) { this.dispatch({ type: "TabSelected", target: found.key, index: found.tab }); return; }
      const element = found.element;
      if (element.localName === "input" || element.localName === "select" || element.localName === "textarea") return;
      if (element.localName === "a" && element.getAttribute("href") === "#") event.preventDefault();
      this.dispatch({ type: "Click", target: found.key });
    });
    on("input", (event) => {
      const found = this.keyOf(event.target);
      if (!found || !found.element) return;
      const element = found.element;
      const type = element.type;
      if (element.localName === "textarea" || (element.localName === "input" && (type === "text" || type === "search" || type === "email" || type === "password"))) {
        this.dispatch({ type: "TextChanged", target: found.key, value: element.value });
      } else if (type === "range" || type === "number") {
        if (element.value !== "" && /^-?\d+$/.test(element.value)) this.dispatch({ type: "ValueChanged", target: found.key, value: Number(element.value) });
      }
    });
    on("change", (event) => {
      const found = this.keyOf(event.target);
      if (!found || !found.element) return;
      const element = found.element;
      if (element.type === "checkbox") this.dispatch({ type: "Toggled", target: found.key, on: element.checked });
      else if (element.type === "radio") this.dispatch({ type: "Toggled", target: found.key, on: true });
      else if (element.localName === "select") this.dispatch({ type: "SelectionChanged", target: found.key, index: element.value === "" ? null : Number(element.value) });
      else if (element.type === "date") {
        const match = /^(\d{4,})-(\d{2})-(\d{2})$/.exec(element.value);
        if (match) this.dispatch({ type: "DateChanged", target: found.key, date: { year: Number(match[1]), month: Number(match[2]), day: Number(match[3]) } });
      }
    });
    const key = (type) => (event) => {
      const found = this.keyOf(event.target);
      this.dispatch({ type, target: found ? found.key : null, key: keyCode(event), modifiers: { shift: event.shiftKey, ctrl: event.ctrlKey, alt: event.altKey, meta: event.metaKey } });
    };
    on("keydown", key("KeyDown"));
    // A node whose gestures win (`data-gestures="exclusive"`) keeps the
    // host's long-press menu from taking its long press.
    on("contextmenu", (event) => {
      if (event.target.closest && event.target.closest("[data-gestures=exclusive]")) event.preventDefault();
    });
    on("keyup", key("KeyUp"));
    on("focusin", (event) => { const found = this.keyOf(event.target); if (found) this.dispatch({ type: "FocusGained", target: found.key }); });
    on("focusout", (event) => { const found = this.keyOf(event.target); if (found) this.dispatch({ type: "FocusLost", target: found.key }); });
    // Pointers: a captured pointer's events keep coming to the node that
    // captured it, wherever the pointer goes.
    for (const [type, name] of [["pointerdown", "PointerDown"], ["pointermove", "PointerMove"], ["pointerup", "PointerUp"], ["pointercancel", "PointerCancel"]]) {
      on(type, (event) => {
        const found = this.keyOf(event.target);
        if (found && found.element) this.dispatch({ type: name, target: found.key, pointer: pointerOf(event, found.element) });
      });
    }
    const crossing = (name) => (event) => {
      const found = this.keyOf(event.target);
      if (!found || !found.element || (event.relatedTarget && found.element.contains(event.relatedTarget))) return;
      this.dispatch({ type: name, target: found.key });
    };
    on("pointerover", crossing("PointerEnter"));
    on("pointerout", crossing("PointerLeave"));
    on("wheel", (event) => {
      const found = this.keyOf(event.target);
      if (!found || !found.element) return;
      // Lines are in 1/120ths of a notch; a page is three lines.
      const scale = event.deltaMode === 0 ? 1 : event.deltaMode === 1 ? 120 : 360;
      const amount = { x: Math.round(event.deltaX * scale), y: Math.round(event.deltaY * scale) };
      this.dispatch({ type: "Wheel", target: found.key, delta: event.deltaMode === 0 ? { Pixels: amount } : { Lines: amount } });
    }, { passive: true });
    // No composition events: a browser composes only in its own text
    // controls, which own their input (`rustnative_core::Composition`), and
    // what became of it arrives as `TextChanged`.
    const clipboard = (make) => (event) => {
      const found = this.keyOf(event.target);
      this.dispatch({ type: "Clipboard", target: found ? found.key : null, action: make(event) });
    };
    on("copy", clipboard(() => "Copy"));
    on("cut", clipboard(() => "Cut"));
    on("paste", clipboard((event) => ({ Paste: { text: event.clipboardData ? event.clipboardData.getData("text/plain") : null } })));
    // A virtual list asks for the items its viewport now shows. `scroll`
    // does not bubble, so it is caught on the way down.
    const ranges = new Map();
    on("scroll", (event) => {
      const list = event.target;
      if (!list || list.nodeType !== 1 || !list.hasAttribute("data-vlist")) return;
      const found = this.keyOf(list);
      const range = found && visibleRange(list);
      if (!range) return;
      const last = ranges.get(found.key);
      if (last && last.first === range.first && last.last_exclusive === range.last_exclusive) return;
      ranges.set(found.key, range);
      this.dispatch({ type: "VisibleRangeChanged", target: found.key, range });
    }, { capture: true, passive: true });
  }
}

function csrfToken() {
  if (config.csrf) return config.csrf;
  const match = /(?:^|;\s*)__Host-csrf=([^;]+)/.exec(typeof document === "undefined" ? "" : document.cookie);
  return match ? match[1] : null;
}

/// A fresh random idempotency key.
function idempotencyKey() {
  if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

/// Calls a server function: `Ok(output)` or `Err(ServerFnError)`.
export async function callServer(path, input) {
  const headers = { "content-type": "application/json", accept: "application/json" };
  const token = csrfToken();
  if (token) headers["x-csrf-token"] = token;
  if (config.version) headers["x-rn-fn-version"] = config.version;
  // A call the service worker may queue carries a key fixed now, the same
  // on every attempt: the server runs it once (`rustnative_server::deferred`).
  if (config.sw) headers["idempotency-key"] = idempotencyKey();
  let response;
  try {
    response = await fetch(`${config.base}/_fn/${path}`, { method: "POST", headers, body: JSON.stringify(input), credentials: "same-origin" });
  } catch (error) {
    return { Err: { Transport: String(error && error.message || error) } };
  }
  const text = await response.text();
  if (response.status === 409) {
    // A new build is deployed: reload rather than speak an old wire format.
    let body = null;
    try { body = JSON.parse(text); } catch (_) { /* not JSON */ }
    if (body && body.error === "version" && typeof location !== "undefined") location.reload();
  }
  if (!response.ok) {
    let message = "";
    try { message = JSON.parse(text).error ?? ""; } catch (_) { /* not JSON */ }
    return { Err: { Server: { status: response.status, message } } };
  }
  try { return { Ok: JSON.parse(text) }; } catch (error) { return { Err: { Decode: String(error.message) } }; }
}

/// Carries out one effect for `island`; replies arrive as messages.
export function perform(island, kind, args) {
  const reply = (message) => island.deliver(message);
  switch (kind) {
    case "call": {
      const [fn, input, answer] = args;
      const path = config.fns[fn] ?? fn;
      callServer(path, input).then((result) => reply(answer(result)));
      break;
    }
    case "after": setTimeout(() => reply(args[1]), args[0]); break;
    case "navigate": navigate(args[0]); break;
    case "back": history.back(); break;
    case "focus": { const target = document.getElementById(island.scope + args[0]); if (target) target.focus(); break; }
    case "copy": navigator.clipboard?.writeText(args[0]).catch(() => {}); break;
    case "store": try { localStorage.setItem(args[0], JSON.stringify(args[1])); } catch (_) { /* storage refused */ } break;
    case "load": {
      let value = null;
      try { const text = localStorage.getItem(args[0]); value = text === null ? null : JSON.parse(text); } catch (_) { value = null; }
      queueMicrotask(() => reply(args[1](value)));
      break;
    }
    case "notify":
      if (typeof Notification !== "undefined" && Notification.permission === "granted") new Notification(args[0], { body: args[1] });
      break;
    case "fetch": {
      const [url, method, body, answer] = args;
      fetch(url, { method, body: method === "GET" ? undefined : body }).then(async (response) => {
        const text = await response.text();
        reply(answer({ Ok: { status: response.status, headers: [...response.headers], body: text } }));
      }, (error) => reply(answer({ Err: String(error && error.message || error) })));
      break;
    }
    case "publish": {
      topics.set(args[0], args[1]);
      for (const other of islands) for (const [topic, map] of other.subscriptions) if (topic === args[0]) other.deliver(map(clone(args[1])));
      break;
    }
    case "subscribe": island.subscriptions.push([args[0], args[1]]); if (topics.has(args[0])) queueMicrotask(() => island.deliver(args[1](clone(topics.get(args[0]))))); break;
    case "download": {
      const url = URL.createObjectURL(new Blob([args[1]], { type: "text/plain" }));
      const link = document.createElement("a");
      link.href = url; link.download = args[0]; link.click();
      setTimeout(() => URL.revokeObjectURL(url), 1000);
      break;
    }
    case "js": {
      const [module, fn, input, answer] = args;
      import(module).then((loaded) => loaded[fn](input)).then((value) => reply(answer({ Ok: value })), (error) => reply(answer({ Err: String(error && error.message || error) })));
      break;
    }
    case "capturePointer": case "releasePointer": {
      const target = document.getElementById(island.scope + args[0]);
      island.captures = island.captures ?? new Map();
      try {
        if (kind === "capturePointer") {
          target?.setPointerCapture(args[1]);
          if (target) island.captures.set(args[1], target);
        } else {
          island.captures.delete(args[1]);
          target?.releasePointerCapture(args[1]);
        }
      } catch (_) { /* the pointer is no longer active */ }
      break;
    }
    default:
      if (capabilityEffects[kind]) capabilityEffects[kind](island, args, reply);
      else if (extraEffects[kind]) extraEffects[kind](island, args, reply);
      else console.error("rn: unknown effect", kind);
  }
}

// ------------------------------------------------- capabilities (E) ----

const errorOf = (error) => String((error && error.message) || error);
const unsupported = "this browser does not have this capability";
const ok = (value) => ({ Ok: value === undefined ? null : value });
const err = (error) => ({ Err: errorOf(error) });

function openDatabase() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open("rn", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("kv");
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function database(mode, act) {
  const db = await openDatabase();
  try {
    return await new Promise((resolve, reject) => {
      const transaction = db.transaction("kv", mode);
      const request = act(transaction.objectStore("kv"));
      transaction.oncomplete = () => resolve(request.result);
      transaction.onerror = () => reject(transaction.error);
    });
  } finally {
    db.close();
  }
}

function permissionName(state) {
  return { granted: "Granted", denied: "Denied", prompt: "Prompt", default: "Prompt" }[state] ?? "Unsupported";
}

async function queryPermission(name) {
  if (name === "notifications" && typeof Notification !== "undefined") return permissionName(Notification.permission);
  try { return permissionName((await navigator.permissions.query({ name })).state); } catch (_) { return "Unsupported"; }
}

const SENSORS = { accelerometer: "Accelerometer", gyroscope: "Gyroscope", magnetometer: "Magnetometer", "ambient-light": "AmbientLightSensor", "linear-acceleration": "LinearAccelerationSensor", gravity: "GravitySensor" };

function sensorValues(sensor) {
  if ("illuminance" in sensor) return [sensor.illuminance];
  return [sensor.x, sensor.y, sensor.z];
}

/// Whether a sensor actually delivers here: a desktop browser may have the
/// API and no sensor behind it.
function probeSensor(name) {
  const Sensor = globalThis[SENSORS[name]];
  if (typeof Sensor !== "function") return Promise.resolve(false);
  return new Promise((resolve) => {
    let sensor;
    const done = (value) => { try { sensor?.stop(); } catch (_) { /* already stopped */ } resolve(value); };
    try {
      sensor = new Sensor();
      sensor.onreading = () => done(true);
      sensor.onerror = () => done(false);
      sensor.start();
      setTimeout(() => done(false), 500);
    } catch (_) {
      done(false);
    }
  });
}

/// What this browser can do, in this security context, under this page's
/// permissions policy: the effect names the application can use.
export async function caps() {
  const secure = typeof isSecureContext !== "undefined" && isSecureContext;
  const nav = typeof navigator !== "undefined" ? navigator : {};
  const storage = (() => { try { localStorage.setItem("rn:probe", "1"); localStorage.removeItem("rn:probe"); return true; } catch (_) { return false; } })();
  const policy = typeof document !== "undefined" ? document.permissionsPolicy ?? document.featurePolicy : null;
  const allowed = (feature) => !policy || policy.allowsFeature(feature);
  let bluetooth = false;
  if (secure && nav.bluetooth && allowed("bluetooth")) {
    try { bluetooth = await nav.bluetooth.getAvailability(); } catch (_) { bluetooth = false; }
  }
  const sensor = secure && allowed("accelerometer") && (await probeSensor("accelerometer") || await probeSensor("ambient-light"));
  const have = {
    fetch: typeof fetch === "function",
    store: storage,
    load: storage,
    db_put: typeof indexedDB !== "undefined",
    db_get: typeof indexedDB !== "undefined",
    cache_put: secure && typeof caches !== "undefined",
    cache_get: secure && typeof caches !== "undefined",
    copy: secure && Boolean(nav.clipboard && nav.clipboard.writeText),
    read_clipboard: secure && Boolean(nav.clipboard && nav.clipboard.readText) && allowed("clipboard-read"),
    notify: typeof Notification !== "undefined",
    permission: Boolean(nav.permissions),
    request_permission: Boolean(nav.permissions),
    share: secure && typeof nav.share === "function" && allowed("web-share"),
    locate: secure && Boolean(nav.geolocation) && allowed("geolocation"),
    open_file: typeof document !== "undefined",
    save_file: typeof document !== "undefined",
    download: typeof document !== "undefined",
    socket_open: typeof WebSocket !== "undefined",
    worker: typeof Worker !== "undefined",
    vibrate: typeof nav.vibrate === "function",
    online: true,
    media: secure && Boolean(nav.mediaDevices && nav.mediaDevices.getUserMedia) && (allowed("camera") || allowed("microphone")),
    bluetooth,
    sensor,
    history: typeof history !== "undefined",
    service_worker: secure && Boolean(nav.serviceWorker),
  };
  return Object.keys(have).filter((name) => have[name]).sort();
}

async function http(url, init, answer, reply) {
  const headers = { ...(init.headers || {}) };
  const target = new URL(url, location.href);
  if (target.origin === location.origin) {
    const token = csrfToken();
    if (token) headers["x-csrf-token"] = token;
  }
  try {
    const response = await fetch(target, { ...init, headers, credentials: "same-origin" });
    const text = await response.text();
    reply(answer(response.ok ? ok(text) : { Err: String(response.status) }));
  } catch (error) {
    reply(answer(err(error)));
  }
}

const capabilityEffects = {
  httpGet(island, [url, answer], reply) { http(url, { method: "GET" }, answer, reply); },
  httpPost(island, [url, body, answer], reply) {
    let json = true;
    try { JSON.parse(body); } catch (_) { json = false; }
    http(url, { method: "POST", body, headers: { "content-type": json ? "application/json" : "text/plain" } }, answer, reply);
  },
  share(island, [title, text, url, answer], reply) {
    if (typeof navigator.share !== "function") { reply(answer(err(unsupported))); return; }
    navigator.share({ title, text, url: url || undefined }).then(() => reply(answer(ok())), (error) => reply(answer(err(error))));
  },
  locate(island, [answer], reply) {
    if (!navigator.geolocation) { reply(answer(err(unsupported))); return; }
    navigator.geolocation.getCurrentPosition(
      (position) => reply(answer(ok({ latitude: position.coords.latitude, longitude: position.coords.longitude, accuracy: position.coords.accuracy }))),
      (error) => reply(answer(err(error))),
    );
  },
  permission(island, [name, answer], reply) { queryPermission(name).then((state) => reply(answer(state))); },
  async requestPermission(island, [name, answer], reply) {
    try {
      if (name === "notifications" && typeof Notification !== "undefined") await Notification.requestPermission();
      else if (name === "geolocation") await new Promise((resolve) => navigator.geolocation.getCurrentPosition(resolve, resolve));
      else if (name === "camera" || name === "microphone") {
        const stream = await navigator.mediaDevices.getUserMedia(name === "camera" ? { video: true } : { audio: true });
        stream.getTracks().forEach((track) => track.stop());
      } else if (name === "clipboard-read") await navigator.clipboard.readText();
    } catch (_) { /* the answer is the state */ }
    reply(answer(await queryPermission(name)));
  },
  openFile(island, [accept, answer], reply) {
    const input = document.createElement("input");
    input.type = "file";
    if (accept) input.accept = accept;
    input.addEventListener("change", async () => {
      const file = input.files && input.files[0];
      reply(answer(file ? { name: file.name, text: await file.text() } : null));
    }, { once: true });
    input.addEventListener("cancel", () => reply(answer(null)), { once: true });
    input.click();
  },
  async saveFile(island, [name, text, answer], reply) {
    try {
      if (typeof showSaveFilePicker === "function") {
        const handle = await showSaveFilePicker({ suggestedName: name });
        const writable = await handle.createWritable();
        await writable.write(text);
        await writable.close();
      } else {
        perform(island, "download", [name, text]);
      }
      reply(answer(ok()));
    } catch (error) {
      reply(answer(err(error)));
    }
  },
  dbPut(island, [store, key, value]) { database("readwrite", (kv) => kv.put(clone(value), `${store}/${key}`)).catch((error) => console.error("rn: db_put", error)); },
  dbGet(island, [store, key, answer], reply) {
    database("readonly", (kv) => kv.get(`${store}/${key}`)).then((value) => reply(answer(value === undefined ? null : value)), () => reply(answer(null)));
  },
  cachePut(island, [url]) { caches.open("rn-data").then((cache) => cache.add(url)).catch((error) => console.error("rn: cache_put", error)); },
  cacheGet(island, [url, answer], reply) {
    caches.match(url).then((response) => (response ? response.text() : null)).then((text) => reply(answer(text)), () => reply(answer(null)));
  },
  readClipboard(island, [answer], reply) {
    if (!navigator.clipboard || !navigator.clipboard.readText) { reply(answer(err(unsupported))); return; }
    navigator.clipboard.readText().then((text) => reply(answer(ok(text))), (error) => reply(answer(err(error))));
  },
  socketOpen(island, [name, url, answer], reply) {
    island.sockets = island.sockets || {};
    let socket;
    try { socket = new WebSocket(new URL(url, location.href)); } catch (error) { reply(answer({ Failed: errorOf(error) })); return; }
    island.sockets[name] = socket;
    socket.onopen = () => reply(answer("Opened"));
    socket.onmessage = (message) => reply(answer({ Message: String(message.data) }));
    socket.onerror = () => reply(answer({ Failed: "the connection failed" }));
    socket.onclose = () => { if (island.sockets[name] === socket) delete island.sockets[name]; reply(answer("Closed")); };
  },
  socketSend(island, [name, text]) { island.sockets?.[name]?.send(text); },
  socketClose(island, [name]) { island.sockets?.[name]?.close(); },
  worker(island, [url, input, answer], reply) {
    let worker;
    try { worker = new Worker(new URL(url, location.href), { type: "module" }); } catch (error) { reply(answer(err(error))); return; }
    worker.onmessage = (message) => { worker.terminate(); reply(answer(ok(message.data))); };
    worker.onerror = (error) => { worker.terminate(); reply(answer(err(error.message || "the worker failed"))); };
    worker.postMessage(input);
  },
  vibrate(island, [milliseconds]) { if (typeof navigator.vibrate === "function") navigator.vibrate(milliseconds); },
  online(island, [answer], reply) {
    const tell = () => reply(answer(navigator.onLine));
    tell();
    window.addEventListener("online", tell, { signal: island.listening.signal });
    window.addEventListener("offline", tell, { signal: island.listening.signal });
  },
  media(island, [audio, video, answer], reply) {
    if (!navigator.mediaDevices || !navigator.mediaDevices.getUserMedia) { reply(answer(err(unsupported))); return; }
    navigator.mediaDevices.getUserMedia({ audio, video }).then((stream) => {
      const kinds = stream.getTracks().map((track) => track.kind);
      stream.getTracks().forEach((track) => track.stop());
      reply(answer(ok(kinds)));
    }, (error) => reply(answer(err(error))));
  },
  bluetooth(island, [service, answer], reply) {
    if (!navigator.bluetooth) { reply(answer(err(unsupported))); return; }
    navigator.bluetooth.requestDevice({ filters: [{ services: [service] }] }).then((device) => reply(answer(ok(device.name || ""))), (error) => reply(answer(err(error))));
  },
  sensor(island, [name, answer], reply) {
    const Sensor = globalThis[SENSORS[name]];
    if (typeof Sensor !== "function") { reply(answer(err(unsupported))); return; }
    try {
      const sensor = new Sensor();
      sensor.onreading = () => reply(answer(ok(sensorValues(sensor))));
      sensor.onerror = (event) => reply(answer(err(event.error || "the sensor failed")));
      island.listening.signal.addEventListener("abort", () => sensor.stop());
      sensor.start();
    } catch (error) {
      reply(answer(err(error)));
    }
  },
  capabilities(island, [answer], reply) { caps().then((names) => reply(answer(names))); },
};

/// Effects other runtime modules add (capabilities, Web milestone E).
export const extraEffects = {};

/// Navigation (Web milestone G adds the in-page swap; this is the fallback).
export let navigate = (url) => { if (safeUrl(url) !== null) location.assign(url); };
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
export class LiveIsland {
  constructor(spec, root) {
    this.index = spec.i;
    this.spec = spec;
    this.root = root;
    this.scope = `i${spec.i}-`;
    this.flow = spec.flow ?? { t: "root" };
    this.tree = null;
    this.snapshot = spec.s ?? null;
    this.session = null;
    this.secret = null;
    this.sealed = null;
    this.sequence = 0;
    // As an `Island`'s, for the client module that takes over.
    this.masked = false;
    this.unacknowledged = [];
    this.socket = null;
    this.closed = false;
    this.retries = 0;
    this.frames = 0;
    this.listening = new AbortController();
  }

  connect() {
    if (this.closed) return;
    const url = new URL(this.spec.url, location.href);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    const socket = new WebSocket(url);
    this.socket = socket;
    socket.onopen = () => {
      socket.send(JSON.stringify({ frame: "hello", session: this.session, secret: this.secret, sealed: this.sealed, dom: { scope: this.scope, flow: this.flow } }));
      for (const [event, sequence] of this.unacknowledged) socket.send(JSON.stringify({ frame: "event", event, sequence }));
    };
    socket.onmessage = (message) => this.receive(JSON.parse(message.data));
    socket.onclose = () => {
      if (this.socket !== socket || this.closed) return;
      this.socket = null;
      document.dispatchEvent(new CustomEvent("rn:live-disconnected", { detail: { island: this.index } }));
      const delay = Math.min(5000, 100 * 2 ** Math.min(this.retries++, 6));
      setTimeout(() => this.connect(), delay);
    };
  }

  receive(frame) {
    switch (frame.frame) {
      case "welcome":
        this.session = frame.session;
        this.secret = frame.secret;
        this.retries = 0;
        this.lastHost = null;
        this.reportHost();
        break;
      case "watch":
        this.watched = frame.keys || [];
        this.observe();
        break;
      case "dom": {
        this.unacknowledged = this.unacknowledged.filter(([, sequence]) => sequence > frame.acknowledged);
        if (frame.snapshot !== undefined && frame.snapshot !== null) this.snapshot = frame.snapshot;
        if (frame.sealed) this.sealed = frame.sealed;
        applySheet({ entries: () => frame.rules || [] });
        const element = frame.element;
        this.masked ||= hasSecret(element);
        if (this.tree === null) {
          // The server's markup is the session's first tree unless the
          // session started from somewhere else.
          if (mismatch(this.root, element)) this.replace(create(element));
          else fillSecrets(this.root, element);
        } else {
          const root = patch(this.root, this.tree, element);
          if (root !== this.root) this.replace(root, false);
        }
        this.tree = element;
        this.frames++;
        // A patch may have replaced a watched element.
        this.observe();
        document.dispatchEvent(new CustomEvent("rn:live", { detail: { island: this.index, frames: this.frames } }));
        break;
      }
      case "shortcuts":
        this.shortcuts = frame.keys || [];
        break;
      case "drain":
        // The session and secret stay: the sealed state opens only with them.
        if (frame.sealed) this.sealed = frame.sealed;
        this.unacknowledged = this.unacknowledged.filter(([, sequence]) => sequence > frame.acknowledged);
        if (frame.to) this.spec.url = frame.to;
        this.socket?.close();
        this.socket = null;
        setTimeout(() => this.connect(), frame.after_ms || 0);
        break;
      default:
        break;
    }
  }

  replace(node, swap = true) {
    node.setAttribute("data-rn-i", String(this.index));
    if (swap) this.root.replaceWith(node);
    this.root = node;
  }

  /// Watches the elements of the nodes the session reads the size of.
  observe() {
    if (typeof ResizeObserver === "undefined") return;
    if (!this.resizer) this.resizer = new ResizeObserver(() => this.reportHost());
    this.resizer.disconnect();
    for (const key of this.watched || []) {
      const element = document.getElementById(this.scope + key);
      if (element) this.resizer.observe(element);
    }
    this.reportHost();
  }

  /// Sends the page's host facts — the viewport, the safe area, the
  /// watched nodes' sizes, and which node has the focus — once per frame,
  /// and only when they changed; again to each session it is welcomed to,
  /// whose tree may be a new one.
  reportHost() {
    if (this.hostScheduled || typeof requestAnimationFrame === "undefined") return;
    this.hostScheduled = true;
    requestAnimationFrame(() => {
      this.hostScheduled = false;
      if (!this.socket || this.socket.readyState !== 1) return;
      if (!this.safeProbe) {
        const probe = document.createElement("div");
        probe.setAttribute("aria-hidden", "true");
        probe.style.cssText = "position:fixed;visibility:hidden;pointer-events:none;padding:env(safe-area-inset-top,0px) env(safe-area-inset-right,0px) env(safe-area-inset-bottom,0px) env(safe-area-inset-left,0px)";
        document.body.appendChild(probe);
        this.safeProbe = probe;
      }
      const inset = getComputedStyle(this.safeProbe);
      const px = (value) => Math.round(parseFloat(value) || 0);
      const [left, right] = [px(inset.paddingLeft), px(inset.paddingRight)];
      const rtl = getComputedStyle(this.root).direction === "rtl";
      const sizes = (this.watched || []).flatMap((key) => {
        const element = document.getElementById(this.scope + key);
        if (!element) return [];
        const box = element.getBoundingClientRect();
        return [[key, Math.round(box.width), Math.round(box.height)]];
      });
      const facts = {
        viewport: [Math.round(innerWidth), Math.round(innerHeight)],
        safe_area: [px(inset.paddingTop), rtl ? left : right, px(inset.paddingBottom), rtl ? right : left],
        sizes,
        focused: this.keyOf(document.activeElement)?.key ?? null,
      };
      const text = JSON.stringify(facts);
      if (text === this.lastHost) return;
      this.lastHost = text;
      this.socket.send(JSON.stringify({ frame: "host", ...facts }));
    });
  }

  send(event) {
    const sequence = ++this.sequence;
    // A text change carries the whole text: one right after another for the
    // same input replaces it in the resend queue, which so stays short.
    const last = this.unacknowledged[this.unacknowledged.length - 1];
    if (last && event.event === "text_changed" && last[0].event === "text_changed" && last[0].target === event.target) this.unacknowledged.pop();
    this.unacknowledged.push([event, sequence]);
    if (this.socket && this.socket.readyState === 1) this.socket.send(JSON.stringify({ frame: "event", event, sequence }));
  }

  keyOf(target) {
    for (let node = target; node && node !== this.root.parentNode; node = node.parentNode) {
      if (node.nodeType === 1 && node.id && node.id.startsWith(this.scope)) return { key: node.id.slice(this.scope.length), element: node };
    }
    return null;
  }

  listen() {
    const on = (type, handler) => document.addEventListener(type, (event) => {
      if (this.root.contains(event.target)) handler(event);
    }, { signal: this.listening.signal });
    // A virtual element (a chart's bar) that declares actions: assistive
    // technology activating it sends the action it asks for.
    const act = (element, preferred) => {
      const declared = (element.getAttribute("data-actions") || "").split(" ");
      const action = preferred.find((name) => declared.includes(name));
      const name = element.getAttribute("data-element") || "";
      const at = name.lastIndexOf("~");
      if (!action || at < 0) return false;
      this.send({ event: "accessibility_action", target: name.slice(0, at), element: name.slice(at + 1), action });
      return true;
    };
    const virtualOf = (target) => {
      const element = target && target.closest ? target.closest("[data-element][data-actions]") : null;
      return element && this.root.contains(element) ? element : null;
    };
    const activate = (element) => act(element, ["invoke", "toggle", "select", element.getAttribute("aria-expanded") === "true" ? "collapse" : "expand"]);
    on("click", (event) => {
      const virtual = virtualOf(event.target);
      if (virtual) { activate(virtual); return; }
      const found = this.keyOf(event.target);
      if (!found) return;
      const name = found.element.localName;
      if (name === "input" || name === "select" || name === "textarea") return;
      if (name === "a" && found.element.getAttribute("href") === "#") event.preventDefault();
      this.send({ event: "click", target: found.key });
    });
    // A key the session's commands answer: kept from the browser's own
    // default (Ctrl+S saving the page) and routed to the command on the
    // server, from the focused node.
    on("keydown", (event) => {
      const key = keyCode(event);
      const modifiers = { shift: event.shiftKey, ctrl: event.ctrlKey, alt: event.altKey, meta: event.metaKey };
      const sameKey = (a, b) => JSON.stringify(a).toLowerCase() === JSON.stringify(b).toLowerCase();
      const sameModifiers = (m) => ["shift", "ctrl", "alt", "meta"].every((name) => Boolean(m[name]) === modifiers[name]);
      if ((this.shortcuts || []).some(([k, m]) => sameKey(k, key) && sameModifiers(m))) {
        event.preventDefault();
        const found = this.keyOf(event.target);
        this.send({ event: "key_down", target: found ? found.key : null, key, modifiers });
      }
    });
    on("keydown", (event) => {
      const virtual = virtualOf(event.target);
      if (!virtual) return;
      const handled = event.key === "Enter" || event.key === " " ? activate(virtual)
        : event.key === "ArrowUp" || event.key === "ArrowRight" ? act(virtual, ["increment"])
        : event.key === "ArrowDown" || event.key === "ArrowLeft" ? act(virtual, ["decrement"])
        : false;
      if (handled) event.preventDefault();
    });
    on("input", (event) => {
      const found = this.keyOf(event.target);
      if (!found) return;
      const element = found.element;
      if (element.type === "range" || element.type === "number") {
        if (/^-?\d+$/.test(element.value)) this.send({ event: "value_changed", target: found.key, value: Number(element.value) });
      } else if (element.localName === "textarea" || element.localName === "input") {
        this.send({ event: "text_changed", target: found.key, value: element.value });
      }
    });
    on("change", (event) => {
      const found = this.keyOf(event.target);
      if (found && found.element.type === "checkbox") this.send({ event: "toggled", target: found.key, on: found.element.checked });
    });
    addEventListener("resize", () => this.reportHost(), { signal: this.listening.signal });
    on("focusin", () => this.reportHost());
    on("focusout", () => this.reportHost());
    const ranges = new Map();
    document.addEventListener("scroll", (event) => {
      const list = event.target;
      if (!list || list.nodeType !== 1 || !this.root.contains(list) || !list.hasAttribute("data-vlist")) return;
      const found = this.keyOf(list);
      const range = found && visibleRange(list);
      if (!range) return;
      const last = ranges.get(found.key);
      if (last && last.first === range.first && last.last_exclusive === range.last_exclusive) return;
      ranges.set(found.key, range);
      this.send({ event: "visible_range_changed", target: found.key, first: range.first, last_exclusive: range.last_exclusive });
    }, { capture: true, passive: true, signal: this.listening.signal });
  }

  /// `Auto` mode: the client module takes over from the session's last
  /// state, and the connection closes.
  async handoff() {
    if (!this.spec.m || this.closed) return;
    const runtime = await import(import.meta.url);
    // A browser remembers a module that failed to load under its URL: a
    // retry asks under another.
    const attempt = this.attempts = (this.attempts ?? 0) + 1;
    const loaded = await import(attempt === 1 ? this.spec.m : `${this.spec.m}?retry=${attempt}`);
    const module = loaded.default(runtime, this.spec.fns ?? {});
    this.closed = true;
    this.listening.abort();
    this.socket?.close();
    const island = new Island(this.index, module, this.snapshot, this.root, this.flow);
    island.masked = this.masked;
    islands[this.index] = island;
    island.attach();
    document.dispatchEvent(new CustomEvent("rn:handoff", { detail: { island: this.index } }));
  }
}

// ------------------------------------------- WebAssembly subtrees (A, F) ----

const utf8 = { encoder: new TextEncoder(), decoder: new TextDecoder() };

/// `response`'s body, refused past `limit` bytes without buffering the rest
/// (L3-F36): a `Content-Length` over it fails at once, and otherwise the
/// stream is read with a running total and cancelled once it passes.
export async function readLimited(response, limit) {
  const tooLarge = () => new Error(`the response is larger than the request's limit of ${limit} bytes`);
  if (limit === undefined || limit === null) return new Uint8Array(await response.arrayBuffer());
  if (Number(response.headers.get("content-length")) > limit) {
    if (response.body) await response.body.cancel().catch(() => {});
    throw tooLarge();
  }
  if (!response.body) return new Uint8Array(0);
  const reader = response.body.getReader();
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
async function serviceRequest(request) {
  const failed = (error) => ({ error: errorOf(error) });
  try {
    switch (request.kind) {
      case "fetch": {
        const target = new URL(request.url, typeof location !== "undefined" ? location.href : self.location.href);
        const headers = Object.fromEntries(request.headers || []);
        const origin = typeof location !== "undefined" ? location.origin : self.location.origin;
        if (target.origin === origin && request.method !== "GET" && request.method !== "HEAD") {
          const token = typeof document !== "undefined" ? csrfToken() : null;
          if (token) headers["x-csrf-token"] = token;
        }
        const body = request.method === "GET" || request.method === "HEAD" ? undefined : request.body;
        // The request's limits (L3-F36): one deadline, a body cap, and
        // whether redirects are followed (the browser's own limit is 20;
        // with "manual" the answer is the opaque redirect: status 0).
        const signal = request.timeout ? AbortSignal.timeout(Math.min(request.timeout, 2147483647)) : undefined;
        const response = await fetch(target, { method: request.method, headers, body, credentials: "same-origin", signal, redirect: request.redirect || "follow" });
        const bytes = await readLimited(response, request.limit);
        return { status: response.status, headers: [...response.headers], body: utf8.decoder.decode(bytes) };
      }
      case "storage_get": return { value: localStorage.getItem(`rn:w:${request.key}`) };
      case "storage_set": localStorage.setItem(`rn:w:${request.key}`, request.value); return {};
      case "storage_remove": localStorage.removeItem(`rn:w:${request.key}`); return {};
      case "clipboard_read": return { text: await navigator.clipboard.readText() };
      case "clipboard_write": await navigator.clipboard.writeText(request.text); return {};
      default: return { error: `no such service: ${request.kind}` };
    }
  } catch (error) {
    return failed(error);
  }
}

/// Loads a subtree's module and wraps its exports; `wake(delay)` is called
/// when the module asks to be pumped.
export async function loadSubtree(url, wake) {
  let exports = null;
  const read = (pointer, length) => utf8.decoder.decode(new Uint8Array(exports.memory.buffer, pointer, length));
  const write = (value) => {
    const bytes = utf8.encoder.encode(JSON.stringify(value));
    const pointer = exports.rn_alloc(bytes.length);
    new Uint8Array(exports.memory.buffer, pointer, bytes.length).set(bytes);
    return bytes.length;
  };
  const imports = {
    rn: {
      rn_now: () => performance.now(),
      rn_wake: (delay) => wake(delay),
      rn_log: (pointer, length) => console.error(`rn: ${read(pointer, length)}`),
      // Answered later, never from inside the call: the module is not
      // re-entered while it waits.
      rn_request: (id, pointer, length) => {
        const request = JSON.parse(read(pointer, length));
        serviceRequest(request).then((answer) => { exports.rn_complete(id, write(answer)); wake(0); });
      },
    },
  };
  const response = await fetch(url);
  if (!response.ok) throw new Error(`the module ${url} did not load (${response.status})`);
  const { instance } = WebAssembly.instantiateStreaming && (response.headers.get("content-type") || "").includes("application/wasm")
    ? await WebAssembly.instantiateStreaming(response, imports)
    : await WebAssembly.instantiate(await response.arrayBuffer(), imports);
  exports = instance.exports;
  return {
    init: (component, props, scope, flow) => exports.rn_init(write({ component, props, scope, flow })) === 1,
    dispatch: (event) => exports.rn_dispatch(write(event)),
    // `resumed`: this pump is the one the module's resume asked for
    // (`rn_wake` with a negative delay), so it may ask for the next (R2).
    pump: (resumed) => exports.rn_pump(resumed ? 1 : 0) === 1,
    deadline: () => exports.rn_deadline(),
    // The view is written first; only then is the buffer's address known.
    view: () => { const length = exports.rn_view(); return JSON.parse(read(exports.rn_out(), length)); },
  };
}

/// Runs `run` as a task of its own: after the input and rendering already
/// queued, where a microtask would run before them, and without the clamp
/// a chain of zero timeouts gets (L3-F22, M6).
export const macrotask = (() => {
  const queue = [];
  let channel = null;
  return (run) => {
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

/// A WebAssembly subtree on the page's main thread. Its logic is the
/// module's: events go in, and each render asks for its view.
export class WasmIsland extends Island {
  constructor(spec, root) {
    super(spec.i, { name: spec.component }, spec.s, root, spec.flow ?? { t: "root" });
    this.spec = spec;
    this.subtree = null;
    this.timer = null;
    this.latest = null;
    // The module's resume has run and the next render's pump reports it.
    this.resumed = false;
  }

  async load() {
    this.subtree = await loadSubtree(this.spec.m, (delay) => this.wake(delay));
    if (!this.subtree.init(this.spec.component, this.spec.s, this.scope, this.flow)) {
      throw new Error(`the module has no component ${this.spec.component}`);
    }
    this.subtree.pump(false);
    this.attach();
  }

  /// `delay` > 0: after that long; 0: once the current job ends; < 0: as a
  /// task of its own, behind the input and rendering already queued — how
  /// the subtree goes on after a pass that left tasks ready (L3-F22). The
  /// module keeps one such resume outstanding until a pump reports it run
  /// (R2), so these never pile up behind each other.
  wake(delay) {
    if (delay > 0) setTimeout(() => this.schedule(), delay);
    else if (delay < 0) macrotask(() => { this.resumed = true; this.schedule(); });
    else this.schedule();
  }

  realize() {
    const { element, rules } = this.latest ?? this.subtree.view();
    this.latest = null;
    applySheet({ entries: () => rules || [] });
    return element;
  }

  dispatch(event) {
    if (this.failed) return;
    try { this.subtree.dispatch(event); } catch (error) { this.failed = error; console.error("rn: WebAssembly subtree failed", error); return; }
    this.schedule();
  }

  render() {
    const resumed = this.resumed;
    this.resumed = false;
    this.subtree.pump(resumed);
    super.render();
    const delay = this.subtree.deadline();
    clearTimeout(this.timer);
    if (delay >= 0) this.timer = setTimeout(() => this.schedule(), Math.max(0, delay));
  }
}

/// A WebAssembly subtree in a Web Worker: the page keeps its DOM and
/// events, the worker its logic.
export class WorkerIsland extends WasmIsland {
  load() {
    return new Promise((resolve, reject) => {
      this.worker = new Worker(this.spec.worker, { type: "module" });
      this.worker.onerror = (error) => reject(error);
      this.sent = 0;
      this.worker.onmessage = (message) => {
        const data = message.data;
        if (data.type === "error") { reject(new Error(data.message)); return; }
        // A view from before the latest event would undo what the person
        // just did (a character typed): only the answer to the latest
        // counts.
        if (data.seen < this.sent) return;
        this.latest = data.view;
        if (!this.tree) { this.attach(); resolve(); } else this.schedule();
      };
      this.worker.postMessage({ type: "init", url: new URL(this.spec.m, location.href).href, component: this.spec.component, props: this.spec.s, scope: this.scope, flow: this.flow });
    });
  }

  dispatch(event) { this.worker.postMessage({ type: "event", event, sequence: ++this.sent }); }

  render() {
    if (!this.latest) return;
    Island.prototype.render.call(this);
  }
}

/// A Web Worker's side of a `WorkerIsland` (the worker script calls it).
export function wasmWorker() {
  let subtree = null;
  let timer = null;
  let seen = 0;
  let woken = false;
  // `resumed`: the pump the module's resume asked for, reported so it may
  // ask for the next (R2).
  const tick = (resumed) => {
    subtree.pump(resumed);
    self.postMessage({ type: "view", view: subtree.view(), seen });
    const delay = subtree.deadline();
    clearTimeout(timer);
    if (delay >= 0) timer = setTimeout(() => tick(false), Math.max(0, delay));
  };
  // A resume (negative delay) is a task of its own and at most one is
  // outstanding; immediate wakes coalesce into the next tick. A delayed
  // wake has its own timer, so it never swallows an immediate one (S11).
  const wake = (delay) => {
    if (delay < 0) { macrotask(() => tick(true)); return; }
    if (delay > 0) { setTimeout(() => tick(false), delay); return; }
    if (woken) return;
    woken = true;
    setTimeout(() => { woken = false; tick(false); }, 0);
  };
  self.onmessage = async (message) => {
    const data = message.data;
    try {
      if (data.type === "init") {
        subtree = await loadSubtree(data.url, wake);
        if (!subtree.init(data.component, data.props, data.scope, data.flow)) throw new Error(`the module has no component ${data.component}`);
        tick(false);
      } else if (data.type === "event" && subtree) {
        seen = data.sequence;
        subtree.dispatch(data.event);
        tick(false);
      }
    } catch (error) {
      self.postMessage({ type: "error", message: errorOf(error) });
    }
  };
}
/// Attaches every island the page declares; `restored` holds island states
/// to start from instead of the page's (a page returned to).
export async function start(restored = null) {
  const data = document.getElementById("rn-data");
  if (!data) return;
  const page = JSON.parse(data.textContent);
  Object.assign(config, page.config || {});
  forgetOtherOwners();
  census.created += document.querySelectorAll("[data-rn-i] [id], [data-rn-i][id]").length;
  // Generated modules receive this runtime's own namespace.
  const runtime = await import(import.meta.url);
  navigation();
  serviceWorker();
  development();
  if (restored === null && history.state && history.state.rn && (arrivedByHistory() || restoring(history.state.rn))) {
    const saved = savedEntry(history.state.rn);
    if (saved) restored = saved.states;
  }
  await Promise.all((page.islands || []).map(async (spec) => {
    const root = document.querySelector(`[data-rn-i="${spec.i}"]`);
    if (!root) return;
    if (spec.kind === "client") {
      const loaded = await import(spec.m);
      const module = loaded.default(runtime, spec.fns ?? {});
      let state = spec.s;
      if (spec.persist) {
        try { const kept = localStorage.getItem(persistKey(spec.name)); if (kept !== null) state = JSON.parse(kept); } catch (_) { /* storage refused */ }
      }
      if (restored && restored[spec.i] !== undefined) state = restored[spec.i];
      const island = new Island(spec.i, module, state, root, spec.flow ?? { t: "root" });
      island.persist = spec.persist ? persistKey(spec.name) : null;
      islands[spec.i] = island;
      island.attach(Boolean(spec.fresh) || state !== spec.s);
    } else if (spec.kind === "live") {
      const island = new LiveIsland(spec, root);
      islands[spec.i] = island;
      island.listen();
      island.connect();
      if (spec.m) {
        const handoff = (delay) => island.handoff().catch((error) => {
          console.error("rn: the client module did not load; the subtree stays on the server", error);
          if (delay <= 30000) setTimeout(() => handoff(delay * 2), delay);
        });
        handoff(2000);
      }
    } else if (spec.kind === "wasm") {
      // Loaded only here: a page with no WebAssembly subtree never fetches
      // a module.
      const island = spec.worker ? new WorkerIsland(spec, root) : new WasmIsland(spec, root);
      islands[spec.i] = island;
      await island.load().catch((error) => console.error("rn: the WebAssembly subtree did not start", error));
    } else if (extraIslands[spec.kind]) {
      islands[spec.i] = await extraIslands[spec.kind](spec, root, runtime);
    }
  }));
  document.documentElement.setAttribute("data-rn-ready", "");
  document.dispatchEvent(new CustomEvent("rn:ready"));
}

/// Island kinds other runtime modules add (WebAssembly subtrees).
export const extraIslands = {};

// ------------------------------------------------ navigation (G) ----

let navigating = false;
const adopted = new Set();
// The history entry the page on screen belongs to (`history.state` has
// already moved on when `popstate` fires).
let current = null;

function arrivedByHistory() {
  const entries = typeof performance !== "undefined" && performance.getEntriesByType ? performance.getEntriesByType("navigation") : [];
  return entries.length > 0 && entries[0].type === "back_forward";
}

function newEntry() {
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}

function savedEntry(id) {
  try { return JSON.parse(sessionStorage.getItem(`rn:entry:${id}`) || "null"); } catch (_) { return null; }
}

/// Keeps what the islands of the page being left hold, for a return to it.
function saveEntry() {
  const id = current;
  if (!id) return;
  const states = {};
  // A WebAssembly subtree's state is the module's own; it starts again, as
  // does an island whose state may hold a password.
  islands.forEach((island, index) => { if (island instanceof Island && !(island instanceof WasmIsland) && !island.masked) states[index] = island.state; });
  try { sessionStorage.setItem(`rn:entry:${id}`, JSON.stringify({ states, scroll: [scrollX, scrollY] })); } catch (_) { /* storage refused */ }
}

function teardown() {
  for (const island of islands) {
    if (!island) continue;
    island.listening?.abort();
    if (island instanceof LiveIsland) { island.closed = true; island.socket?.close(); }
  }
  islands.length = 0;
}

/// Where a persistent island named `name` keeps its state: per owner (who
/// is signed in, as the server names it), so the next person on a shared
/// browser starts afresh (`L7-F9`).
function persistKey(name) {
  return config.owner ? `rn:persist:${config.owner}:${name}` : `rn:persist:${name}`;
}

/// Removes the kept island state of other owners, and the state kept
/// before it was kept per owner (`rn:persist:<name>`): it belongs to
/// whoever used the browser before, and is never read again.
function forgetOtherOwners() {
  if (!config.owner) return;
  try {
    const mine = `rn:persist:${config.owner}:`;
    const stale = [];
    for (let index = 0; index < localStorage.length; index++) {
      const key = localStorage.key(index);
      if (key && key.startsWith("rn:persist:") && !key.startsWith(mine)) stale.push(key);
    }
    for (const key of stale) localStorage.removeItem(key);
  } catch (_) { /* storage refused */ }
}

/// A stylesheet from another document, through the CSS object model: the
/// page's policy allows it with no nonce.
function adoptCss(text) {
  if (adopted.has(text) || typeof CSSStyleSheet === "undefined") return;
  adopted.add(text);
  const sheet = new CSSStyleSheet();
  sheet.replaceSync(text);
  document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
}

/// The stylesheets of the page client navigation showed last, by text: the
/// next navigation replaces them with its page's, so an earlier page's rules
/// never apply to a later one (`L7-F9`).
const pageSheets = new Map();

function adoptPageCss(texts) {
  if (typeof CSSStyleSheet === "undefined") return;
  const keep = new Set(texts);
  const stale = new Set();
  for (const [text, sheet] of pageSheets) if (!keep.has(text)) { stale.add(sheet); pageSheets.delete(text); }
  const added = [];
  for (const text of keep) {
    if (pageSheets.has(text)) continue;
    const sheet = new CSSStyleSheet();
    sheet.replaceSync(text);
    pageSheets.set(text, sheet);
    added.push(sheet);
  }
  document.adoptedStyleSheets = [...document.adoptedStyleSheets.filter((sheet) => !stale.has(sheet)), ...added];
}

const HEAD_KEYED = ['meta[name="description"]', 'meta[property^="og:"]', 'meta[name^="twitter:"]', 'link[rel="canonical"]', 'link[rel="alternate"]', 'script[type="application/ld+json"]'];

/// Client-side navigation: the next page's document replaces this one's
/// body and head metadata, and its islands attach, while the runtime and
/// its modules stay loaded. Anything else — another origin, a download, a
/// failure — is an ordinary navigation.
export async function go(url, push = true) {
  // `fx.navigate` carries application data: a `javascript:` address must
  // not reach `location.assign` (L7-F1).
  if (safeUrl(url) === null) return;
  const target = new URL(url, location.href);
  if (target.origin !== location.origin) { location.assign(target.href); return; }
  let response;
  try {
    const early = prefetched.get(target.href);
    prefetched.delete(target.href);
    response = (early && await early) || await fetch(target.href, { headers: { accept: "text/html" }, credentials: "same-origin" });
  } catch (_) {
    location.assign(target.href);
    return;
  }
  if (!(response.headers.get("content-type") || "").includes("text/html")) { location.assign(target.href); return; }
  const next = new DOMParser().parseFromString(await response.text(), "text/html");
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
  document.title = next.title;
  for (const selector of HEAD_KEYED) {
    document.head.querySelectorAll(selector).forEach((node) => node.remove());
    next.head.querySelectorAll(selector).forEach((node) => document.head.appendChild(document.importNode(node, true)));
  }
  for (const name of ["lang", "dir"]) {
    const value = next.documentElement.getAttribute(name);
    if (value === null) document.documentElement.removeAttribute(name); else document.documentElement.setAttribute(name, value);
  }
  const address = response.redirected ? response.url : target.href;
  if (push) history.pushState({ rn: newEntry() }, "", address);
  current = history.state && history.state.rn;
  document.body.replaceWith(document.importNode(next.body, true));
  const saved = push ? null : savedEntry(history.state && history.state.rn);
  await start(saved ? saved.states : null);
  if (saved) scrollTo(saved.scroll[0], saved.scroll[1]);
  else if (target.hash) document.getElementById(decodeURIComponent(target.hash.slice(1)))?.scrollIntoView();
  else if (push) scrollTo(0, 0);
  document.dispatchEvent(new CustomEvent("rn:navigated", { detail: { url: address } }));
}

// Prefetching (`C42-3`): a same-origin link is fetched ahead when the
// pointer rests on it or it scrolls into view — at most a few per page, and
// never when the person asked to save data.
const prefetched = new Map();
const PREFETCH_LIMIT = 6;
let prefetches = 0;
let observer = null;

function prefetch(link) {
  if (!link || !link.href || link.target || link.hasAttribute("download")) return;
  if (navigator.connection && navigator.connection.saveData) return;
  const url = new URL(link.href, location.href);
  url.hash = "";
  if (url.origin !== location.origin || url.href === new URL(location.href).href || prefetched.has(url.href) || prefetches >= PREFETCH_LIMIT) return;
  prefetches++;
  prefetched.set(url.href, fetch(url.href, { headers: { accept: "text/html" }, credentials: "same-origin" }).catch(() => null));
  document.dispatchEvent(new CustomEvent("rn:prefetch", { detail: { url: url.href } }));
}

function watchLinks() {
  if (typeof IntersectionObserver === "undefined") return;
  observer?.disconnect();
  observer = new IntersectionObserver((entries) => {
    for (const entry of entries) if (entry.isIntersecting) { prefetch(entry.target); observer.unobserve(entry.target); }
  });
  for (const link of document.querySelectorAll("a[href]")) if (!link.getAttribute("href").startsWith("#")) observer.observe(link);
}

/// Installs navigation once: links and `fx.navigate` stay in the page,
/// back and forward restore each page with its islands' state, and the
/// islands hear when the page is hidden and shown again.
function navigation() {
  if (navigating) return;
  navigating = true;
  if (!history.state || !history.state.rn) history.replaceState({ ...(history.state || {}), rn: newEntry() }, "");
  current = history.state.rn;
  setNavigate((url) => { go(url, true); });
  document.addEventListener("click", (event) => {
    if (event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    const link = event.target.closest ? event.target.closest("a[href]") : null;
    if (!link || link.target || link.hasAttribute("download")) return;
    const href = link.getAttribute("href");
    if (!href || href.startsWith("#")) return;
    const url = new URL(link.href, location.href);
    if (url.origin !== location.origin) return;
    event.preventDefault();
    go(url.href, true);
  });
  window.addEventListener("popstate", (event) => { if (event.state && event.state.rn) go(location.href, false); });
  document.addEventListener("pointerover", (event) => { if (event.target.closest) prefetch(event.target.closest("a[href]")); });
  document.addEventListener("rn:ready", watchLinks);
  window.addEventListener("pagehide", saveEntry);
  document.addEventListener("visibilitychange", () => {
    const value = document.visibilityState === "hidden" ? "Suspending" : "Resuming";
    for (const island of islands) if (island instanceof Island) island.dispatch({ type: "Lifecycle", value });
  });
}

// ---------------------------------------------- custom elements (C43) ----

let elements = 0;

function attributeName(field) {
  return field.replace(/_/g, "-");
}

function parseAttribute(value, like) {
  if (typeof like === "number") return value === null ? like : Number(value);
  if (typeof like === "boolean") return value !== null && value !== "false";
  if (typeof like === "string") return value ?? "";
  try { return value === null ? like : JSON.parse(value); } catch (_) { return like; }
}

/// Defines `<tag>` over a client component: its state's fields are the
/// element's attributes (kebab-case) and properties, its published values
/// (`fx.publish`) are DOM events on it, and it renders in light DOM, so
/// labels and `aria-*` references keep working across it.
export async function defineElement(tag, make, initial, fns = {}, css = "") {
  const runtime = await import(import.meta.url);
  if (css) adoptCss(css);
  const module = make(runtime, fns);
  const fields = Object.keys(initial);
  class RustNativeElement extends HTMLElement {
    static get observedAttributes() { return fields.map(attributeName); }

    connectedCallback() {
      if (this.island) return;
      const state = clone(initial);
      for (const field of fields) {
        const value = this.getAttribute(attributeName(field));
        if (value !== null) state[field] = parseAttribute(value, initial[field]);
      }
      for (const field of fields) {
        // A property set before the element was defined.
        if (Object.prototype.hasOwnProperty.call(this, field)) { state[field] = this[field]; delete this[field]; }
      }
      const root = document.createElement("div");
      this.appendChild(root);
      const island = new Island(-1, module, state, root, { t: "root" });
      island.scope = `${tag}-${elements++}-`;
      island.element = this;
      this.island = island;
      island.attach(true);
    }

    attributeChangedCallback(name, old, value) {
      if (!this.island || old === value) return;
      const field = fields.find((candidate) => attributeName(candidate) === name);
      this.island.state[field] = parseAttribute(value, initial[field]);
      this.island.schedule();
    }
  }
  for (const field of fields) {
    Object.defineProperty(RustNativeElement.prototype, field, {
      get() { return this.island ? this.island.state[field] : undefined; },
      set(value) { if (this.island) { this.island.state[field] = value; this.island.schedule(); } },
      configurable: true,
    });
  }
  if (!customElements.get(tag)) customElements.define(tag, RustNativeElement);
}

// ------------------------------------------------ user metrics (C42) ----

const vitals = { lcp: null, cls: 0, inp: null, ready: null };
if (typeof PerformanceObserver !== "undefined" && typeof document !== "undefined") {
  const observe = (type, take, options = {}) => {
    try { new PerformanceObserver((list) => { for (const entry of list.getEntries()) take(entry); }).observe({ type, buffered: true, ...options }); } catch (_) { /* not measured here */ }
  };
  observe("largest-contentful-paint", (entry) => { vitals.lcp = entry.renderTime || entry.loadTime || entry.startTime; });
  observe("layout-shift", (entry) => { if (!entry.hadRecentInput) vitals.cls += entry.value; });
  observe("event", (entry) => { if (entry.interactionId) vitals.inp = Math.max(vitals.inp ?? 0, entry.duration); }, { durationThreshold: 16 });
  document.addEventListener("rn:ready", () => { vitals.ready ??= performance.now(); });
}

/// The page's user-centric metrics so far: largest contentful paint,
/// cumulative layout shift, interaction to next paint (all in
/// milliseconds but the shift), and when its islands were ready.
/// Changes theme tokens in place, as a theme or scheme change does on the
/// native backends: every element reading one restyles, none is re-rendered,
/// and nothing reloads. `tokens` maps a token name (`color-blue-500`) to its
/// new CSS value.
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
export async function inspect(request) {
  const kind = typeof request === "string" ? request : request && request.request;
  const elements = () => islands.filter(Boolean).flatMap((island) =>
    [...document.querySelectorAll(`[id^="${island.scope}"]`)].map((element) => [island, element]));
  switch (kind) {
    case "hello":
      return { version: 1, backend: "web", windows: [0] };
    case "realized":
      return elements().map(([island, element]) => {
        const box = element.getBoundingClientRect();
        const parent = element.parentElement ? element.parentElement.getBoundingClientRect() : { left: 0, top: 0 };
        const key = element.id.slice(island.scope.length);
        return {
          node: key,
          key,
          host_type: `<${element.localName}>`,
          handle: element.id,
          rect: [Math.round(box.left - parent.left), Math.round(box.top - parent.top), Math.round(box.width), Math.round(box.height)],
        };
      });
    case "lifetimes": {
      const live = elements().length;
      return { created: Math.max(census.created, live), destroyed: Math.max(0, census.created - live), live, recent: [] };
    }
    case "capabilities": {
      const table = await (await fetch(`${config.assets}inspect.json`)).json();
      const effects = await caps();
      const advertised = new Set(table.document);
      for (const [effect, name] of table.effects) if (effects.includes(effect)) advertised.add(name);
      return {
        backend: "web",
        advertised: [...advertised].sort(),
        refused: table.all.filter((name) => !advertised.has(name)).map((what) => ({ what, why: "this browser does not offer it, or the web backend does not realize it" })),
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

let developing = false;

/// Under `rustnative dev web`: a rebuild reloads the page with its islands'
/// state; a failed one shows its errors over the page until fixed.
function development() {
  if (!config.dev || developing || typeof EventSource === "undefined") return;
  developing = true;
  const events = new EventSource("/_rn/dev");
  let connected = false;
  events.addEventListener("ready", () => {
    // A reconnection after the server restarted means a new build.
    if (connected) reloadKeepingState();
    connected = true;
  });
  events.addEventListener("reload", reloadKeepingState);
  events.addEventListener("error", (event) => {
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

function reloadKeepingState() {
  saveEntry();
  try { sessionStorage.setItem("rn:restore", current); } catch (_) { /* the state starts again */ }
  location.reload();
}

// ----------------------------------------------------- offline (I) ----

let registration = null;
let updating = false;

/// Whether this load is the reload of an applied update, for entry `id`.
function restoring(id) {
  try {
    if (sessionStorage.getItem("rn:restore") !== id) return false;
    sessionStorage.removeItem("rn:restore");
    return true;
  } catch (_) {
    return false;
  }
}

/// Registers the application's service worker, announces a new build's
/// waiting worker (`rn:update`), and has the worker deliver calls queued
/// offline whenever the page is online.
function serviceWorker() {
  if (!config.sw || typeof navigator === "undefined" || !navigator.serviceWorker || registration) return;
  const announce = () => {
    document.documentElement.setAttribute("data-rn-update", "");
    document.dispatchEvent(new CustomEvent("rn:update"));
  };
  navigator.serviceWorker.register(config.sw, { scope: `${config.base}/` }).then((found) => {
    registration = found;
    if (found.waiting && navigator.serviceWorker.controller) announce();
    found.addEventListener("updatefound", () => {
      const next = found.installing;
      if (next) next.addEventListener("statechange", () => { if (next.state === "installed" && navigator.serviceWorker.controller) announce(); });
    });
  }, (error) => console.error("rn: the service worker did not register", error));
  navigator.serviceWorker.addEventListener("controllerchange", () => { if (updating) location.reload(); });
  // A call queued for an earlier build never runs: the worker tells the
  // open pages once (`rn:stale-calls`, its address and body in `detail`),
  // or, with none open, this page when it starts and asks for the queue
  // (below), so the page may tell the person. So too for a call that may or
  // may not have taken effect (`rn:unknown-calls`).
  navigator.serviceWorker.addEventListener("message", (event) => {
    const { type, url, body } = event.data ?? {};
    if (type === "rn:stale-calls" || type === "rn:unknown-calls") document.dispatchEvent(new CustomEvent(type, { detail: { url, body } }));
  });
  const replay = () => { if (navigator.serviceWorker.controller) navigator.serviceWorker.controller.postMessage("rn:replay"); };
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
  if (!registration || !registration.waiting) return false;
  updating = true;
  saveEntry();
  try { sessionStorage.setItem("rn:restore", current); } catch (_) { /* storage refused: the state starts again */ }
  registration.waiting.postMessage("rn:apply-update");
  return true;
}

if (typeof document !== "undefined" && document.getElementById("rn-data")) {
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", () => { start(); });
  else start();
}