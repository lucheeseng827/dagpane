// ── charts: the frame ─────────────────────────────────────────────────────────────────
//
// A chart is one small table: a row for each place along x and a column for each series. The
// server shaped it and this page draws it. What every chart shares is in this file and is
// written against that table: numbers and dates in words, ticks, colours, the legend, the
// tooltip, the arrow keys, the spoken text, and the table a reader can ask for instead. The
// files after this one each add drawings to `CHARTS`, and a drawing only makes shapes.
//
// Names and labels are data. They reach the page as text nodes, never as markup, and a colour
// reaches it only through `ink`.
const NS = "http://www.w3.org/2000/svg";

// kind -> how it is drawn. Any entry may also be a function of the chart: see `kindSays`.
//   title    what the spoken summary calls it
//   draw     (c, g): put the marks in <g>, and say what each one is with `mark`
//   hues     what a colour stands for, so what the legend lists: "series", "rows", "one", "ramp"
//   columns  how wide its pane is, of 12, unless the app or the viewer chose
//   height   how tall its drawing is, unless the pane was given a height
// and, where the table does not say enough by itself:
//   swatch   "line" or "shape": what stands beside a name in the legend, in place of a square
//   beside   (c, i): words after the i-th name in the legend
//   rows     (c): how many things the arrow keys walk over
//   say      (c, at): what the tooltip says, in the shape `lines` returns
//   table    (c): { head: [words], rows: [[words]] }
//   sums     (c): a number for each row, which the spoken sentence is about in place of the series
//   summary  (c): the spoken sentence
//   place    (c, row): the words a row is found by again, where x is not enough
//   note     (c): a sentence under the chart, after what the server says was left out
const CHARTS = Object.create(null);

function kindSays(c, key, i) {
  const said = CHARTS[c.opt.kind][key];
  return typeof said === "function" ? said(c, i) : said;
}

// An SVG element. What follows the attributes is nodes, or text.
function sv(tag, attrs, ...kids) {
  const e = document.createElementNS(NS, tag);
  for (const [name, value] of Object.entries(attrs || {})) {
    if (value !== null && value !== undefined) e.setAttribute(name, value);
  }
  e.append(...kids.filter((k) => k !== null && k !== undefined));
  return e;
}

const px = (n) => Math.round(n * 100) / 100;
// How round the corners of a mark are, in every kind, where the mark is large enough for it.
const ROUND = 4;
const num = (v) => typeof v === "number" && isFinite(v);
// One at a time, because `Math.max(...list)` takes an argument for every number in the chart.
const most = (list, by = (v) => v) => list.reduce((m, v) => Math.max(m, by(v)), -Infinity);
const least = (list, by = (v) => v) => list.reduce((m, v) => Math.min(m, by(v)), Infinity);
// A key that takes one name or several is written back as it was: a string, or a list.
const listOf = (v) => (v === undefined || v === null ? [] : Array.isArray(v) ? v : [v]);
const ownEntry = (table, name) =>
  table && Object.prototype.hasOwnProperty.call(table, name) ? table[name] : undefined;

// ── numbers in words ──
//
// The rule is `metric_text` in the app crate, so a number reads the same in a chart as in a
// metric beside it. A test holds the two to one list of cases.

// `n` to so many decimals. `toFixed` rounds a tie up and the server rounds it to the even
// digit, so 0.125 would read 0.13 here and 0.12 there. Doubling is exact, so a tie is exactly
// an odd number of halves. An odd last digit is one more than an even one, and nothing is carried.
function fixed(n, places) {
  const text = n.toFixed(places), last = text.length - 1;
  const tie = Math.abs(n * Math.pow(2, places + 1)) % 2 === 1;
  return tie && "13579".includes(text[last]) ? text.slice(0, last) + (text[last] - 1) : text;
}

const UNITS = [[1e3, "K"], [1e6, "M"], [1e9, "B"], [1e12, "T"]];

// A number that is not negative in three figures and a unit, or null under 10,000: 9500 is no
// longer than 9.5K and says more.
function shortNumber(n) {
  if (n < 1e4) return null;
  let at = UNITS.length - 1;
  while (n < UNITS[at][0]) at -= 1;
  for (;;) {
    const x = n / UNITS[at][0];
    const text = fixed(x, x < 10 ? 2 : x < 100 ? 1 : 0);
    if (!text.startsWith("1000") || at + 1 === UNITS.length) return Number(text) + UNITS[at][1];
    at += 1;                          // 999,950 rounds to 1000K, and that is 1M
  }
}

// The digits of a number that is not negative: as many decimals as asked for, or a whole number
// whole, two places from 1 up, and three figures under 1.
function plainNumber(n, opt) {
  if (num(opt.decimals)) return fixed(n, opt.decimals);
  if (Number.isInteger(n)) return String(n);
  return n >= 1 ? fixed(n, 2) : String(Number(n.toPrecision(3)));
}

// A value as the tooltip, the table and a label write it.
function say(n, opt) {
  if (!num(n)) return "—";
  const size = Math.abs(n);
  const short = opt.format === "compact" ? shortNumber(size) : null;
  const plain = plainNumber(size, opt);
  const body = short || (opt.format === "plain" ? plain : grouped(plain));
  // -0.00 is zero, not a loss.
  return (n < 0 && /[1-9]/.test(body) ? "-" : "") + (opt.prefix || "") + body + (opt.suffix || "");
}

// The same in the few letters that there may be room for.
const inShort = (n, opt) => say(n, { ...opt, format: "compact", decimals: undefined });

// So many of a thing: "1 row", "1,204 rows".
const countOf = (n, word) => grouped(String(n)) + " " + word + (n === 1 ? "" : "s");

// A part of a whole in whole percents, and never rounded to none of it or to all of it. `p` is what
// it was rounded to, when that was settled among all the parts.
function shareOf(part, whole, p = Math.round((100 * part) / whole)) {
  if (!num(part) || !(whole > 0)) return "—";
  return part > 0 && p < 1 ? "<1%" : part < whole && p > 99 ? ">99%" : p + "%";
}

// A tick, where `t` is what `ticks` returned. One axis is written in one unit, with just enough
// decimals to tell two of its ticks apart: 589.0K and 589.5K, never 589K and 590K for both.
function tickText(n, t, opt) {
  const decimals = (size) => Math.max(0, -Math.floor(Math.log10(t.step / size) + 1e-9));
  const reach = Math.max(Math.abs(t.lo), Math.abs(t.hi));
  const [size, unit] = UNITS.filter(([s]) => reach >= 1e4 && reach < 1e15 && reach >= s && decimals(s) <= 2).pop() || [1, ""];
  const a = Math.abs(n) / size;
  // Under a millionth, and past a thousand trillion, the power says more than the digits do.
  const digits = Math.max(0, Math.floor(Math.log10(reach) + 1e-9) - Math.floor(Math.log10(t.step) + 1e-9));
  const body = n === 0 ? "0" : t.step < 1e-6 || reach >= 1e15 ? a.toExponential(digits) : grouped(a.toFixed(decimals(size)));
  return (n < 0 ? "-" : "") + (opt.prefix || "") + body + (n === 0 ? "" : unit) + (opt.suffix || "");
}

// ── dates in words ──
//
// A date arrives as days or seconds since 1970 and is written in the viewer's language, but
// always in UTC: it is the server's date, and nobody west of Greenwich may read it as the day
// before. Every date below is in seconds.
const DAY = 86400;
const DATE_SHAPES = {
  year: { year: "numeric" },
  month: { month: "short" },
  monthYear: { month: "short", year: "numeric" },
  day: { day: "numeric", month: "short" },
  date: { day: "numeric", month: "short", year: "numeric" },
  time: { hour: "2-digit", minute: "2-digit" },
  timeSeconds: { hour: "2-digit", minute: "2-digit", second: "2-digit" },
  moment: { day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit",
            timeZoneName: "short" },
  momentSeconds: { day: "numeric", month: "short", year: "numeric", hour: "2-digit", minute: "2-digit",
                   second: "2-digit", timeZoneName: "short" },
};
const dateFormats = new Map();
function dateText(seconds, shape) {
  if (!dateFormats.has(shape)) {
    dateFormats.set(shape, new Intl.DateTimeFormat(undefined, { timeZone: "UTC", ...DATE_SHAPES[shape] }));
  }
  return dateFormats.get(shape).format(seconds * 1000);
}
const dayText = (s) => dateText(s, "date");
const monthText = (s) => dateText(s, "monthYear");
const secondText = (s) => dateText(s, s % 60 ? "momentSeconds" : "moment");
const yearOf = (s) => new Date(s * 1000).getUTCFullYear();

// ── ticks ──

// Round numbers, 1, 2 or 5 times a power of ten apart, from at or below `lo` to at or above
// `hi`. When the two are equal the axis is widened around the value, and so it is when they are
// closer than a double can count between.
function ticks(lo, hi, want) {
  if (hi - lo <= Math.max(Math.abs(lo), Math.abs(hi)) * 1e-12) {
    const pad = Math.abs(lo) / 2 || 1;
    lo -= pad;
    hi += pad;
  }
  const rough = (hi - lo) / Math.max(1, want);
  const size = Math.pow(10, Math.floor(Math.log10(rough)));
  const step = size * [1, 2, 5, 10].find((m) => m * size >= rough * 0.7);
  const at = [];
  // Counted in steps, and trimmed to the digits a double holds: 0.3, not 0.30000000000000004.
  for (let i = Math.floor(lo / step + 1e-9); i <= Math.ceil(hi / step - 1e-9); i++) {
    at.push(Number((i * step).toPrecision(14)));
  }
  return { at, step, lo: at[0], hi: at[at.length - 1] };
}

const TIME_STEPS = [1, 5, 15, 30, 60, 300, 900, 1800, 3600, 3 * 3600, 6 * 3600, 12 * 3600,
                    DAY, 2 * DAY, 7 * DAY, 14 * DAY];
const MONTH_STEPS = [1, 3, 6, 12, 24, 60, 120, 240, 600, 1200];

// Moments a person would choose between two dates, about `want` of them, each with its words:
// [[seconds, "Aug 8"], …]. Months say their year once, and again when it changes; days say one only
// when it does change.
function timeTicks(lo, hi, want) {
  const rough = (hi - lo) / Math.max(1, want);
  const step = TIME_STEPS.find((s) => s >= rough * 0.8);
  const out = [];
  if (step >= DAY) {
    // From the first midnight, so that weekly rows are named on the day they fall on.
    let before = yearOf(lo) === yearOf(hi) ? lo : null;
    for (let t = Math.ceil(lo / DAY) * DAY; t <= hi; t += step) {
      out.push([t, dateText(t, before !== null && yearOf(t) === yearOf(before) ? "day" : "date")]);
      before = t;
    }
  } else if (step) {
    for (let t = Math.ceil(lo / step) * step; t <= hi; t += step) {
      out.push([t, dateText(t, t % DAY === 0 ? "day" : step < 60 ? "timeSeconds" : "time")]);
    }
  } else {
    const months = MONTH_STEPS.find((m) => m * 30 * DAY >= rough * 0.8) || MONTH_STEPS[MONTH_STEPS.length - 1];
    const from = new Date(lo * 1000);
    let i = Math.ceil((from.getUTCFullYear() * 12 + from.getUTCMonth()) / months) * months;
    for (; ; i += months) {
      const t = Date.UTC(Math.floor(i / 12), i % 12, 1) / 1000;
      if (!(t <= hi)) break;           // past the end, or past the last date there is
      if (t < lo) continue;
      out.push([t, dateText(t, months >= 12 ? "year" : i % 12 && out.length ? "month" : "monthYear")]);
    }
  }
  return out;
}

// ── words that must fit ──

// How wide some words are in a drawing. Measured and not counted, because names are anybody's:
// a name in Japanese takes twice the room its number of letters suggests. A canvas does not know of
// `tabular-nums`, where a 1 and a minus are as wide as a 0, so it is given zeros.
let ruler = null;
function wide(text) {
  if (!ruler) {
    ruler = document.createElement("canvas").getContext("2d");
    ruler.font = "11px " + getComputedStyle(document.body).fontFamily;
  }
  return ruler.measureText(text.replace(/[\d-]/g, "0")).width;
}

// As much of a name as there is room for, ending in "…" when that is not all of it. Cut between
// whole characters, so an emoji is there or it is not.
function clip(text, room) {
  if (text.length < 400 && wide(text) <= room) return text;
  const letters = Array.from(text.slice(0, 400));
  let fits = 0, over = letters.length;
  while (over - fits > 1) {
    const half = (fits + over) >> 1;
    if (wide(letters.slice(0, half).join("") + "…") <= room) fits = half;
    else over = half;
  }
  return fits ? letters.slice(0, fits).join("").trimEnd() + "…" : "";
}

// A number in full where there is room for that, or short, or undefined.
function fitted(v, opt, room) {
  return [say(v, opt), inShort(v, opt)].find((text) => wide(text) <= room);
}

// Words at a place in one of the layers of a drawing, over whatever is there: see `write` for others.
function wordIn(layer, x, y, side, text, name) {
  layer.append(sv("text", { x: px(x), y: px(y), "text-anchor": side, class: name }, text));
}

// ── colours ──
//
// The names a manifest may use. Each is a light and a dark value in the stylesheet. The first
// eight are the ones series take, in this order: neighbours in it stay apart for colour-blind
// eyes, and no other order was tried. `crates/serve/tests/palette.rs` holds them to that.
const SLOTS = ["blue", "orange", "aqua", "yellow", "magenta", "green", "violet", "red"];

// A colour as a drawing may use it. Checked here as well as on the server, because it ends up
// in a style: a name this page knows, or hex, or grey.
function ink(colour) {
  if (HEX.test(colour)) return colour;
  if (["accent", "good", "bad"].includes(colour)) return "var(--" + colour + ")";
  return "var(--c-" + (SLOTS.includes(colour) ? colour : "grey") + ")";
}

// `percent` of one paint in another, or in the card's.
const mixed = (colour, percent, other = "var(--panel)") =>
  "color-mix(in oklab, " + colour + " " + px(percent) + "%, " + other + ")";

// The eight colours series take on this page: the app's own first, then the ones it left out.
function wheel() {
  const own = listOf(themeNow().palette);
  return own.concat(SLOTS.filter((s) => !own.includes(s))).slice(0, SLOTS.length);
}

// Who has which slot: column -> value -> place in the wheel. It belongs to the value for the
// life of the page, so `north` is one colour in every chart split by `region`, and a filter that
// drops `south` does not repaint it.
const slots = new Map();
function slotOf(column, name, wanted) {
  if (!slots.has(column)) slots.set(column, new Map());
  const held = slots.get(column);
  if (!held.has(name)) {
    const taken = new Set(held.values());
    const free = [wanted, 0, 1, 2, 3, 4, 5, 6, 7].find((s) => s >= 0 && s < SLOTS.length && !taken.has(s));
    held.set(name, free === undefined ? held.size % SLOTS.length : free);
  }
  return held.get(name);
}

// `order` pins a colour as well as a place, for every viewer and before anything is drawn. Read
// from each opening frame, and started over when an author has changed it.
let pinned = "";
function pinColours(specs) {
  const orders = specs.filter((s) => s.chart && s.chart.order)
    .map((s) => [listOf(s.chart.by || s.chart.x)[0], s.chart.order]);
  if (JSON.stringify(orders) === pinned) return;
  pinned = JSON.stringify(orders);
  slots.clear();
  for (const [column, names] of orders) names.forEach((name, i) => slotOf(column, name, i));
}

// A colour for each of `names`, no two alike while there are eight or fewer. A colour the author
// gave one of them is not handed to another; then every name that can keep its slot does; then
// the rest take what is free, so a clash moves one series and not all that follow it.
function coloursFor(c, names, slot) {
  const eight = wheel();
  const given = names.map((name) => listOf(givenLook(c, name).color)[0]);
  const taken = new Set(given.map((g) => eight.indexOf(g)).filter((s) => s >= 0));
  const out = given.map((g, i) => {
    if (g) return g;
    const s = slot(names[i], i) % eight.length;
    if (taken.has(s)) return null;
    taken.add(s);
    return eight[s];
  });
  return out.map((colour) => {
    if (colour) return colour;
    const s = eight.findIndex((_, k) => !taken.has(k));
    if (s < 0) return "grey";
    taken.add(s);
    return eight[s];
  });
}

// What the author said of one series, slice or tile: a colour, a list of them, or a table.
function givenLook(c, name) {
  const said = ownEntry(c.opt.series, name);
  return typeof said === "string" || Array.isArray(said) ? { color: said } : said || {};
}

// How one named thing looks. `fill` is left out when nobody chose one, so a drawing can have its
// own idea of what suits it.
function lookOf(c, name, colour) {
  const given = givenLook(c, name);
  const colours = listOf(given.color).length ? listOf(given.color) : listOf(colour);
  return { name, label: given.label || name, colours, solid: ink(colours[0]),
           fill: given.fill || c.opt.fill, dashed: given.dashed === true };
}

// The look of everything a colour stands for in this chart, in the order it is drawn.
function looks(c) {
  const { view, opt } = c, hues = kindSays(c, "hues");
  const rows = hues === "rows";
  // A scatter has one column of numbers, and a colour for each group of its points.
  const groups = listOf(view.points && view.points.groups);
  const names = rows ? view.x.names : groups.length ? groups : view.series.map((s) => s.name);
  const rest = (rows ? view.other_row : view.other_series) ? names.length - 1 : -1;
  // One column of numbers wears the accent. A chart split by a column does not, even when a
  // filter leaves it one series: that would repaint it.
  if (!rows && (hues !== "series" || (names.length === 1 && !opt.by))) {
    return names.map((name) => lookOf(c, name, opt.color || "accent"));
  }
  const column = rows ? listOf(opt.x)[0] : opt.by;
  // Columns are in the order the author wrote them, so the place in that list is the slot.
  const slot = (name, i) => (column ? slotOf(column, name) : i);
  const colours = coloursFor(c, names.filter((_, i) => i !== rest), slot);
  return names.map((name, i) => lookOf(c, name, i === rest ? "grey" : colours[i]));
}

// What one mark wears: the look of its series, but grey when it is the rest added up and no series
// beside it needs telling apart.
function lookAt(c, row, series) {
  const look = c.looks[kindSays(c, "hues") === "rows" ? row : series];
  const rest = c.view.other_row && row === c.rows - 1 && c.looks.length === 1;
  return rest ? { ...look, colours: ["grey"], solid: ink("grey") } : look;
}

// The paint for a look, made in the drawing's <defs> the first time it is asked for.
//   how   "solid", "gradient" (fading towards the foot), "hatched" or "dotted"
//   way   which way the mark grows: "up", "down", "right", "left", or the [x1, x2] a line spans.
// Several colours run from the foot of a mark to its end, and along a line from left to right.
function paintOf(c, look, how = "solid", way = "up") {
  if (how === "solid" && look.colours.length === 1) return look.solid;
  const key = JSON.stringify([look.colours, how, way]);
  if (c.paints.has(key)) return c.paints.get(key);
  const id = c.id + "-paint" + c.paints.size;
  if (how === "hatched" || how === "dotted") {
    c.defs.append(sv("pattern",
      { id, width: 6, height: 6, patternUnits: "userSpaceOnUse",
        patternTransform: how === "hatched" ? "rotate(45)" : null },
      sv("rect", { width: 6, height: 6, fill: look.solid, "fill-opacity": 0.18 }),
      how === "hatched"
        ? sv("rect", { width: 2.5, height: 6, fill: look.solid })
        : sv("circle", { cx: 3, cy: 3, r: 1.3, fill: look.solid })));
  } else {
    const stops = look.colours.length > 1 ? look.colours : [look.colours[0], look.colours[0]];
    // A flat line has no height to stretch a gradient over, so a line's is measured in pixels.
    const [x1, y1, x2, y2] = Array.isArray(way) ? [way[0], 0, way[1], 0]
      : { up: [0, 1, 0, 0], down: [0, 0, 0, 1], right: [0, 0, 1, 0], left: [1, 0, 0, 0] }[way];
    c.defs.append(sv("linearGradient",
      { id, x1: px(x1), y1, x2: px(x2), y2, gradientUnits: Array.isArray(way) ? "userSpaceOnUse" : null },
      ...stops.map((colour, i) => {
        // Paler, and not thinner: a rule behind a bar stays behind it.
        const along = i / (stops.length - 1);
        return sv("stop", { offset: along,
                            "stop-color": how === "gradient" ? mixed(ink(colour), 12 + 88 * along) : ink(colour) });
      })));
  }
  c.paints.set(key, "url(#" + id + ")");
  return c.paints.get(key);
}

// A colour for each number: five steps of one hue, the palest nearest the card. Along several
// colours the hue changes as well, and the steps still go from pale to full, so that more is more
// to an eye that cannot tell the hues apart. `key` is what the legend shows: the ends with their
// numbers, and what a place with no number looks like when there is one.
function ramp(c) {
  const { opt, view, axis } = c, all = view.series.flatMap((s) => s.y).filter(num);
  const lo = least(all.concat(num(opt.min) ? [opt.min] : []));
  const hi = most(all.concat(num(opt.max) ? [opt.max] : []));
  const hues = listOf(opt.color || "accent").map(ink), last = 4;
  const hueAt = (i) => {
    const at = (i / last) * (hues.length - 1), k = Math.floor(at);
    return at === k ? hues[k] : mixed(hues[k + 1], 100 * (at - k), hues[k]);
  };
  const steps = [14, 36, 57, 79, 100].map((share, i) => mixed(hueAt(i), share));
  // One number is neither high nor low. Nothing at all is low.
  const only = lo === 0 ? 0 : 2;
  const word = (v) => fitted(v, opt, 80) || say(v, opt);
  const key = lo === hi ? [[steps[only], word(lo)]]
    : steps.map((colour, i) => [colour, i === 0 ? word(lo) : i === last ? word(hi) : ""]);
  const places = axis.at ? (axis.at[c.rows - 1] - axis.at[0]) / DAY + 1 : c.rows * view.series.length;
  if (all.length < places) key.push([null, "no value"]);
  return { key, at: (v) => steps[lo === hi ? only : Math.min(last, Math.floor((5 * (v - lo)) / (hi - lo)))] };
}

// A closed outline around a point, a different one for each series, so that colour is not the
// only thing that tells them apart: circle, square, triangle, diamond.
function shape(i, x, y, r) {
  if (i % 4 === 0) {
    const half = "a" + px(r) + " " + px(r) + " 0 1 0 ";
    return "M" + px(x - r) + " " + px(y) + half + px(2 * r) + " 0" + half + px(-2 * r) + " 0Z";
  }
  const [corners, turn, size] = [null, [4, 1 / 8, 1.2], [3, 0, 1.3], [4, 0, 1.25]][i % 4];
  const points = Array.from({ length: corners }, (_, k) => {
    const a = 2 * Math.PI * (turn + k / corners);
    return px(x + size * r * Math.sin(a)) + " " + px(y - size * r * Math.cos(a));
  });
  return "M" + points.join("L") + "Z";
}

// ── the chart element ──

// "This shape is row `row` of series `series`, and its tooltip belongs at (x, y)." It is all a
// drawing says about its shapes, and all the frame needs. A line is one shape over every row: the
// shape is marked with no row, and each of its points with no shape.
function mark(c, node, row, series, x, y) {
  if (node) {
    node.classList.add("mark");
    c.marks.push({ node, row, series });
  }
  if (row !== null) c.hits.push({ node, row, series, x, y });
  return node;
}

// What outlives a chart's element, by pane id: a reconnect builds every pane again, and the
// reader's choices are not the server's to forget.
//   only     the name picked in the legend       table    whether the table is shown
//   place    where the arrow keys are            window   the rows a brush has chosen
//   arrived  whether the entrance has played     tall     how tall the drawing last was
const kept = new Map();
function keep(id) {
  if (!kept.has(id)) {
    kept.set(id, { only: null, table: false, place: null, window: null, arrived: false, tall: 240 });
  }
  return kept.get(id);
}

let chartCount = 0;

// The element for one pane, made once. A refresh changes what is in it and never the element, so
// focus, tooltip, table and scroll position stay where the reader had them.
function chartOf(spec) {
  const c = { id: "chart" + ++chartCount, spec, opt: spec.chart, keep: keep(spec.id), view: null, at: null };
  c.key = el("ul", { className: "legend" });
  c.plot = el("div", { className: "plot", tabIndex: 0, role: "application",
                       "aria-description": "The arrow keys read the values. " +
                         (spec.on_click ? "Enter filters by the one being read. " : "") + "Escape clears." });
  c.stage = el("div", { className: "stage" }, c.key, c.plot);
  c.table = el("div", { className: "chart-table", tabIndex: 0, role: "region", hidden: true });
  c.note = el("p", { className: "note", hidden: true });
  c.live = el("span", { className: "said", "aria-live": "polite" });
  c.swap = el("button", { className: "swap", type: "button", onclick: () => {
    c.keep.table = !c.keep.table;
    focusOn(c, null);
    redrawOrSay(c);
  } });
  c.el = el("figure", { className: "chart" }, c.swap, c.stage, c.table, c.note, c.live);

  c.plot.addEventListener("pointermove", (e) => point(c, e));
  c.plot.addEventListener("pointerdown", (e) => point(c, e));
  // A finger that is lifted leaves too, and what it asked for should still be there to read.
  c.plot.addEventListener("pointerleave", (e) => { if (e.pointerType !== "touch") focusOn(c, null); });
  c.plot.addEventListener("pointercancel", () => focusOn(c, null));
  // Read again: taking the focus, which a press does, forgets what the pointer was on.
  c.plot.addEventListener("click", (e) => { if (spec.on_click) { point(c, e); pickMark(c); } });
  c.plot.addEventListener("blur", () => focusOn(c, null));
  c.plot.addEventListener("keydown", (e) => {
    if (e.altKey || e.ctrlKey || e.metaKey) return;
    const step = { ArrowRight: [1, 0], ArrowLeft: [-1, 0], ArrowDown: [0, 1], ArrowUp: [0, -1],
                   Home: [-Infinity, 0], End: [Infinity, 0] }[e.key];
    if (step) {
      e.preventDefault();
      walk(c, step[0], step[1]);
    } else if ((e.key === "Enter" || e.key === " ") && c.at && spec.on_click) {
      e.preventDefault();
      pickMark(c);
    } else if (e.key === "Escape" && (c.at || c.keep.only !== null || c.keep.place)) {
      e.stopPropagation();            // this Escape was for the chart, not for a menu behind it
      c.keep.only = c.keep.place = null;
      focusOn(c, null);
    }
  });
  // A hidden pane has no size and is not drawn. This is what draws it when it is shown, and again
  // when it changes size. In the next frame, because a drawing changes sizes itself.
  new ResizeObserver(() => {
    const now = c.plot.getBoundingClientRect();
    if (c.view && now.width && (now.width !== c.w || now.height !== c.h)) {
      requestAnimationFrame(() => redrawOrSay(c));
    }
  }).observe(c.plot);
  return c;
}

// A chart pane's new view. Throws when it cannot be drawn: `paint` says so in the pane's card.
function paintChart(pane, view) {
  const kind = pane.spec.chart && pane.spec.chart.kind;
  if (!CHARTS[kind]) throw new Error("this page has no " + kind + " chart");
  if (!pane.chart) pane.chart = chartOf(pane.spec);
  // Not there yet, or put out by an error the pane has now recovered from.
  if (pane.chart.el.parentNode !== pane.body) pane.body.replaceChildren(pane.chart.el);
  updateChart(pane.chart, view);
}

function updateChart(c, view) {
  c.view = view;
  redraw(c);
}

// The same, when it is not `paint` that asks: a resize, or a button.
function redrawOrSay(c) {
  const pane = panes.get(c.spec.id);
  if (!pane || pane.chart !== c || c.el.parentNode !== pane.body) return;
  try { redraw(c); } catch (e) { couldNotDraw(pane, e); }
}

function redraw(c) {
  const { view } = c, room = c.el.clientWidth;
  if (!view) return;
  if (!room) {
    // What was drawn is of older numbers, so whatever size it is shown at next is a new one.
    c.w = c.h = 0;
    return;
  }
  readAxis(c);
  c.looks = looks(c);
  c.names = view.series.map((s) => givenLook(c, s.name).label || s.name);
  c.ramp = kindSays(c, "hues") === "ramp" ? ramp(c) : null;
  c.marks = [];
  c.hits = [];
  c.nearest = c.guide = null;         // set by a drawing that reads by place and not by shape
  c.called = [];                      // row -> the names the author gave to it with `marks`
  c.tell = null;                      // set by a drawing with words in it about what is being read
  c.lying = false;
  c.middle = null;                    // [x, y] in a drawing that is round

  const drawn = c.rows > 0 && (view.flow || view.series.some((s) => s.y.some(num)));
  const asTable = c.keep.table && c.rows > 0;
  if (drawn) c.keep.tall = Math.round(kindSays(c, "height"));
  c.el.style.setProperty("--tall", c.keep.tall + "px");
  c.swap.hidden = c.rows === 0;
  c.swap.textContent = asTable ? "Chart" : "Table";
  c.swap.setAttribute("aria-label", c.swap.textContent + (c.spec.title ? " of " + c.spec.title : ""));
  c.note.textContent = [view.note, CHARTS[c.opt.kind].note && drawn && kindSays(c, "note")].filter(Boolean).join(" ");
  c.note.hidden = !c.note.textContent;
  c.plot.setAttribute("aria-label", summary(c));
  c.stage.hidden = asTable;
  c.table.hidden = !asTable;
  if (asTable) { fillTable(c); return; }

  legend(c, drawn ? sideOf(c, room) : null);
  if (!drawn) {
    c.plot.replaceChildren(el("div", { className: "none",
      textContent: c.rows ? "No numbers to draw." : "No rows to draw." }));
    focusOn(c, null);
    return;
  }
  // Measured after the legend, which takes its room first. To the fraction of a pixel, so that a
  // unit of the drawing is a pixel of the screen and thin lines stay sharp.
  const size = c.plot.getBoundingClientRect();
  c.w = size.width;
  c.h = size.height;
  c.defs = sv("defs");
  c.paints = new Map();
  c.words = [];                       // where words already are, so that no others go there
  c.left = 0;                         // and how far to the left they may go
  c.later = [];                       // what is written when it is known where the marks are
  // Back to front: the grid, the line under what is being read, the marks, goals and numbers,
  // and the points being read.
  const layer = (name) => sv("g", { class: name });
  c.back = layer("back");
  c.under = layer("under");
  c.front = layer("front");
  c.over = layer("over");
  const marks = layer("marks");
  kindSays(c, "draw", marks);
  for (const write of c.later) write();
  c.plot.replaceChildren(sv("svg", { viewBox: "0 0 " + px(c.w) + " " + px(c.h), "aria-hidden": "true" },
    c.defs, c.back, c.under, marks, c.front, c.over));
  arrive(c, marks);
  readAgain(c);
}

// What the rows are: how many there are, where each sits on a scale, and what each is called.
//   c.axis   { type, at }: names have no `at`; dates are in seconds; edges are one more than rows
//            and have a `unit`. A drawing sets `round` to have only round places named along it
//   c.first and c.last   the rows a brush has chosen, or all of them
function readAxis(c) {
  const type = Object.keys(c.view.x)[0], given = c.view.x[type];
  const at = type === "names" ? null : type === "days" || type === "months" ? given.map((d) => d * DAY) : given;
  c.axis = { type, at };
  // The edges of ranges are amounts of what was counted, and wear its unit.
  if (type === "edges") c.axis.unit = { prefix: c.opt.prefix, suffix: c.opt.suffix };
  c.rows = CHARTS[c.opt.kind].rows ? kindSays(c, "rows") : Math.max(0, given.length - (type === "edges" ? 1 : 0));
  c.window = windowOf(c);
  const [first, last] = c.window || [0, c.rows - 1];
  c.first = Math.max(0, first);
  c.last = Math.min(c.rows - 1, last);
  // A place on a scale is written with the digits it has: it is a name and not an amount.
  const digits = (n) => grouped(String(n));
  const edge = (n) => (n < 0 ? "-" : "") + (c.opt.prefix || "") + digits(Math.abs(n)) + (c.opt.suffix || "");
  c.xText = (row) => ({
    names: () => given[row],
    numbers: () => digits(given[row]),
    edges: () => edge(given[row]) + " to " + edge(given[row + 1]),
    months: () => monthText(at[row]),
    days: () => dayText(at[row]),
    seconds: () => secondText(at[row]),
  })[type]();
}

// ── the legend ──

// Which side it is on, or null for none. Left to the page it is above, and shown when it says
// something: a chart with one column of numbers has nothing to tell apart.
function sideOf(c, room) {
  const asked = c.opt.legend, hues = kindSays(c, "hues");
  if (asked === false || room < 150) return null;
  const says = hues === "series" ? c.looks.length > 1 || !!c.opt.by : hues !== "one";
  if (asked === undefined && !says) return null;
  if (room < 240) return "top";
  return ["top", "right", "bottom"].includes(asked) ? asked : hues === "rows" && room > 340 ? "right" : "top";
}

// Filled in place and not built again, so a button keeps the focus through a refresh.
function legend(c, side) {
  c.stage.dataset.legend = side || "none";
  c.key.hidden = !side;
  c.key.classList.toggle("ramp", !!c.ramp);
  const entries = !side ? [] : c.ramp ? c.ramp.key.map(([colour, words]) => ({ colour, words })) : c.looks;
  while (c.key.children.length > entries.length) c.key.lastChild.remove();
  entries.forEach((entry, i) => {
    if (!c.key.children[i]) c.key.appendChild(el("li"));
    const item = c.key.children[i];
    if (c.ramp) {
      const step = el("i");
      if (entry.colour) step.style.background = entry.colour;
      item.className = entry.colour ? "" : "blank";
      item.replaceChildren(step, entry.words);
      return;
    }
    if (!item.firstChild || item.firstChild.tagName !== "BUTTON") {
      item.replaceChildren(el("button", { type: "button", onclick: () => pick(c, i) },
        sv("svg", { "aria-hidden": "true" }),
        el("span", { className: "name" }), el("span", { className: "value" })));
    }
    const [swatch, name, value] = item.firstChild.children;
    const [room, drawn] = swatchOf(c, entry, i);
    swatch.setAttribute("viewBox", "0 0 " + room + " 12");
    swatch.replaceChildren(drawn);
    name.textContent = name.title = entry.label;
    value.textContent = kindSays(c, "beside", i) || "";
  });
}

// What stands beside a name, and how wide it is.
function swatchOf(c, look, i) {
  const kind = kindSays(c, "swatch", i), n = look.colours.length;
  if (kind === "shape") return [12, sv("path", { d: shape(i, 6, 6, 4), stroke: look.solid, "stroke-width": 1.5, fill: i > 3 ? "none" : look.solid })];
  // A gradient is its colours side by side, or it would pass for the first of them.
  const pieces = (draw) => sv("g", {}, ...look.colours.map((colour, k) => draw(ink(colour), k / n)));
  if (kind === "line") {
    return [16, pieces((stroke, k) => sv("path", { d: "M" + px(2 + 12 * k) + " 6h" + px(12 / n), stroke, "stroke-width": 2.5,
      "stroke-linecap": n > 1 ? null : "round", "stroke-dasharray": look.dashed ? "3 4" : null }))];
  }
  const box = pieces((fill, k) => sv("rect", { x: px(10 * k), y: 1, width: px(10 / n), height: 10, rx: n > 1 ? null : 3, fill }));
  // Three strokes, or four dots, on a paler box.
  const pattern = { hatched: "M1 6l4-4M1.5 10l7-7M5 10l4-4", dotted: "M3 4h0M7 4h0M3 8h0M7 8h0" }[look.fill];
  if (!pattern) return [10, box];
  box.setAttribute("opacity", 0.25);
  return [10, sv("g", {}, box, sv("path", { d: pattern, stroke: look.solid, "stroke-linecap": "round",
    "stroke-width": look.fill === "dotted" ? 2 : 1.6 }))];
}

// Picking a name dims the others. Nothing is hidden and nothing is rescaled, so a picked series
// is the same height it was. Kept by name, because the next view may have other series.
function pick(c, i) {
  const name = c.looks[i].name;
  c.keep.only = c.keep.only === name ? null : name;
  emphasise(c);
}

// ── reading a chart ──
//
// `c.at` is what is being read: { row, series, keys }. `series` is null while it is the whole row;
// `keys` says that it was the arrow keys that went there and not a pointer.

function emphasise(c) {
  if (!c.over) return;
  const { at, keep: { only } } = c, byRow = kindSays(c, "hues") === "rows";
  const picked = c.spec.on_click ? pickedOn(c.spec, Array.from({ length: c.rows }, (_, row) => standsFor(c, row))) : null;
  c.plot.classList.toggle("picks", !!clickSets(c.spec));
  const quiet = (row, series) => (picked && row !== null && !picked[row]) ||
    (only !== null && c.looks.some((l) => l.name === only) && (c.looks[byRow ? row : series] || {}).name !== only);
  for (const m of c.marks) {
    m.node.classList.toggle("dim", quiet(m.row, m.series));
    m.node.classList.toggle("at", !!at && m.row === at.row && (at.series === null || m.series === at.series));
  }
  const line = at && c.guide && c.guide(at.row);
  c.under.replaceChildren(...(line ? [sv("path", { class: "guide", d: "M" + line.map(px).join(" ") })] : []));
  // The points of a line are drawn when they are asked for: a thousand of them, all the time, would
  // cost ten times what the line does.
  const points = at ? c.hits.filter((h) => !h.node && h.row === at.row && !quiet(h.row, h.series)) : [];
  c.over.replaceChildren(...points.map((h) => sv("circle", { class: "point", cx: px(h.x), cy: px(h.y),
    r: at.series === h.series ? 5.5 : 4, fill: c.looks[byRow ? h.row : h.series].solid })));
  Array.from(c.key.children).forEach((item, i) => {
    if (!c.looks[i] || c.ramp) return;
    item.firstChild.setAttribute("aria-pressed", String(only === c.looks[i].name));
    item.classList.toggle("dim", quiet(byRow ? i : null, i));
  });
  if (c.tell) c.tell();
}

// What a row's marks stand for, for a click: a name, and the days it covers when it is a date. Null
// for the rest added up, which is no one thing.
function standsFor(c, row) {
  const at = c.opt.kind === "treemap" ? (c.tiles[row] || {}).at : row;
  const { type } = c.axis, names = c.view.x.names;
  if (names) return at === undefined || (c.view.other_row && at === names.length - 1) ? null : { name: names[at] };
  if (type === "numbers") return { name: String(c.view.x.numbers[at]) };
  const day = (s) => new Date(s * 1000).toISOString().slice(0, 10), from = day(c.axis.at[at]);
  if (type === "seconds") return { name: from, from, to: from, at: c.axis.at[at] };
  if (type !== "months") return { name: from, from, to: from };
  const next = new Date(c.axis.at[at] * 1000);
  // A month is a choice as `2026-12-01` or as `2026-12`, whichever way the data has it.
  return { name: from, also: from.slice(0, 7), from, to: day(next.setUTCMonth(next.getUTCMonth() + 1) / 1000 - DAY) };
}

function pickMark(c) {
  if (c.at) c.live.textContent = clicked(c.spec, standsFor(c, c.at.row)) || c.live.textContent;
}

// What the tooltip and the live region say about a place: its name, what the author marked there,
// and a line for each series.
function lines(c, at) {
  if (CHARTS[c.opt.kind].say) return kindSays(c, "say", at);
  const rows = c.view.series.map((s, i) => (
    { look: lookAt(c, at.row, i), name: c.names[i], value: say(s.y[at.row], c.opt), series: i }));
  // Where the nearest shape is read and not the nearest place, it is that shape alone.
  return { head: headOf(c, at.row), rows: c.nearest || at.series === null ? rows : [rows[at.series]] };
}

// What a row is called, by its place along x and by what the author marked there.
const headOf = (c, row) => [c.xText(row), ...(c.called[row] || [])];

// Read `at`, with the tooltip at (x, y) in the window, or stop reading.
function focusOn(c, at, x, y) {
  c.at = at;
  emphasise(c);
  if (at) showTip(c, x, y);
  else if (tipOf === c) hideTip();
}

// The pointer has moved over the plot.
function point(c, e) {
  c.pointer = { clientX: e.clientX, clientY: e.clientY };
  const box = c.plot.getBoundingClientRect(), x = e.clientX - box.left, y = e.clientY - box.top;
  if (c.nearest) {
    const row = c.nearest(x, y), line = c.guide(row);
    // The tooltip goes from place to place along x, and follows the pointer the other way.
    return focusOn(c, { row, series: null, keys: false },
      c.lying ? e.clientX : box.left + line[0], c.lying ? box.top + line[1] : e.clientY);
  }
  // The numbers may have changed under a pointer that has not moved: then it is on another shape.
  const on = e.target || document.elementFromPoint(e.clientX, e.clientY);
  const under = c.hits && c.hits.find((h) => h.node && h.node === on);
  // Nor is the pointer near a shape when it is on one that has nothing to say.
  let hit = under || null, near = on && on.classList.contains("empty") ? 0 : 30;
  if (!under) {
    for (const h of c.hits || []) {
      const far = Math.hypot(h.x - x, h.y - y) - (h.r || 0);      // to the edge of one that has a size
      if (far < near) { near = far; hit = h; }
    }
  }
  focusOn(c, hit && { row: hit.row, series: hit.series, keys: false }, e.clientX, e.clientY);
}

// An arrow key: `dr` rows along, `ds` series across. The first press lands on an end, or goes on
// from where this reader was. Up and down choose one series to read; until then it is all of them.
function walk(c, dr, ds) {
  if (!c.hits || !c.hits.length) return;
  // Where the kind has a list of its own to walk, both pairs of arrows go along it.
  const listed = !!CHARTS[c.opt.kind].rows;
  if (listed) [dr, ds] = [dr || ds, 0];
  const names = c.view.series.map((s) => s.name), place = c.keep.place;
  const was = c.at || (place && rowCalled(c, place.x) >= 0
    ? { row: rowCalled(c, place.x), series: place.series === null ? null : names.indexOf(place.series) }
    : null);
  const at = { row: dr === -1 || dr === Infinity ? c.last : c.first, series: null, keys: true };
  if (was) {
    at.row = Math.max(c.first, Math.min(c.last, was.row + dr));
    // Of a shape that a pointer was on it can be the group, which is no series of these.
    at.series = listed || names.length < 2 || was.series === -1 ? null : was.series;
  }
  if (ds && names.length > 1) {
    at.series = at.series === null ? (ds > 0 ? 0 : names.length - 1) : (at.series + ds + names.length) % names.length;
  }
  c.keep.place = { x: placeOf(c, at.row), series: at.series === null ? null : names[at.series] };
  focusOn(c, at, ...spotOf(c, at));
  const said = lines(c, at);
  c.live.textContent = listOf(said.head)
    .concat(said.rows.filter((r) => at.series === null || r.series === undefined || r.series === at.series)
      .map((r) => r.name + " " + r.value))
    .filter(Boolean).join(", ");
}

// What a row is known by when the numbers change: its place along x, unless many can share one.
const placeOf = (c, row) => (CHARTS[c.opt.kind].place ? kindSays(c, "place", row) : c.xText(row));

function rowCalled(c, words) {
  for (let row = c.first; row <= c.last; row++) if (placeOf(c, row) === words) return row;
  return -1;
}

// Where in the window the tooltip goes when no pointer says: at the end of the tallest mark there.
function spotOf(c, at) {
  const box = c.plot.getBoundingClientRect();
  const hits = c.hits.filter((h) => h.row === at.row && (at.series === null || h.series === at.series));
  const line = c.guide ? c.guide(at.row) : [0, 0];
  const best = hits.reduce((a, b) => (!a || (c.lying ? b.x > a.x : b.y < a.y) ? b : a), null);
  const [x, y] = best ? [best.x, best.y] : line;
  return [box.left + x, box.top + y];
}

// New numbers under a reader: keep reading, and say nothing. The arrow keys stay on the place they
// were at, wherever it is now; a pointer stays where it is, over whatever is there now.
function readAgain(c) {
  if (!c.at) return emphasise(c);
  if (!c.at.keys) {
    const box = c.plot.getBoundingClientRect(), { clientX: x, clientY: y } = c.pointer;
    return x < box.left || x > box.right || y < box.top || y > box.bottom ? focusOn(c, null) : point(c, c.pointer);
  }
  const row = rowCalled(c, c.keep.place.x);
  const series = c.keep.place.series === null ? null : c.view.series.findIndex((s) => s.name === c.keep.place.series);
  if (row < 0 || series === -1) return focusOn(c, null);
  const at = { row, series, keys: true };
  focusOn(c, at, ...spotOf(c, at));
}

// ── the tooltip ──
//
// One element for the page, on the body, because a card clips what is in it. It is hidden from a
// screen reader, which has been told the same by the live region.
let tip = null, tipOf = null;

function showTip(c, x, y) {
  if (!tip) {
    tip = el("div", { id: "chart-tip", "aria-hidden": "true" });
    document.body.appendChild(tip);
    // It hangs in the window and the chart under it does not.
    window.addEventListener("scroll", () => { if (tipOf) focusOn(tipOf, null); }, { capture: true, passive: true });
    document.addEventListener("pointerdown", (e) => {
      if (tipOf && !tipOf.plot.contains(e.target)) focusOn(tipOf, null);
    });
  }
  tipOf = c;
  const said = lines(c, c.at), only = c.keep.only;
  tip.replaceChildren(...listOf(said.head).filter(Boolean).map((words) => el("div", { className: "head", textContent: words }))
    .concat(said.rows.map((r) => {
      const swatch = el("i"), row = el("div", { className: "row" }, swatch,
        el("span", { className: "name", textContent: r.name }),
        el("span", { className: "value", textContent: r.value }));
      if (r.look) {
        const [first, ...more] = r.look.colours.map(ink);
        swatch.style.background = more.length ? "linear-gradient(90deg, " + [first, ...more].join(", ") + ")" : first;
      }
      const quiet = c.at.series === null ? only !== null && r.look && r.look.name !== only &&
        c.looks.some((l) => l.name === only) : said.rows.length > 1 && r.series !== c.at.series;
      row.classList.toggle("dim", !!quiet);
      return row;
    })));
  // A pane may have an accent of its own, and the tooltip is not inside the pane.
  tip.style.setProperty("--accent", getComputedStyle(c.el).getPropertyValue("--accent"));
  tip.hidden = false;
  const { width, height } = tip.getBoundingClientRect();
  const left = x + 14 + width > innerWidth - 4 ? x - 14 - width : x + 14;
  const top = y - height - 12 < 4 ? y + 18 : y - height - 12;
  tip.style.left = Math.max(4, Math.min(innerWidth - width - 4, left)) + "px";
  tip.style.top = Math.max(4, Math.min(innerHeight - height - 4, top)) + "px";
}

function hideTip() {
  if (tip) tip.hidden = true;
  tipOf = null;
}

// ── in words, and as a table ──

// The chart in a sentence or three, for somebody who cannot see it: what it is, how much of it
// there is, where it is highest and lowest, and what the author marked on it.
function summary(c) {
  if (CHARTS[c.opt.kind].summary) return kindSays(c, "summary");
  // What the rows of a stack come to is what there is to see of it, more than any part of one.
  const { opt, view, rows } = c, sums = kindSays(c, "sums"), many = view.series.length > 1;
  return told(c, () => {
    const out = [(many ? view.series.length + " series, " : "") + countOf(rows, c.axis.type === "names" ? "name" : "value") +
      (rows === 1 ? " at " + c.xText(0) : " from " + c.xText(0) + " to " + c.xText(rows - 1))];
    let high = null, low = null;
    (sums ? [{ y: sums }] : view.series).forEach((s, series) => s.y.forEach((y, row) => {
      if (!num(y)) return;
      if (!high || y > high.y) high = { y, row, series };
      if (!low || y < low.y) low = { y, row, series };
    }));
    const where = (p) => say(p.y, opt) + " at " + c.xText(p.row) + (many && !sums ? ", " + c.names[p.series] : "");
    const what = sums ? " total " : " ";
    if (!high) out.push("No numbers");
    else if (high.y === low.y) out.push(rows > 1 || many ? "Every" + (sums ? " total" : " value") + " is " + say(high.y, opt) : say(high.y, opt));
    else out.push("Highest" + what + where(high) + "; lowest" + what + where(low));
    return opt.provisional ? out.concat(c.xText(rows - 1) + " is provisional") : out;
  });
}

// The sentences of a summary: what the chart is, what `more` says of its rows, and what is marked on
// it, in `unit` when that is not the chart's own.
const told = (c, more, unit = c.opt) =>
  [headline(c)].concat(c.rows ? more() : "No rows", c.rows ? marked(c, unit) : []).filter(Boolean).join(". ") + ".";

// What it is, and of what.
function headline(c) {
  const by = [c.opt.y, c.opt.x].map((names) => listOf(names).join(", ")).filter(Boolean).join(" by ");
  return kindSays(c, "title") + ": " + (c.spec.title || by || c.spec.cell);
}

// What the author marked, as a list with one sentence in it or none.
function marked(c, unit) {
  const said = listOf(c.opt.marks).map((m) => {
    const y = m.y === undefined ? "" : listOf(m.y).map((v) => say(v, unit)).join(" to ");
    const x = m.x === undefined ? "" : listOf(m.x).join(" to ");
    return [m.label, y || x].filter(Boolean).join(" at ");
  });
  return said.length ? ["Marked: " + said.join("; ")] : [];
}

function tableOf(c) {
  if (CHARTS[c.opt.kind].table) return kindSays(c, "table");
  const rows = [];
  for (let row = 0; row < c.rows; row++) {
    rows.push([c.xText(row)].concat(c.view.series.map((s) => say(s.y[row], c.opt))));
  }
  return { head: [nameOfX(c)].concat(c.names), rows };
}

const nameOfX = (c) => c.opt.x_title || listOf(c.opt.x)[0] || "";

// Only what is inside the scroller is replaced, so a reader far down it stays there.
function fillTable(c) {
  const { head, rows } = tableOf(c);
  const line = (tag, cells) => el("tr", {}, ...cells.map((words, i) =>
    el(tag, { className: i ? "num" : "", textContent: words })));
  c.table.setAttribute("aria-label", "Table" + (c.spec.title ? " of " + c.spec.title : ""));
  c.table.replaceChildren(el("table", {},
    el("thead", {}, line("th", head)), el("tbody", {}, ...rows.map((r) => line("td", r)))));
}

// ── on paper ──

// Every chart again, for a page on its way to paper or back: one in a section that was closed has
// never been drawn, and one that was on the screen is the wrong width.
function redrawAll() {
  hideTip();
  for (const pane of panes.values()) if (pane.chart) redrawOrSay(pane.chart);
}

