// ── charts: pie, donut, radial and gauge ──────────────────────────────────────────────
//
// Parts of a whole, and how far along something is. All of it is made of `ring`, and every end of
// one is where its number is: a corner is rounded inside it.

// The way a place around the middle is from it, in turns clockwise from the top: [across, up].
const wayTo = (turn) => [Math.sin(2 * Math.PI * turn), Math.cos(2 * Math.PI * turn)];

// A piece of a ring `width` wide, as a path, from one place to another in turns clockwise from the
// top. As wide as its radius it is a slice, with its point in the middle.
function ring(x, y, r, width, from, to, round) {
  const at = (far, turn) => px(x + far * wayTo(turn)[0]) + " " + px(y - far * wayTo(turn)[1]);
  const inner = Math.max(0, r - width);
  const arc = (far, a, b) => "A" + px(far) + " " + px(far) + " 0 " + (Math.abs(b - a) > 0.5 ? 1 : 0) + (b > a ? " 1 " : " 0 ") + at(far, b);
  if (to - from > 0.9999) {
    // An arc that ends where it starts is nothing at all, so a full turn is two.
    const whole = (far, half) => "M" + at(far, from) + arc(far, from, from + half) + arc(far, from + half, from + 2 * half) + "Z";
    return whole(r, 0.5) + (inner ? whole(inner, -0.5) : "");
  }
  // No rounder than the piece is long, at either edge of it.
  const long = (far) => Math.PI * far * (to - from);
  const out = Math.min(round || 0, width / 2, long(r)), into = Math.min(out, long(inner));
  const [a, b] = [out / (2 * Math.PI * r), inner ? into / (2 * Math.PI * inner) : 0];
  const turn = (size, end) => (size ? "A" + px(size) + " " + px(size) + " 0 0 1 " : "L") + end;
  return "M" + at(r, from + a) + arc(r, from + a, to - a) + turn(out, at(r - out, to)) + "L" + at(inner + into, to) +
    (inner ? turn(into, at(inner, to - b)) + arc(inner, to - b, from + b) + turn(into, at(inner + into, from)) : "") +
    "L" + at(r - out, from) + turn(out, at(r, from + a)) + "Z";
}

// The largest radius that leaves room for words around a ring in the middle of `half` to both sides,
// with `up` above it and `down` below. Each of `words` is [turn, text]: beside the ring it is its
// length that needs room, and over it its height.
function roomAround(words, half, up, down) {
  return words.reduce((r, [turn, text]) => {
    const [away, over] = wayTo(turn), beside = Math.abs(away) < 0.2 ? Infinity : (half - wide(text) - 4) / Math.abs(away) - 9;
    return Math.min(r, beside, over > 0.01 ? (up - 12) / over - 9 : over < -0.01 ? (down - 8) / -over - 9 : Infinity);
  }, Math.min(half, up, down) - 5);
}

// Words beside a ring at one place around it, in ink, unless others are there already.
function writeAround(c, x, y, r, turn, text, name) {
  const [away, over] = wayTo(turn);
  const side = Math.abs(away) < 0.2 ? "middle" : away > 0 ? "start" : "end";
  return write(c, text, x + (r + 9) * away, y - (r + 9) * over + (over > 0.2 ? 2 : over < -0.2 ? 9 : 4), side, name);
}

// A piece of a ring as a shape, and words that are centred on a place.
const piece = (name, fill, ...where) => sv("path", { class: name, fill, d: ring(...where) });
const centred = (name, x, y, text, size) => sv("text", { class: name, x: px(x), y: px(y), "text-anchor": "middle",
  style: size ? "font-size:" + px(size) + "px" : "" }, text);

const sumOf = (y) => Number(y.reduce((sum, v) => sum + (v || 0), 0).toPrecision(12));

// ── pie and donut ──

// The share of each number in all of them: [words, what they add up to]. In whole percents that add
// up to 100, by rounding each down and giving what is missing to those that lost the most. Except
// that two equal numbers are never given two shares: then each is rounded by itself, and what they
// add up to is said under the chart.
function sharesOf(y) {
  const sum = sumOf(y);
  const exact = y.map((v) => (sum > 0 ? (100 * (v || 0)) / sum : 0));
  const down = exact.map((v) => Math.floor(v + 1e-9));
  const lost = exact.map((_, i) => i).sort((a, b) => (exact[b] - down[b]) - (exact[a] - down[a]));
  const missing = sum > 0 ? 100 - sumOf(down) : 0, up = lost.slice(0, missing);
  const unfair = missing > 0 && lost.slice(missing).some((i) => up.some((o) => y[o] === y[i]));
  const whole = unfair ? exact.map(Math.round) : down.map((v, i) => v + (up.includes(i) ? 1 : 0));
  return [y.map((v, i) => (num(v) && sum ? shareOf(v, sum, whole[i]) : "")),
          sum > 0 ? sumOf(whole) : 100];
}

// The number in the middle of a ring and what it is, as large as there is room for, in place of
// what was there.
function writeMiddle(c, x, y, room, text, says) {
  const size = text ? Math.min(26, (room * 10) / wide(text)) : 0, name = says && size > 13 ? clip(says, room) : "";
  c.front.querySelectorAll(".middle").forEach((e) => e.remove());
  if (size >= 11) c.front.append(centred("big middle", x, y + size * 0.36 - (name ? 7 : 0), text, size));
  if (name) c.front.append(centred("caption middle", x, y + size * 0.36 + 10, name));
}

// The row whose number belongs in the middle: the one being read, or picked, or none.
const rowRead = (c) => (c.at ? c.at.row : c.looks.findIndex((look) => look.name === c.keep.only));

function drawArcs(c, g) {
  const { opt, w, h } = c, y = numbersOf(c), sum = sumOf(y), hole = opt.kind === "donut";
  const [x0, y0] = c.middle = [w / 2, h / 2], [shares] = sharesOf(y);
  // A slice too thin to see is drawn a little wider, at the cost of all the others.
  const thinnest = 0.24 / Math.max(20, Math.min(x0, y0)), turns = y.map((v) => (v > 0 ? Math.max(v / sum, thinnest) : 0)), all = turns.reduce((a, b) => a + b, 0);
  let from = 0;
  const slices = turns.map((turn, row) => ({ row, from, to: (from += all ? turn / all : 0) }));
  const numbers = opt.labels === true && w >= 140 ? slices.filter((s) => s.to > s.from).map((s) => {
    const full = say(y[s.row], opt);
    return [(s.from + s.to) / 2, wide(full) <= 60 ? full : inShort(y[s.row], opt)];
  }) : [];
  const r = Math.max(6, roomAround(numbers, x0, y0, y0)), width = hole ? r * 0.36 : r;
  if (!all) g.append(piece("empty", "none", x0, y0, r, width, 0, 1));
  // The thin ones last: the gap beside a slice is the edge of its neighbour.
  for (const s of slices.sort((a, b) => (b.to - b.from) - (a.to - a.from) || a.row - b.row)) {
    // One that is nothing has no shape, and can still be read.
    const part = s.to - s.from, node = part ? piece("slice", paintOf(c, c.looks[s.row]), x0, y0, r, width, s.from, s.to, ROUND) : sv("g");
    const [away, over] = wayTo((s.from + s.to) / 2), far = all && r - width * (hole ? 0.5 : 0.35);
    if (part) node.setAttribute("stroke-width", part > 0.9999 ? 0 : px(Math.min(2, 2 * r * part)));
    g.append(mark(c, node, s.row, 0, x0 + far * away, y0 - far * over));
  }
  for (const [turn, text] of numbers) writeAround(c, x0, y0, r, turn, text, "value");
  if (!hole) return all || writeMiddle(c, x0, y0, r, say(0, opt));
  c.tell = () => {
    const row = rowRead(c), value = row < 0 ? sum : y[row], full = say(value, opt), room = 1.6 * (r - width);
    writeMiddle(c, x0, y0, room, wide(full) * 1.6 <= room ? full : inShort(value, opt),
      row < 0 ? opt.y_title || "total" : (c.looks[row].label + " " + shares[row]).trim());
  };
}

// What the parts of a whole and the rings say: a name, its number, and one thing more.
const saysOne = (c, { row, series }, value) => ({ head: [c.looks[row].label], rows: [{ look: c.looks[row], series, name: c.names[0], value }] });
const tableOfAll = (c, name, more) => ({ head: [nameOfX(c), c.names[0], name],
  rows: numbersOf(c).map((v, row) => [c.looks[row].label, say(v, c.opt), more(row)]) });

const ARCS = {
  draw: drawArcs,
  hues: "rows",
  columns: 4,
  height: (c) => Math.max(90, Math.min(230, c.el.clientWidth)),
  beside: (c, row) => sharesOf(numbersOf(c))[0][row] || say(numbersOf(c)[row], c.opt),
  say: (c, at) => saysOne(c, at, [say(numbersOf(c)[at.row], c.opt), sharesOf(numbersOf(c))[0][at.row]].filter(Boolean).join(" · ")),
  table: (c) => {
    const y = numbersOf(c), [shares, sum] = sharesOf(y), table = tableOfAll(c, "share", (row) => shares[row]);
    if (y.length > 1) table.rows.push(["All", say(sumOf(y), c.opt), sumOf(y) ? sum + "%" : ""]);
    return table;
  },
  summary: (c) => told(c, () => {
    const y = numbersOf(c), [shares] = sharesOf(y), known = y.filter(num);
    const at = (v) => [c.looks[y.indexOf(v)].label, say(v, c.opt), shares[y.indexOf(v)]].filter(Boolean).join(", ");
    return [countOf(c.rows, "part") + " of " + say(sumOf(y), c.opt),
      known.length && "Largest " + at(most(known)) + (known.length > 1 ? "; smallest " + at(least(known)) : "")];
  }),
  note: (c) => {
    const sum = sharesOf(numbersOf(c))[1];
    return sum === 100 ? null : "Shares are rounded, and add up to " + sum + "%.";
  },
};
CHARTS.pie = { ...ARCS, title: "Pie chart" };
CHARTS.donut = { ...ARCS, title: "Donut chart" };

// ── radial ──

function drawRings(c, g) {
  const { opt, w, h } = c, y = numbersOf(c), [x0, y0] = c.middle = [w / 2, h / 2], r = Math.max(6, Math.min(x0, y0) - 3);
  // Rings from the outside in, thinner when there are many, and never as far in as the middle.
  const each = Math.min(24, (r * 0.76) / y.length), gap = Math.min(5, each * 0.24), width = each - gap;
  y.forEach((v, row) => {
    const look = c.looks[row], out = r - row * each, turn = Math.max(0, Math.min(1, (v || 0) / opt.max));
    const top = [x0, y0 - out + width / 2];
    // The part that is not there yet belongs to the ring as much, and can be pointed at.
    g.append(mark(c, piece("track", look.solid, x0, y0, out, width, 0, 1), row, 0, ...top));
    if (turn) g.append(mark(c, piece("ring", paintOf(c, look), x0, y0, out, width, 0, Math.max(turn, 0.16 / out), width / 2), row, 0, ...top));
    if (opt.labels === true && width >= 9 && y.length > 1) writeNumber(c, v, x0 - 6, top[1] + 4, "end", out, opt);
  });
  c.tell = () => {
    const row = y.length === 1 ? 0 : rowRead(c);
    writeMiddle(c, x0, y0, 1.68 * (r - y.length * each), row < 0 ? "" : say(y[row], opt), row >= 0 && c.looks[row].label);
  };
}

CHARTS.radial = {
  title: "Progress rings",
  draw: drawRings,
  hues: "rows",
  columns: 4,
  height: ARCS.height,
  beside: (c, row) => say(numbersOf(c)[row], c.opt),
  say: (c, at) => saysOne(c, at, say(numbersOf(c)[at.row], c.opt) + " of " + say(c.opt.max, c.opt)),
  table: (c) => tableOfAll(c, "full", () => say(c.opt.max, c.opt)),
  summary: (c) => told(c, () => ["A full ring is " + say(c.opt.max, c.opt),
    numbersOf(c).map((v, row) => c.looks[row].label + " " + say(v, c.opt)).join(", ")]),
  note: (c) => {
    const past = c.looks.filter((_, row) => numbersOf(c)[row] > c.opt.max).map((look) => look.label);
    return past.length ? "Past a full ring, which is " + say(c.opt.max, c.opt) + ": " + past.join(", ") + "." : null;
  },
};

// ── gauge ──

const scaleOf = (c) => say(bottomOf(c), c.opt) + " to " + say(c.opt.max, c.opt);
const bottomOf = (c) => (num(c.opt.min) ? c.opt.min : 0);
const zonesOf = (c) => listOf(c.opt.marks).filter((m) => Array.isArray(m.y));

function drawGauge(c, g) {
  const { opt, w, h } = c, v = numbersOf(c)[0], lo = bottomOf(c), hi = opt.max, zones = zonesOf(c);
  const goals = listOf(opt.marks).filter((m) => !Array.isArray(m.y)), worded = w >= 200 && h >= 90;
  const turn = (n) => -0.25 + 0.5 * Math.max(0, Math.min(1, (n - lo) / (hi - lo)));
  // The words around it, those of a target first: they have a number in them.
  let words = !worded ? [] : goals.map((m) => [turn(m.y), clip([m.label, say(m.y, opt)].filter(Boolean).join(" "), w * 0.3)])
    .concat(zones.map((m) => [(turn(m.y[0]) + turn(m.y[1])) / 2, clip(m.label, w * 0.3), m.y.map(turn)]));
  const foot = worded ? 20 : 4, x0 = w / 2, space = (list) => Math.max(10, roomAround(list, x0, h - foot, Infinity));
  // One that would take near half of it is left to the tooltip and the table.
  words = words.filter((word) => space([word]) > 0.55 * space([]));
  const r = space(words);
  // In the middle of what it was given, when it is wider than it is tall.
  const y0 = Math.min(h - foot, (h - foot + r + (words.length ? 14 : 0)) / 2);
  c.middle = [x0, y0];
  // Zones are a thin ring of their own around the arc, so that neither is read as the other.
  const rim = zones.length ? Math.max(3, r * 0.045) : 0, out = r - (rim && rim + 3), width = Math.max(5, out * 0.18);
  const here = zoneOf(c, v), look = here && here.color && !opt.color ? { colours: [here.color], solid: ink(here.color) } : c.looks[0];
  g.append(mark(c, piece("track", look.solid, x0, y0, out, width, -0.25, 0.25, width / 2), 0, 0, x0, y0 - r));
  c.hits[0].r = w;                     // all of the card reads it, and not only the arc
  if (v > lo) {
    const end = Math.max(turn(v), 0.16 / out - 0.25);
    g.append(mark(c, piece("ring", paintOf(c, look, "solid", "right"), x0, y0, out, width, -0.25, end, width / 2), 0, 0, x0, y0 - r));
  }
  for (const m of zones) {
    // A hair apart, so that two zones of one colour are two.
    const [from, to] = m.y.map(turn), hair = Math.min(0.16 / r, (to - from) / 4);
    g.append(piece("zone", ink(m.color || "grey"), x0, y0, r, rim, from + hair, to - hair));
  }
  for (const m of goals) {
    const at = turn(m.y), half = 0.2 / out;
    g.append(piece("target", m.color ? ink(m.color) : "var(--ink)", x0, y0, out + 3, width + 6, at - half, at + half));
  }
  for (const [at, text, ends] of words) {
    // A zone can be named anywhere along it.
    const places = ends ? [0.5, 0.3, 0.7, 0.12, 0.88].map((k) => ends[0] + k * (ends[1] - ends[0])) : [at];
    places.some((place) => writeAround(c, x0, y0, r, place, text, "goal-name"));
  }
  const inside = 2 * (out - width);
  writeMiddle(c, x0, y0 - inside * 0.17, inside * 0.72, say(v, opt), [here && here.label, opt.y_title].filter(Boolean).join(" · "));
  if (worded) {
    for (const [n, x] of [[lo, x0 - out + width / 2], [hi, x0 + out - width / 2]]) {
      const text = wide(say(n, opt)) <= w / 4 ? say(n, opt) : inShort(n, opt), half = wide(text) / 2;
      c.front.append(centred("caption", Math.max(half, Math.min(w - half, x)), y0 + 15, text));
    }
  }
}

// The zone a number is in: the last of those that hold it.
const zoneOf = (c, v) => zonesOf(c).filter((m) => num(v) && v >= m.y[0] && v <= m.y[1]).pop();

function gaugeRows(c) {
  const v = numbersOf(c)[0];
  return [[c.opt.y_title || "value", say(v, c.opt), c.looks[0]], ["scale", scaleOf(c)]]
    .concat(listOf(c.opt.marks).map((m) => [m.label || "target", listOf(m.y).map((n) => say(n, c.opt)).join(" to "),
      { colours: [m.color || "grey"] }]));
}

CHARTS.gauge = {
  title: "Gauge",
  draw: drawGauge,
  hues: "one",
  columns: 4,
  height: (c) => Math.max(80, Math.min(170, c.el.clientWidth * 0.62)),
  say: (c, { series }) => {
    const here = zoneOf(c, numbersOf(c)[0]);
    return { head: [c.spec.title || c.xText(0), here && here.label],
             rows: gaugeRows(c).map(([name, value, look]) => ({ name, value, look, series })) };
  },
  table: (c) => ({ head: ["", c.spec.title || c.xText(0)], rows: gaugeRows(c).map((row) => row.slice(0, 2)) }),
  summary: (c) => told(c, () => {
    const v = numbersOf(c)[0], here = zoneOf(c, v);
    return [say(v, c.opt) + ", on a scale from " + scaleOf(c) + (here ? ": " + here.label : "")];
  }),
  note: (c) => {
    const v = numbersOf(c)[0], past = v > c.opt.max;
    return past || v < bottomOf(c) ? say(v, c.opt) + " is " + (past ? "past the end" : "under the start") + " of the scale." : null;
  },
};
