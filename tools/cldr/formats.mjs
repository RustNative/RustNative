// Writes how CLDR's locales write numbers, money, times and dates:
//
//   node tools/cldr/formats.mjs            crates/rustnative-i18n/src/formats.txt
//   node tools/cldr/formats.mjs --samples  each locale's texts, for tests/formats.rs
//
// The data is Node's own (`Intl`, ICU's copy of CLDR), read through what it
// writes: nothing is downloaded. It refuses a Node with another CLDR than the
// one named here. The plural rules beside the table are of CLDR 49, read from
// CLDR's own file; no Node had that version yet when this was written.
import { readFileSync } from "node:fs";
import process from "node:process";

const CLDR = "48.0";
if (process.versions.cldr !== CLDR) {
  console.error(`this Node has CLDR ${process.versions.cldr}, and the table is of ${CLDR}`);
  process.exit(3);
}

const scripts = new Map(
  readFileSync(new URL("../../crates/rustnative-i18n/src/default-scripts.txt", import.meta.url), "utf8")
    .split("\n").filter(Boolean).map((line) => line.trim().split(" ")),
);

const parents = new Map(
  readFileSync(new URL("../../crates/rustnative-i18n/src/parent-locales.txt", import.meta.url), "utf8")
    .split("\n").filter(Boolean).map((line) => line.trim().split(" ")),
);

/** The tags that answer for `tag`, as `candidates` in the crate has them. */
function chain(tag) {
  const out = new Set();
  for (let next = tag; next;) {
    const groups = spellings(next);
    next = undefined;
    for (const group of groups) {
      for (const name of group) out.add(name);
      const parent = group.map((name) => parents.get(name)).find(Boolean);
      if (parent === "root") return [...out];
      if (parent && !out.has(parent)) {
        next = parent;
        break;
      }
    }
  }
  return [...out];
}

/** The names of `tag` itself, then those of its language in the same script,
 *  as `names` in the crate has them. */
function spellings(tag) {
  const [language, ...parts] = tag.split("-");
  const script = parts.find((part) => part.length === 4);
  const region = parts.find((part) => part.length < 4);
  const own = scripts.get(language);
  const implied = region && scripts.get(`${language}_${region}`);
  const wanted = script ?? implied;
  const itself = [tag];
  if (wanted && region) itself.push(`${language}-${wanted}-${region}`);
  if (region && (!wanted || (implied ?? own) === wanted)) itself.push(`${language}-${region}`);
  const general = wanted ? [`${language}-${wanted}`] : [];
  if (!wanted || wanted === own) general.push(language);
  return [itself, general];
}

/** `tags` with each after those that answer for it. */
function ordered(tags) {
  const length = new Map(tags.map((tag) => [tag, [chain(tag).length, tag.split("-").length]]));
  return [...tags].sort((a, b) => length.get(a)[0] - length.get(b)[0] || length.get(a)[1] - length.get(b)[1]);
}

/** Every locale the data has: a language, with a script, with a region. */
function locales() {
  const letters = [...Array(26)].map((_, at) => String.fromCharCode(65 + at));
  const named = (type) => new Intl.DisplayNames("en", { type, fallback: "none" });
  const [region, script] = [named("region"), named("script")];
  const regions = ["001", "150", "419"];
  const written = [];
  for (const a of letters) for (const b of letters) {
    if (region.of(a + b)) regions.push(a + b);
    for (const c of letters) for (const d of letters) {
      const code = a + (b + c + d).toLowerCase();
      if (script.of(code)) written.push(code);
    }
  }
  const has = (tag) => new Intl.NumberFormat(tag).resolvedOptions().locale === tag;
  const out = [];
  for (const language of scripts.keys()) {
    if (!/^[a-z]{2,3}$/.test(language)) continue;
    if (!Intl.NumberFormat.supportedLocalesOf(language).length) continue;
    out.push(language);
    for (const code of [undefined, ...written]) {
      const base = code ? `${language}-${code}` : language;
      if (code && has(base)) out.push(base);
      if (code && !has(base)) continue;
      out.push(...regions.map((code) => `${base}-${code}`).filter(has));
    }
  }
  return out;
}

const UTC = { timeZone: "UTC", calendar: "gregory" };
const at = (hour, minute, second) => new Date(Date.UTC(2026, 8, 4, hour, minute, second));
const money = (tag, currency) => new Intl.NumberFormat(tag, { style: "currency", currency });
const value = (parts, type) => parts.find((part) => part.type === type)?.value ?? "";
const NUMBER = new Set(["integer", "fraction", "group", "decimal"]);
/** `parts` with the number as `#`, and a currency's symbol as `¤`. */
const shape = (parts) =>
  parts.map((part) => (NUMBER.has(part.type) ? "#" : part.type === "currency" ? "¤" : part.value))
    .join("").replace(/#+/, "#");

/** The digit 0, the decimal and group signs, how many digits a group has (the
 *  last one, and those before it), how many must stand before the first group,
 *  and what stands before a negative number. */
function number(tag) {
  const format = new Intl.NumberFormat(tag, { minimumFractionDigits: 1 });
  const parts = format.formatToParts(-12345678.5);
  const minus = shape(parts);
  if (!minus.endsWith("#")) throw new Error(`${tag}: ${minus}`);
  const zero = value(new Intl.NumberFormat(tag).formatToParts(0), "integer");
  return [zero, value(parts, "decimal"), value(parts, "group"), ...groups(format), minus.slice(0, -1)];
}

/** How `format` groups digits: how many the last group has, and those before
 *  it, and how many digits must stand before the first group. */
function groups(format) {
  const counts = format.formatToParts(12345678).filter((part) => part.type === "integer").map((part) => [...part.value].length);
  return [counts.at(-1), counts.at(-2), format.formatToParts(1234).some((part) => part.type === "group") ? 1 : 2];
}

/** A percentage and a negative one, and how they group digits where numbers
 *  do so otherwise. */
function percent(tag) {
  const format = new Intl.NumberFormat(tag, { style: "percent" });
  const own = groups({ formatToParts: (value) => format.formatToParts(value / 100) });
  return [...[0.05, -0.05].map((share) => shape(format.formatToParts(share))), ...(own.join() === groups(new Intl.NumberFormat(tag)).join() ? [] : own)];
}

const CODES = Intl.supportedValuesOf("currency");
/** The currencies that CLDR writes without their fraction, as nobody pays it,
 *  and the digits ISO 4217 gives them. The crate goes by ISO (`minor_digits`):
 *  what an amount has is not rounded away. */
const ISO_DIGITS = Object.fromEntries([
  ..."AFN ALL COP HUF IDR IRR KPW LAK LBP MGA MMK PKR SLL SOS SYP YER".split(" ").map((code) => [code, 2]), ["IQD", 3],
]);
const SIGN_FIRST = /^\p{Sc}/u;
const SIGN_LAST = /\p{Sc}$/u;

/** `pattern` as `Formats::currency` has it for `symbol`: letters stand off
 *  from the number, where a sign does not. */
function spaced(pattern, symbol) {
  const after = SIGN_LAST.test(symbol) ? pattern : pattern.replace("¤#", "¤\u{a0}#");
  return SIGN_FIRST.test(symbol) ? after : after.replace("#¤", "#\u{a0}¤");
}

/** What `tag` writes for money: its patterns for an amount and a negative
 *  one, its decimal and group signs, how it groups digits, and then each
 *  currency that has patterns and signs of its own, with them. And the symbols, with
 *  the marks of direction that `Intl` counts to the text beside them. */
const MONEY = new Map();
function wallet(tag) {
  if (MONEY.has(tag)) return MONEY.get(tag);
  const written = CODES.map((code) => {
    const one = { minimumFractionDigits: 1, maximumFractionDigits: 1 };
    const format = new Intl.NumberFormat(tag, { style: "currency", currency: code, ...one });
    const [plus, minus] = [12345678.5, -5].map((sum) => format.formatToParts(sum));
    const signs = [value(plus, "decimal"), value(plus, "group")];
    return { code, symbol: value(plus, "currency"), patterns: [shape(plus), shape(minus)], signs };
  });
  const fits = ({ patterns, signs }, { symbol, patterns: own, signs: others }) => {
    if (signs.join("|") !== others.join("|")) return undefined;
    const [, before, after] = /([\u200e\u200f]*)¤([\u200e\u200f]*)/u.exec(own[0]);
    for (let left = 0; left <= before.length; left += 1) for (let right = 0; right <= after.length; right += 1) {
      const whole = before.slice(before.length - left) + symbol + after.slice(0, right);
      if (own.every((text, at) => spaced(patterns[at], whole).replace("¤", whole) === text.replace("¤", symbol))) return whole;
    }
    return undefined;
  };
  // The patterns that say what the most currencies have: a sign's, without
  // the space that letters get, where the locale has one.
  const kinds = [...new Map(written.map((one) => [[...one.patterns, ...one.signs].join("|"), one])).values()];
  const fit = kinds.map((kind) => written.filter((one) => fits(kind, one) !== undefined).length);
  const best = kinds[fit.indexOf(Math.max(...fit))];
  const symbols = new Map();
  const others = [];
  for (const one of written) {
    const whole = fits(best, one);
    symbols.set(one.code, whole ?? one.symbol);
    if (whole !== undefined) continue;
    if (one.patterns.some((text) => spaced(text, one.symbol) !== text)) throw new Error(`${tag}: ${one.code}`);
    others.push(one.code, ...one.patterns, ...one.signs);
  }
  const out = { cells: [...best.patterns, ...best.signs, ...groups(money(tag, "EUR")), ...others], symbols };
  MONEY.set(tag, out);
  return out;
}

/** An amount of money ([`wallet`]). */
const currency = (tag) => wallet(tag).cells;

const DIGITS = /^\p{Nd}+$/u;

/** The parts of a date as `Intl` writes it whole: with a plain space where
 *  CLDR has a narrow one, which the parts still have before Node 26. */
const dated = (format, date) =>
  format.formatToParts(date).map((part) => ({ ...part, value: part.value.replaceAll("\u{202f}", " ") }));

/** The names `Intl` gives the parts of a date, as fields. The digits a field
 *  has are counted in a date whose every field has one. */
function fields(format) {
  const width = (part, letter) => letter.repeat([...part.value].length);
  return dated(format, at(7, 5, 9)).map((part) => {
    switch (part.type) {
      case "literal":
      case "era":
        return part.value;
      case "year":
        return [...part.value].length === 2 ? "{yy}" : "{y}";
      case "month":
        return DIGITS.test(part.value) ? `{${width(part, "M")}}` : "{MMMM}";
      case "weekday":
        return "{EEEE}";
      case "day":
        return `{${width(part, "d")}}`;
      case "hour":
        return `{${width(part, format.resolvedOptions().hourCycle === "h23" ? "H" : "h")}}`;
      case "minute":
        return `{${width(part, "m")}}`;
      case "second":
        return `{${width(part, "s")}}`;
      case "dayPeriod":
        return "{a}";
      default:
        throw new Error(part.type);
    }
  }).join("");
}

/** A time, and the names of the parts of the day, each after the hour it
 *  begins at. */
function time(tag) {
  const format = new Intl.DateTimeFormat(tag, { ...UTC, timeStyle: "medium" });
  const names = [];
  let last = "";
  for (let hour = 0; hour < 24; hour += 1) {
    const name = value(dated(format, at(hour, 5, 9)), "dayPeriod");
    if (name !== last) names.push(hour + name);
    last = name;
  }
  return [fields(format), names.join(",")];
}

/** A date in numbers; none for Hawaiian, which writes the month in letters. */
function short(tag) {
  const format = new Intl.DateTimeFormat(tag, { ...UTC, dateStyle: "short" });
  return DIGITS.test(value(dated(format, at(0, 0, 0)), "month")) ? [fields(format)] : [""];
}

const FULL = { ...UTC, dateStyle: "full" };
/** A date with the day of the week and the month's name. */
const long = (tag) => [fields(new Intl.DateTimeFormat(tag, FULL))];

/** The names a long date has: the twelve months (none where they are
 *  numbers), and the days of the week from Sunday on. */
function names(tag) {
  const format = new Intl.DateTimeFormat(tag, FULL);
  const name = (month, day, type) => value(dated(format, new Date(Date.UTC(2026, month, day))), type);
  const months = [...Array(12)].map((_, month) => name(month, 4, "month"));
  const days = [...Array(7)].map((_, day) => name(8, 6 + day, "weekday"));
  return [months.some((month) => DIGITS.test(month)) ? [] : months, days].map((names) => {
    if (names.some((name) => name.includes(";"))) throw new Error(names.join());
    return names.join(";");
  });
}

const SECTIONS = { number, percent, currency, time, short, long, names };

/** `cells` as one text; none may hold what separates them. */
function row(cells) {
  for (const cell of cells) if (/[|\t\n]/.test(cell)) throw new Error(JSON.stringify(cells));
  return cells.join("|");
}

/** The lines that say `all` (a text for each tag): each text, and the tags
 *  that have it. A tag is left out where the first tag after it in its chain
 *  that is there says the same; two that stand for one another, as `zh-HK`
 *  and `zh-Hant-HK` do, are not both. */
function lines(all) {
  const there = new Map();
  const after = (tag) => there.get(chain(tag).slice(1).find((other) => there.has(other)));
  for (const tag of ordered([...all.keys()])) if (after(tag) !== all.get(tag)) there.set(tag, all.get(tag));
  for (const [tag, text] of all) if ((there.get(tag) ?? after(tag)) !== text) throw new Error(`${tag} is lost`);
  const out = new Map();
  for (const tag of all.keys()) if (there.has(tag)) out.set(all.get(tag), [...(out.get(all.get(tag)) ?? []), tag]);
  return [...out].map(([text, tags]) => `${text}\t${tags.join(" ")}\n`).join("");
}

/** The symbols: what most languages write for each currency under `root`,
 *  and for each tag only where it differs from that and the tags after it. */
function currencies(tags) {
  const all = new Map(tags.map((tag) => [tag, wallet(tag).symbols]));
  const root = new Map(CODES.map((code) => {
    const counts = new Map();
    for (const [tag, own] of all) if (!tag.includes("-")) counts.set(own.get(code), (counts.get(own.get(code)) ?? 0) + 1);
    return [code, [...counts].sort((a, b) => b[1] - a[1])[0][0]];
  }));
  const there = new Map([["root", new Map([...root].filter(([code, symbol]) => code !== symbol))]]);
  const says = (tags, code) => there.get(tags.find((tag) => there.get(tag)?.has(code)))?.get(code) ?? code;
  for (const tag of ordered(tags)) {
    const after = [...chain(tag).slice(1), "root"];
    const own = [...all.get(tag)].filter(([code, symbol]) => says(after, code) !== symbol);
    if (own.length) there.set(tag, new Map(own));
  }
  for (const [tag, own] of all) for (const [code, symbol] of own) {
    if (/[,|\t\n]/.test(symbol)) throw new Error(symbol);
    if (says([...chain(tag), "root"], code) !== symbol) throw new Error(`${tag}: ${code} is lost`);
  }
  const out = new Map();
  for (const tag of ["root", ...tags]) if (there.has(tag)) {
    const text = [...there.get(tag)].map(([code, symbol]) => code + symbol).join(",");
    out.set(text, [...(out.get(text) ?? []), tag]);
  }
  return [...out].map(([text, tags]) => `${text}\t${tags.join(" ")}\n`).join("");
}

const tags = locales();
if (process.argv[2] === "--samples") {
  // Texts `tests/formats.rs` compares, one line for a locale.
  for (const tag of tags) {
    const decimals = (digits) => new Intl.NumberFormat(tag, { minimumFractionDigits: digits, maximumFractionDigits: digits });
    const texts = [
      decimals(0).format(7), decimals(1).format(1234.5), decimals(2).format(-12345678.25),
      ...[0.05, -12.34].map((share) => new Intl.NumberFormat(tag, { style: "percent" }).format(share)),
      ...["USD", "EUR", "JPY", "CHF", "KWD", "XOF"].flatMap((code) => [1234.56, -1234567].map((sum) => money(tag, code).format(sum))),
      ...[0, 5, 12, 19].map((hour) => new Intl.DateTimeFormat(tag, { ...UTC, timeStyle: "medium" }).format(at(hour, 5, 9))),
      ...[new Date(Date.UTC(2026, 8, 4)), new Date(Date.UTC(1999, 11, 31))].map((day) =>
        (short(tag)[0] ? new Intl.DateTimeFormat(tag, { ...UTC, dateStyle: "short" }).format(day) : "")),
      ...[...Array(12)].map((_, month) =>
        new Intl.DateTimeFormat(tag, FULL).format(new Date(Date.UTC(2020 + month, month, 1 + 2 * month)))),
    ];
    // Every currency, where the place, the space and the symbol may differ.
    for (const code of CODES) {
      const digits = ISO_DIGITS[code];
      const format = new Intl.NumberFormat(tag, {
        style: "currency", currency: code, minimumFractionDigits: digits, maximumFractionDigits: digits,
      });
      texts.push(code + format.format(1234567.25), code + format.format(-1234567.25));
    }
    process.stdout.write(`${[tag, ...texts].join("\t")}\n`);
  }
} else {
  let out = `# How CLDR ${CLDR} writes numbers, money, times and dates. Written by\n# tools/cldr/formats.mjs, which says what each part is; not by hand.\n`;
  for (const [name, write] of Object.entries(SECTIONS)) out += `[${name}]\n${lines(new Map(tags.map((tag) => [tag, row(write(tag))])))}`;
  process.stdout.write(`${out}[symbols]\n${currencies(tags)}`);
}
