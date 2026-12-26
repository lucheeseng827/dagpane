// ── charts: heatmap and calendar ──────────────────────────────────────────────────────
//
// Cells whose colour is the number. `ramp` makes the colours, and the key over the drawing says
// which numbers its two ends stand for. A cell with no number is an outline and never the palest
// colour, because nothing measured and very little are different answers.

// The path of a cell, in the place at (x, y) that is `a` wide and `b` tall, with a gap around it. The
// line of an outline is half inside, or it would be larger than the cells beside it.
function cell(x, y, a, b, line = 0) {
  const size = Math.min(a, b), gap = Math.min(3, size * 0.16) + line, r = Math.min(ROUND, size * 0.2);
  const w = Math.max(0.5, a - gap - 2 * r), h = Math.max(0.5, b - gap - 2 * r);
  const turn = (...to) => "q" + to.map(px).join(" ");
  return "M" + px(x + gap / 2 + r) + " " + px(y + gap / 2) + "h" + px(w) + turn(r, 0, r, r) + "v" + px(h) + turn(0, r, -r, r) +
    "h" + px(-w) + turn(-r, 0, -r, -r) + "v" + px(-h) + turn(0, -r, r, -r) + "z";
}

function cellOf(c, v, ...place) {
  return num(v) ? sv("path", { class: "cell", d: cell(...place), fill: c.ramp.at(v) }) : sv("path", { class: "empty", d: cell(...place, 1) });
}

// ── the heatmap ──

// The columns of a heatmap are names, in the order the server put them. When every one of them is a
// date they are written as dates are in any other chart, which is also when the server calls a
// column one of dates.
const DATE = /^\d{4}-\d\d(-\d\d([T ][\d:.]+(Z|[+-][\d:]+)?)?)?$/i;
function datesOf(c) {
  const { names } = c.view.x, at = names.map((s) => (DATE.test(s) ? momentOf(s) : NaN));
  if (!at.every(num)) return null;
  const long = most(names, (s) => s.length);
  return { type: long > 10 ? "seconds" : long > 7 ? "days" : "months", at };
}

function drawHeatmap(c, g) {
  const { opt, w, h, rows } = c, { series } = c.view, worded = opt.axes !== false && w >= 150;
  const l = worded ? Math.min(w * 0.4, most(c.names, (s) => wide(s.slice(0, 200))) + 10) : 0;
  const a = (w - l) / rows, b = (h - (worded ? 20 : 0)) / series.length;
  const x = (row) => l + a * (row + 0.5), y = (i) => b * (i + 0.5), numbers = [];
  // The most there can be, 366 by 60, take 280 ms as a shape each and 80 as a path for each colour. They
  // have no outlines then: a place with nothing in it is the card, and still no pale colour.
  const paths = rows * series.length > 4000 ? new Map() : null;
  series.forEach((s, i) => s.y.forEach((v, row) => {
    if (paths) {
      mark(c, null, row, i, x(row), y(i));
      if (num(v)) paths.set(c.ramp.at(v), (paths.get(c.ramp.at(v)) || "") + cell(l + a * row, b * i, a, b));
    } else {
      g.append(mark(c, cellOf(c, v, l + a * row, b * i, a, b), row, i, x(row), y(i)));
    }
    if (!opt.labels || !num(v) || w < 240 || b < 15) return;
    const text = fitted(v, opt, a - 8);
    // `--on` is what it is written on: the stylesheet picks black or white by it.
    if (text) numbers.push(sv("text", { class: "on", x: px(x(row)), y: px(y(i) + 4), "text-anchor": "middle", style: "--on:" + c.ramp.at(v) }, text));
  }));
  for (const [fill, d] of paths || []) g.append(mark(c, sv("path", { d, fill }), null, 0));
  g.append(...numbers);
  if (!worded) return;
  const each = Math.ceil(12 / b), dates = datesOf(c), axis = dates || c.axis;
  for (let i = 0; i < series.length; i += each) wordIn(c.back, l - 8, y(i) + 4, "end", clip(c.names[i], l - 10));
  for (const [at, text] of wordsAlong({ ...c, axis }, { box: { l, r: w }, band: a, x }, true)) wordIn(c.back, at, h - 4, "middle", text);
}

// A column of a heatmap, or one cell of it. Many numbers are too many to read out one after another,
// so a tall column says its two ends until one of its cells is chosen.
function sayHeatmap(c, at) {
  const all = c.view.series.map((s, i) => ({ name: c.names[i], value: say(s.y[at.row], c.opt), series: i, y: s.y[at.row] }));
  const dates = datesOf(c), text = { months: monthText, days: dayText, seconds: secondText };
  const head = [dates ? text[dates.type](dates.at[at.row]) : c.xText(at.row)];
  if (at.series !== null) return { head, rows: [all[at.series]] };
  if (all.length <= 12) return { head, rows: all };
  const some = all.filter((r) => num(r.y)).sort((p, q) => q.y - p.y);
  return { head: head.concat("Highest and lowest of " + some.length), rows: some.length > 1 ? [some[0], some[some.length - 1]] : some };
}

// ── the calendar ──
//
// A column for each week, which starts on a Monday, and a cell for each day. Every date is the
// midnight in UTC that it begins with, in seconds.
DATE_SHAPES.weekday = { weekday: "short" };
const DAY_LEAST = 9;                  // pixels: a day smaller than this is hard to point at
const DAY_MOST = 28;
const STRIPS_APART = 10;

// 1970 began on a Thursday, and its first Monday was the fifth of January.
const weekOf = (s) => Math.floor((s / DAY + 3) / 7);
const weekday = (i) => dateText((4 + i) * DAY, "weekday");
const monthOf = (s) => yearOf(s) * 12 + new Date(s * 1000).getUTCMonth();
const monthAt = (m) => Date.UTC(Math.floor(m / 12), m % 12, 1) / 1000;

// How a calendar is laid out in `w` by `h` pixels.
//   strips   its days, as [from, to] for each strip of weeks
//   l        the room left of them for the names of the days     over   and over them, of the months
//   a, b     how wide and how tall a day is
// It is one strip when that is a year or less. Otherwise a strip is a year from January, so that a
// month is under itself, or some months of one, whichever is the first to have days of a fair size.
function calendarIn(c, w, h) {
  const { at } = c.axis, first = at[0], last = at[at.length - 1], worded = c.opt.axes !== false && w >= 150;
  const l = worded ? most([0, 2, 4].map(weekday).concat("0000"), wide) + 8 : 0, over = worded ? 18 : 0;
  let best = null;
  for (const months of [0, 12, 6, 4, 3, 2, 1]) {
    const strips = months ? [] : [[first, last]];
    for (let m = months === 12 ? monthOf(first) - (monthOf(first) % 12) : monthOf(first); months && m <= monthOf(last); m += months) {
      strips.push([monthAt(m), monthAt(m + months) - DAY]);
    }
    const weeks = most(strips, ([from, to]) => weekOf(to) - weekOf(from) + 1), each = (w - l) / weeks;
    const b = Math.max(1, Math.min(DAY_MOST, each, ((h + STRIPS_APART) / strips.length - STRIPS_APART - over) / 7));
    if (!best || b > best.b) best = { strips, l, over, a: Math.min(3 * b, each), b };
    // The height was rounded to a pixel, and must not come out as a day too small.
    if (b + 0.1 >= DAY_LEAST && (months || weeks <= 54)) break;
  }
  return best;
}

function drawCalendar(c, g) {
  const { at } = c.axis, { y } = c.view.series[0], first = at[0], last = at[at.length - 1];
  const { strips, l, over, a, b } = calendarIn(c, c.w, c.h);
  const rowOf = new Map(at.map((s, row) => [s, row]));
  strips.forEach(([from, to], i) => {
    const t = i * (over + 7 * b + STRIPS_APART) + over, start = Math.max(from, first), end = Math.min(to, last);
    const x = (s) => l + (weekOf(s) - weekOf(from)) * a, down = (s) => t + (s / DAY + 3 - 7 * weekOf(s)) * b;
    for (let s = start; s <= end; s += DAY) {
      const row = rowOf.get(s), node = cellOf(c, row === undefined ? null : y[row], x(s), down(s), a, b);
      // A day with no row is there to be seen, and there is nothing to read in it.
      g.append(row === undefined ? node : mark(c, node, row, 0, x(s) + a / 2, down(s) + b / 2));
    }
    // A line between two months: down the side of the last full week, and round the first of the next.
    const months = [[x(start), [dateText(start, "month")]]];
    for (let m = monthOf(start) + 1; monthAt(m) <= end; m++) {
      const s = monthAt(m), left = x(s), top = down(s), round = top > t && weekOf(end) > weekOf(s);
      const d = "M" + px(top > t ? left + a : left) + " " + px(round ? t : top) + "V" + px(top) + "H" + px(left) + "V" + px(t + 7 * b);
      c.back.append(sv("path", { class: "month", d }));
      months.push([round ? left + a : left, m % 12 ? [dateText(s, "month")] : [dateText(s, "monthYear"), dateText(s, "year")]]);
    }
    if (!over) return;
    wordIn(c.back, 0, t - 6, null, dateText(start, "year"), "year");
    for (const k of b >= 6 ? [0, 2, 4] : [0]) wordIn(c.back, 0, t + (k + 0.5) * b + 4, null, weekday(k));
    // The first month may be a few days, and is left out when the next begins before it is said. A
    // January without room for its year and its name is its year.
    let clear = 0;
    months.forEach(([left, words], k) => {
      const next = k + 1 < months.length ? months[k + 1][0] - 6 : c.w;
      const text = words.find((s) => left + wide(s) <= next) || (k ? words[words.length - 1] : "");
      if (!text || left < clear || left + wide(text) > c.w) return;
      wordIn(c.back, left + 1, t - 6, null, text);
      clear = left + wide(text) + 6;
    });
  });
}

CHARTS.heatmap = {
  title: "Heatmap", draw: drawHeatmap, hues: "ramp", columns: 12, say: sayHeatmap,
  height: (c) => 20 + 24 * c.view.series.length,
};
CHARTS.calendar = {
  title: "Calendar", draw: drawCalendar, hues: "ramp", columns: 12,
  say: (c, at) => ({ head: [dateText(c.axis.at[at.row], "weekday") + ", " + c.xText(at.row)],
                     rows: [{ name: c.names[0], value: say(c.view.series[0].y[at.row], c.opt) }] }),
  height: (c) => {
    const { strips, over, b } = calendarIn(c, c.el.clientWidth, Infinity);
    return strips.length * (over + 7 * b + STRIPS_APART) - STRIPS_APART;
  },
};
