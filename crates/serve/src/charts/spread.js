// ── charts: histogram, waterfall and scatter ──────────────────────────────────────────
//
// How numbers are spread, how one became another, and whether two go together. All three are
// drawn on `plane`.

const numbersOf = (c) => c.view.series[0].y;

// ── histogram ──

// A histogram's own numbers are counts of rows. What the author said of how numbers are written is
// about the ones that were counted, which are along x.
const COUNTS = {};

function drawHistogram(c, g) {
  const rows = numbersOf(c), at = c.axis.at, look = c.looks[0];
  // Room for a few whole rows, or an axis of one row would have half of one on it.
  const p = plane(c, { values: rows.slice(c.first, c.last + 1).concat(c.h / 45), zero: true, solid: true, unit: COUNTS });
  p.thick = p.band;
  for (let row = c.first; row <= c.last; row++) {
    const from = p.place(at[row]), wide = p.place(at[row + 1]) - from, gap = Math.min(2, wide * 0.15);
    const x = from + wide / 2, end = p.y(rows[row]);
    // A range with nothing in it is empty, and can still be read.
    const node = rows[row] ? g.appendChild(sv("path", {
      d: block(p, from + gap / 2, wide - gap, p.zero, end, false), fill: paintOf(c, look, look.fill, "up") })) : null;
    mark(c, node, row, 0, x, end);
    // Over the neighbours only when neither is taller, or it would be written on one of them.
    const clear = !(rows[row - 1] > rows[row] || rows[row + 1] > rows[row]);
    if (node && c.opt.labels && c.w >= 240) writeNumber(c, rows[row], x, end - 5, "middle", clear ? 2 * wide : wide, COUNTS);
  }
}

const countedRows = (c) => sumOf(numbersOf(c));

CHARTS.histogram = {
  title: "Histogram",
  draw: drawHistogram,
  hues: "one",
  columns: 6,
  height: 240,
  say: (c, { row, series }) => {
    const n = numbersOf(c)[row];
    return { head: headOf(c, row), rows: [{ look: c.looks[0], series, name: c.opt.y_title || "rows",
      value: say(n, COUNTS) + " · " + shareOf(n, countedRows(c)) }] };
  },
  table: (c) => ({ head: [nameOfX(c), c.opt.y_title || "rows", "share"],
    rows: numbersOf(c).map((n, row) => [c.xText(row), say(n, COUNTS), shareOf(n, countedRows(c))]) }),
  summary: (c) => told(c, () => {
    const rows = numbersOf(c), top = rows.indexOf(most(rows)), end = (row, i) => c.xText(row).split(" to ")[i];
    return [countOf(countedRows(c), "row") + " in " + countOf(c.rows, "range") + " from " + end(0, 0) + " to " + end(c.rows - 1, 1),
      "Most, " + say(rows[top], COUNTS) + ", from " + c.xText(top)];
  }, COUNTS),
};

// ── waterfall ──

// What each step did, and what it came to.
const stepsOf = (c) => c.view.series.map((s) => s.y);

// What a step is: a rise, a fall, or a total, with its look. The author's own words and colours for
// the three are under those names.
function stepOf(c, row) {
  const v = numbersOf(c)[row];
  const [name, colour] = !num(v) ? ["total", "grey"] : v < 0 ? ["fall", "orange"] : ["rise", "blue"];
  return lookOf(c, name, colour);
}

// A change always has its sign, so that its colour is not the only thing that says which way it went.
const signed = (v, opt, write = say) => write(v, v > 0 ? { ...opt, prefix: "+" + (opt.prefix || "") } : opt);

function drawWaterfall(c, g) {
  const [change, total] = stepsOf(c), words = c.opt.labels !== false && c.w >= 240;
  // From the total before it to the one after it; a total stands on zero, as the first change does.
  const foot = (row) => (num(change[row]) && row ? total[row - 1] : 0);
  const hi = Math.max(0, most(total)), lo = Math.min(0, least(total)), room = words ? (18 * (hi - lo)) / Math.max(60, c.h - 60) : 0;
  const p = plane(c, { values: [hi && hi + room, lo && lo - room], zero: true, solid: true });
  const thick = p.thick = Math.min(p.band * 0.74, 56);
  // All of them in full or all of them short, so that they are read against each other.
  const said = (write) => total.map((sum, row) => (num(change[row]) ? signed(change[row], c.opt, write) : write(sum, c.opt)));
  const free = 2 * p.band - thick - 10, full = said(say), texts = full.every((text) => wide(text) <= free) ? full : said(inShort);
  for (let row = c.first; row <= c.last; row++) {
    if (!num(total[row])) continue;
    const isTotal = !num(change[row]), down = (isTotal ? total : change)[row] < 0, look = stepOf(c, row);
    const x = p.x(row), end = p.y(total[row]);
    const node = sv("path", { d: block(p, x - thick / 2, thick, p.y(foot(row)), end, down),
                              fill: paintOf(c, look, "solid", down ? "down" : "up") });
    g.append(mark(c, node, row, isTotal ? 1 : 0, x, end));
    // What it came to is where the next one starts.
    if (row < c.last) g.append(sv("path", { class: "carry", d: "M" + px(x + thick / 2) + " " + px(end) + "H" + px(p.x(row + 1) - thick / 2) }));
    if (words && wide(texts[row]) <= free) write(c, texts[row], x, end + (down ? 14 : -6), "middle", "value");
  }
}

CHARTS.waterfall = {
  title: "Waterfall",
  draw: drawWaterfall,
  hues: "one",
  columns: 6,
  height: 240,
  say: (c, { row }) => {
    const [change, total] = stepsOf(c).map((y) => y[row]), look = stepOf(c, row), all = lookOf(c, "total", "grey");
    return { head: headOf(c, row),
      rows: (num(change) ? [{ look, name: look.label, value: signed(change, c.opt), series: 0 }] : [])
        .concat({ look: all, name: all.label, value: say(total, c.opt), series: 1 }) };
  },
  table: (c) => {
    const [change, total] = stepsOf(c);
    return { head: [nameOfX(c), c.names[0], lookOf(c, "total", "grey").label],
             rows: change.map((v, row) => [c.xText(row), signed(v, c.opt), say(total[row], c.opt)]) };
  },
  summary: (c) => told(c, () => {
    const [change, total] = stepsOf(c), last = c.rows - 1, known = change.filter(num);
    if (!num(total[last])) return "No numbers";
    const at = (v) => signed(v, c.opt) + " at " + c.xText(change.indexOf(v)), up = most(known), down = least(known);
    return [(num(change[0]) ? "From 0" : "From " + say(total[0], c.opt) + " at " + c.xText(0)) +
      " to " + say(total[last], c.opt) + " at " + c.xText(last) + ", in " + countOf(known.length, "change"),
      up > 0 && "Largest rise " + at(up), down < 0 && "Largest fall " + at(down)];
  }),
};

// ── scatter ──

// How large each point is: one size for all, smaller in a crowd, or an area that is its number.
function radii(c) {
  const { size } = c.view.points || {}, n = c.rows;
  if (!c.opt.size) return () => (n <= 100 ? 5 : n <= 400 ? 4 : 3);
  const top = most(size.filter(num)), largest = Math.max(8, Math.min(30, Math.min(c.w, c.h) / 9));
  // Nothing at all is still a place that something is in.
  return (row) => (size[row] > 0 ? Math.max(2, largest * Math.sqrt(size[row] / top)) : 2);
}

function drawScatter(c, g) {
  const y = numbersOf(c), { group = [] } = c.view.points || {}, r = radii(c), sized = !!c.opt.size;
  c.axis.round = true;
  // Small ones over large ones, or a large one would hide them.
  const order = y.map((_, row) => row).slice(c.first, c.last + 1).sort((a, b) => r(b) - r(a));
  // Far enough from the ends for the whole of each point, and not under zero when no number is.
  const lo = least(y), each = (most(y) - lo) / Math.max(40, c.h - 100);
  const p = plane(c, { values: order.flatMap((row) => [y[row] + each * r(row), Math.max(lo < 0 ? -Infinity : 0, y[row] - each * r(row))]),
                       zero: false, solid: false, margin: (r(order[0]) + 2) / Math.max(40, c.w - 60) });
  c.nearest = c.guide = null;          // it is a point that is read, and not a place along x
  // Where the area is a number every point is a circle, because no eye compares a triangle's with a
  // square's, and what tells its group is a small shape in the middle of it.
  for (const row of order) {
    const i = group[row] || 0, { solid } = c.looks[i], x = p.x(row), at = p.y(y[row]), hollow = i > 3 && !sized;
    const node = sv("path", { class: hollow ? "dot hollow" : "dot", stroke: solid,
      fill: hollow ? "var(--panel)" : paintOf(c, c.looks[i]), d: shape(sized ? 0 : i, x, at, r(row)) });
    g.append(mark(c, node, row, i, x, at));
    // Among points of one size the nearest is meant, and among others the one that is pointed at.
    if (sized) c.hits[c.hits.length - 1].r = r(row);
    else node.setAttribute("pointer-events", "none");
    if (sized && c.opt.by && r(row) > 6) {
      g.append(mark(c, sv("path", { class: "heart", stroke: solid, fill: i > 3 ? "none" : solid, d: shape(i, x, at, 3) }), null, i));
    }
  }
  // The one that is read is seen whole, however many are over it.
  c.tell = () => {
    const read = c.at && c.marks.find((m) => m.row === c.at.row);
    if (read) c.over.appendChild(read.node.cloneNode()).setAttribute("class", "dot at");
  };
}

// What a point has beside its place: its name, then its group.
function calledPoint(c, row) {
  const { names = [], group = [] } = c.view.points || {};
  return [names[row], c.opt.by && c.looks[group[row]] ? c.looks[group[row]].label : null];
}

// And its numbers, each with what it is.
function pointSaid(c, row) {
  const { size } = c.view.points || {};
  return [[nameOfX(c), c.xText(row)], [c.opt.y_title || c.names[0], say(numbersOf(c)[row], c.opt)]]
    .concat(size ? [[c.opt.size, say(size[row], COUNTS)]] : []);
}

CHARTS.scatter = {
  title: "Scatter plot",
  draw: drawScatter,
  hues: "series",
  columns: 6,
  height: 260,
  swatch: "shape",
  // Two points can have one x. A name finds the same one again when its numbers have changed.
  place: (c, row) => (c.opt.name ? calledPoint(c, row) : pointSaid(c, row).map(([, said]) => said)).join(" "),
  say: (c, { row, series }) => {
    const { group = [] } = c.view.points || {};
    return { head: calledPoint(c, row).concat(c.called[row]), rows: pointSaid(c, row).map(([name, value], i) => (
      { name, value, series, look: i ? null : c.looks[group[row] || 0] })) };
  },
  table: (c) => {
    const has = [c.opt.name, c.opt.by], one = (row) => calledPoint(c, row).filter((_, i) => has[i]).concat(pointSaid(c, row).map(([, said]) => said));
    return { head: has.filter(Boolean).concat(pointSaid(c, 0).map(([name]) => name)), rows: numbersOf(c).map((_, row) => one(row)) };
  },
  summary: (c) => told(c, () => {
    const y = numbersOf(c);
    return [countOf(c.rows, "point") + (c.opt.by ? " in " + countOf(c.looks.length, "group") : ""),
      listOf(c.opt.x)[0] + " from " + c.xText(0) + " to " + c.xText(c.rows - 1),
      c.names[0] + " from " + say(least(y), c.opt) + " to " + say(most(y), c.opt)];
  }),
  note: (c) => {
    const size = listOf((c.view.points || {}).size).filter(num);
    return size.length ? "The area of a point is its " + c.opt.size + ". The largest is " + say(most(size), COUNTS) + "." : null;
  },
};
