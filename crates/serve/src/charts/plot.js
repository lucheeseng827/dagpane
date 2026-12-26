// ── charts: lines and bars ─────────────────────────────────────────────────────────────

// One x and one value axis: the grid, the words along both, the titles, and what the author
// marked. It draws those behind and in front of the marks and returns where the marks go.
//   o.values   the numbers that must fit
//   o.zero     the axis starts at zero, because the length of a mark is its number
//   o.solid    a mark has a thickness, so a row on a scale needs room to both sides of it, and a
//              goal has to be seen across it
//   o.lying    the values run to the right and the rows down: a bar chart is a column chart
//              turned over, and `at` is where it turns
//   o.margin   a share of the scale to leave empty at both ends
//   o.unit     how the values are written, if not as the chart says
//   o.full     no number is written past the end of a mark
// What it returns, with `u` a place along x and `v` one along the values, both in pixels:
//   x(row) y(value)   the place of a row, and of a number
//   place(n)          the place of a number, or of a date in seconds, on a scale
//   band              how much room each row has
//   zero              the place of zero, or of the end of the axis nearest to it
//   at(u, v)          the point [x, y]
//   thick             how wide a bar is, set by what draws bars
//   box               the edges the marks stay inside: { l, t, r, b }
function plane(c, o) {
  const { opt, w, h } = c, lying = !!o.lying;
  // Words give way before the drawing does, in a low pane as in a narrow one.
  const worded = opt.axes !== false && w >= 150, along = worded && h >= 70, unit = o.unit || opt;
  const leftTitle = worded && h >= 110 && (lying ? opt.x_title : opt.y_title);
  const belowTitle = worded && h >= 110 && (lying ? opt.y_title : opt.x_title);
  const goals = listOf(opt.marks).flatMap((m) => listOf(m.y)).filter(num);

  const named = listOf(opt.marks).some((m) => m.label && (lying ? num(listOf(m.y)[0]) : m.x !== undefined)) && w >= 240;
  const box = { t: (leftTitle ? 26 : 8) + (named ? 16 : 0), b: h - (along ? 22 : 6) - (belowTitle ? 18 : 0) };
  box.b = Math.max(box.t + 10, box.b);
  let t, l;
  if (lying) {
    const names = [];
    for (let row = c.first; row <= c.last; row++) names.push(c.xText(row));
    l = worded ? Math.min(w * 0.4, most(names, (s) => wide(s.slice(0, 200))) + 10) : 2;
    t = ticks(...reach(c, o, goals, w - l - 12), Math.max(1, (w - l - 12) / 90));
  } else {
    t = ticks(...reach(c, o, goals, box.b - box.t), Math.max(1, (box.b - box.t) / 50));
  }
  const words = worded ? t.at.map((v) => tickText(v, t, unit)) : [], widest = most(words, wide);
  box.l = Math.min(lying ? l : worded ? widest + 10 : 2, w - 20);
  // The last of the words under a lying chart is centred on its end.
  box.r = Math.max(box.l + 10, w - (!worded ? 2 : lying ? Math.max(12, widest / 2) : 12));

  const at = (u, v) => (lying ? [v, u] : [u, v]);
  const [from, to] = lying ? [box.t, box.b] : [box.l, box.r];
  const [foot, end] = lying ? [box.l, box.r] : [box.b, box.t];
  const y = (v) => foot + ((end - foot) * (v - t.lo)) / (t.hi - t.lo);
  const p = { ...alongX(c, from, to, o), y, at, box, lying, solid: o.solid, zero: y(Math.max(t.lo, Math.min(t.hi, 0))) };

  const rule = (name, v) => sv("path", { class: name, d: "M" + [...at(from, y(v)), ...at(to, y(v))].map(px).join(" ") });
  if (opt.grid !== false) for (const v of t.at) if (v !== 0) c.back.append(rule("rule", v));
  if (t.lo <= 0 && t.hi >= 0 && (o.zero || opt.grid !== false)) {
    c.back.append(rule(o.zero || t.lo < 0 ? "zero" : "rule", 0));
  }
  if (worded) {
    const word = (...where) => wordIn(c.back, ...where);
    // Every tick, or as many apart as lets the words of each stand clear of the next.
    const every = Math.ceil((lying ? widest + 8 : 12) / Math.abs(y(t.at[1]) - y(t.at[0])));
    t.at.forEach((v, i) => {
      if (i % every) return;
      if (!lying) word(box.l - 8, y(v) + 4, "end", words[i]);
      else if (along) word(y(v), box.b + 16, "middle", words[i]);
    });
    if (lying) {
      const each = Math.max(1, Math.ceil(12 / p.band));
      for (let row = c.first; row <= c.last; row += each) {
        word(box.l - 8, p.x(row) + 4, "end", clip(c.xText(row), box.l - 10));
      }
    } else if (along) {
      for (const [x, text] of wordsAlong(c, p, o.solid)) word(x, box.b + 16, "middle", text);
    }
    if (leftTitle) word(0, 11, "start", clip(leftTitle, w), "title");
    if (belowTitle) word((box.l + box.r) / 2, h - 4, "middle", clip(belowTitle, w), "title");
  }
  c.left = box.l;

  // Read by place: whichever row the pointer is nearest to, and a thin line where that is.
  c.lying = lying;
  c.nearest = (mx, my) => {
    let best = c.first;
    for (let row = c.first; row <= c.last; row++) {
      const want = lying ? my : mx;
      if (Math.abs(p.x(row) - want) < Math.abs(p.x(best) - want)) best = row;
    }
    return best;
  };
  c.guide = (row) => [...at(p.x(row), end), ...at(p.x(row), foot)];
  drawMarks(c, p, unit);
  brushOf(c, p);
  return p;
}

// The lowest and the highest number the values' axis must take in, when it is `room` pixels long.
// `min`, `max` and the goals can stretch it and never cut it, and a number written at the end of
// a mark needs room there too.
function reach(c, o, goals, room) {
  const { opt } = c, must = goals.concat([opt.min, opt.max].filter(num), o.zero ? [0] : []);
  let lo = Math.min(least(o.values), least(must)), hi = Math.max(most(o.values), most(must));
  if (o.zero && lo === hi) return [0, 1];
  if (opt.labels === true && !o.full && c.w >= 240) {
    const words = o.lying ? most(o.values, (v) => wide(say(v, o.unit || opt))) + 8 : 16;
    const more = (hi - lo) * Math.min(0.5, words / Math.max(1, room - words));
    if (hi > 0 || !o.zero) hi += more;
    if (lo < 0) lo -= more;
    else if (!o.zero) lo = Math.max(0, lo - more);     // no axis under zero for numbers that are not
  }
  return [lo, hi];
}

// The rows along x, between two edges: names in equal bands, and numbers and dates where they
// fall, so a week with no row is a week of nothing.
function alongX(c, from, to, o) {
  const { axis, first, last } = c, room = to - from, count = last - first + 1;
  if (axis.type === "names") {
    const band = room / count;
    return { band, x: (row) => from + band * (row - first + 0.5), place: null };
  }
  const edges = axis.type === "edges", at = axis.at.slice(first, last + (edges ? 2 : 1));
  const lo = least(at), hi = most(at);
  let gap = Infinity;
  for (let i = 1; i < at.length; i++) if (at[i] > at[i - 1]) gap = Math.min(gap, at[i] - at[i - 1]);
  if (gap === Infinity) {
    const middle = from + room / 2;
    return { band: Math.min(room, 80), x: () => middle, place: () => middle, lo, hi };
  }
  const pad = (o.solid && !edges ? gap / 2 : 0) + (o.margin || 0) * (hi - lo);
  const place = (n) => from + (room * (n - lo + pad)) / (hi - lo + 2 * pad);
  const x = edges ? (row) => place((axis.at[row] + axis.at[row + 1]) / 2) : (row) => place(axis.at[row]);
  return { band: (room * gap) / (hi - lo + 2 * pad), x, place, lo, hi };
}

// The words under an upright chart: [[x, text], …], as many as there is room for. A name that has
// no room is left out and never turned on its side: it is in the tooltip and the table.
function wordsAlong(c, p, solid) {
  const { axis, first, last } = c, room = p.box.r - p.box.l;
  const out = [];
  let end = -Infinity;
  // Centred on its place, but not over the edge of the drawing, and not over the one before.
  const put = (x, text) => {
    const half = wide(text) / 2, middle = Math.max(half, Math.min(c.w - half, x));
    if (!text || middle - half < end + 8) return false;
    end = middle + half;
    out.push([middle, text]);
    return true;
  };
  if (axis.type === "names") {
    const names = c.view.x.names, room = Math.max(96, p.band - 8);
    const widths = names.map((s) => Math.min(room, wide(s.slice(0, 200))));
    // Every one of them, or every second, or as many apart as lets each stand clear of the next.
    const clear = (each) => {
      for (let row = first; row + each <= last; row += each) {
        if ((widths[row] + widths[row + each]) / 2 + 8 > p.band * each) return false;
      }
      return true;
    };
    let each = 1;
    while (each < last - first && !clear(each)) each += 1;
    for (let row = first; row <= last; row += each) put(p.x(row), clip(names[row], room));
    return out;
  }
  const time = axis.type !== "numbers" && axis.type !== "edges";
  if (axis.type === "edges" || !solid) {
    const want = room / (axis.type === "seconds" ? 110 : time ? 84 : 72);
    const round = (many) => (time ? timeTicks(p.lo, p.hi, many)
      : ((t) => t.at.map((v) => [v, tickText(v, t, axis.unit || {})]))(ticks(p.lo, p.hi, many))).filter(([v]) => v >= p.lo && v <= p.hi);
    let inside = round(want);
    // One alone does not say how far apart anything is.
    if (inside.length < 2) inside = round(2 * want);
    // Round moments, unless every row can have its own words or hardly any moment falls inside.
    if (axis.type === "edges" || ((axis.round || last - first + 1 > want) && inside.length > 1)) {
      for (const [v, text] of inside) put(p.place(v), text);
      return out;
    }
  }
  // Columns are named by their own dates: a round one may have no column over it.
  const count = last - first + 1, spread = count > 1 ? (p.x(last) - p.x(first)) / (count - 1) : room;
  const apart = count > 1 ? (axis.at[last] - axis.at[first]) / (count - 1) : 0;
  const words = (row, before) => (time ? shortDate(axis.at[row], before, axis.type) : c.xText(row));
  const turns = time && yearOf(axis.at[first]) !== yearOf(axis.at[last]);
  let widest = 0;
  for (let row = first; row <= last; row++) widest = Math.max(widest, wide(words(row, axis.at[row])));
  const each = Math.max(1, Math.ceil((widest + 22) / spread));
  const type = axis.type === "seconds" && apart * each >= DAY ? "days" : axis.type;
  // Hours are named at round ones, so that a midnight among them is there to be named by its day.
  const hour = type === "seconds" && TIME_STEPS.find((s) => s >= apart * each * 0.99);
  const round = hour && axis.at.some((s) => s % hour === 0);
  let before = null;
  for (let row = first; row <= last; row++) {
    const s = axis.at[row];
    if (round ? s % hour : (row - first) % each) continue;
    if (put(p.x(row), time ? shortDate(s, before, type, turns) : c.xText(row))) before = s;
  }
  return out;
}

// A date under a column, when `before` was the one before it. The year is said when it changes, and
// by the first of them all when it is going to (`turns`), or when that is a month.
function shortDate(s, before, type, turns) {
  const turned = before === null ? turns || type === "months" : yearOf(s) !== yearOf(before);
  if (type === "months") return dateText(s, turned ? "monthYear" : "month");
  if (type === "seconds" && s % DAY) return dateText(s, s % 60 ? "timeSeconds" : "time");
  return dateText(s, turned ? "date" : "day");
}

// ── goals, moments and bands ──

function drawMarks(c, p, unit) {
  const goals = c.front.appendChild(sv("g"));         // under every word that comes after
  for (const m of listOf(c.opt.marks)) {
    const level = m.y !== undefined, ends = listOf(level ? m.y : m.x);
    const span = level ? ends.map(p.y) : spanOnX(c, p, ends);
    if (!span || !span.every(isFinite)) continue;      // not on this axis, and the note says so
    const { l, t, r, b } = p.box, upright = level === p.lying;
    if (!level && m.label) {
      // Read with the rows it is on, too: beside others there may be no room for its name.
      const [from, to] = [least(span) - 1, most(span) + 1];
      for (let row = c.first; row <= c.last; row++) {
        if (p.x(row) >= from && p.x(row) <= to) c.called[row] = (c.called[row] || []).concat(m.label);
      }
    }
    const colour = m.color ? ink(m.color) : null;
    // A band goes behind what it is about, and a line in front of it.
    if (span.length > 1) {
      const from = Math.min(...span), size = Math.max(2, Math.abs(span[1] - span[0]));
      c.back.prepend(sv("rect", { class: "band", fill: colour || "var(--c-grey)", ...(upright
        ? { x: px(from), y: px(t), width: px(size), height: px(b - t) }
        : { x: px(l), y: px(from), width: px(r - l), height: px(size) }) }));
    } else {
      const d = "M" + (upright ? [span[0], t, span[0], b] : [l, span[0], r, span[0]]).map(px).join(" ");
      // Over a bar it has an edge of the card's colour: a grey line, or one in the colour of the bar,
      // is not seen across it. A thin line it would only cut.
      if (p.solid) goals.append(sv("path", { class: "edge", d }));
      goals.append(sv("path", { class: "goal", d, stroke: colour || "var(--muted)" }));
    }
    const words = [m.label, level && ends.length === 1 ? say(ends[0], unit) : null].filter(Boolean).join(" ");
    if (!words || c.w < 240) continue;
    if (upright) {
      // Above the plot, over its line or the middle of its band; a second row when that is taken.
      const text = clip(words, c.w / 2), x = (span[0] + span[span.length - 1]) / 2;
      write(c, text, x, t - 6, "middle", "goal-name") || write(c, text, x, t + 12, "middle", "goal-name");
    } else {
      // At one end of its line or its band, on whichever side is clear: known once there are marks.
      // Not under the foot of the plot, where the words of the axis are.
      const text = clip(words, r - l), above = Math.min(...span) - 6, below = Math.min(...span) + 15;
      const heights = (span.length > 1 ? [below, above] : [above, below]).filter((y) => y >= t + 4 && y <= b - 3);
      c.later.push(() => {
        const places = heights.flatMap((y) => [[r, y, "end"], [l + 6, y, "start"]]);
        for (const [x, y, side] of places.sort((a, b) => covered(c, p, text, ...a) - covered(c, p, text, ...b))) {
          if (write(c, text, x, y, side, "goal-name")) break;
        }
      });
    }
  }
}

// How many marks some words would be written over.
function covered(c, p, text, x, y, side) {
  const l = side === "end" ? x - wide(text) : x, r = l + wide(text);
  // A bar is thick along x and ends where its number is.
  const thick = p.thick ? p.thick / 2 + 2 : 6, end = p.thick ? 3 : 6, [dx, dy] = p.at(thick, end);
  return c.hits.filter((h) => {
    // A bar is all of the way back to zero, and a point of a line is itself.
    const foot = !p.thick ? [h.x, h.y] : p.lying ? [p.zero, h.y] : [h.x, p.zero];
    return Math.min(h.x, foot[0]) - dx < r && Math.max(h.x, foot[0]) + dx > l &&
      Math.min(h.y, foot[1]) - dy < y + 3 && Math.max(h.y, foot[1]) + dy > y - 11;
  }).length;
}

// One or two places along x, in pixels, or null when they are not on this axis. A pair on a row
// that has a thickness covers the whole of both ends.
function spanOnX(c, p, ends) {
  const thin = ["line", "area", "scatter", "histogram"].includes(c.opt.kind);
  const half = ends.length > 1 && !thin ? p.band / 2 : 0;
  if (!p.place) {
    const rows = ends.map((name) => c.view.x.names.indexOf(String(name)));
    if (rows.some((row) => row < c.first || row > c.last)) return null;
    const places = rows.map(p.x).sort((a, b) => a - b);      // names may be given either way round
    return ends.length > 1 ? [places[0] - p.band / 2, places[1] + p.band / 2] : places;
  }
  const dated = ["days", "months", "seconds"].includes(c.axis.type);
  const at = ends.map((v) => (dated ? momentOf(v) : Number(v)));
  if (!at.every(num) || at[0] > p.hi || at[at.length - 1] < p.lo) return null;
  if (at.length === 1) return [p.place(at[0])];
  return [p.place(Math.max(p.lo, at[0])) - half, p.place(Math.min(p.hi, at[1])) + half];
}

// A date as an author writes one, in seconds, read as `iso_seconds` reads it on the server: a space
// does for the T, a zone may be `+02`, and a time with none is UTC and never the viewer's own.
function momentOf(said) {
  const [day, time] = String(said).trim().toUpperCase().split(/[T ]/);
  if (time === undefined) return Date.parse(day) / 1000;
  const [, clock, hours, minutes] = /^([\d:.]+)(?:Z|([+-]\d\d)(?::?(\d\d))?)?$/.exec(time) || [];
  return Date.parse(day + "T" + clock + (hours ? hours + ":" + (minutes || "00") : "Z")) / 1000;
}

// Words in front of the marks, if nothing was written there before. Says whether they were.
function write(c, text, x, y, side, name) {
  const width = wide(text) + 6;
  if (side === "middle") x = Math.max(c.left + width / 2, Math.min(c.w - width / 2, x));
  const left = side === "middle" ? x - width / 2 : side === "end" ? x - width : x;
  const box = [left, y - 11, left + width, y + 3];
  if (c.words.some((o) => box[0] < o[2] && o[0] < box[2] && box[1] < o[3] && o[1] < box[3])) return false;
  c.words.push(box);
  wordIn(c.front, x, y, side, text, name);
  return true;
}

// How much room there is past the end of a bar that lies down: to the edge of the drawing, or back
// to the names if it runs that way.
const pastEnd = (c, p, end, down) => (down ? end - p.box.l : c.w - end) - 5;

// The number of a mark beside it: in full, or short, or not at all. Never cut.
function writeNumber(c, v, x, y, side, room, unit) {
  const text = fitted(v, unit, room);
  return !!text && write(c, text, x, y, side, "value");
}

// ── stacks ──
//
// The series of a row on top of each other. What they come to is drawn, so it is said as well, and a
// reader who adds up the parts has to get it: a third three times over is not 0.99.

const piled = (c) => c.opt.stack === true || c.opt.stack === "percent";

// Whether a series is drawn as a line. In a combo some are; the others are columns.
function isLine(c, i) {
  return ["line", "area"].includes(c.opt.kind) || listOf(c.opt.line).includes(c.view.series[i].name);
}

const inPile = (c, i) => piled(c) && (c.opt.kind === "area" || !isLine(c, i));

// The numbers of `parts` as they are written, and their sum. A part whose rounding took the most
// away is written one higher in its last digit, or one lower, until the written ones add up to the
// written sum. The server rounded them in the same way, to digits that are finer or as fine.
function addUp(parts, opt) {
  const sum = (list) => Number(list.reduce((a, b) => a + b, 0).toPrecision(15));
  // 120 is written whole, and 120.001 as 120.00: the same number to who adds it up.
  const written = (v) => say(v, { ...opt, prefix: "", suffix: "" }).replace(/\.0+$/, "");
  const total = sum(parts), want = written(total);
  // One in the last digit that `say` writes: see `plainNumber` and `shortNumber`.
  const units = parts.map((v) => {
    const size = Math.abs(v), three = Math.pow(10, Math.floor(Math.log10(size || 1)) - 2);
    if (opt.format === "compact" && size >= 1e4) return three;
    return num(opt.decimals) ? Math.pow(10, -opt.decimals) : size < 1 ? three : 0.01;
  });
  const out = parts.map((v, k) => sum([Math.round(v / units[k]) * units[k]]));
  let way = 0;
  for (let i = 0; i < 2 * parts.length && written(sum(out)) !== want; i++) {
    const was = way;
    way = total > sum(out) ? 1 : -1;
    // One step too far, and now back by a finer one, or it would go to and fro.
    const rank = (k) => (way === -was ? -units[k] : way * (parts[k] - out[k]));
    const worst = parts.map((_, k) => k).filter((k) => parts[k]).reduce((a, k) => (rank(k) > rank(a) ? k : a));
    out[worst] = sum([out[worst], way * units[worst]]);
  }
  return { parts: out, total };
}

// One row of a stack in words, by series: how much each part is, its share when the chart is of
// shares, and what they come to, or null when there are not two of them to add up.
function wordsOfPile(c, row, opt = c.opt) {
  const { series } = c.view, all = series.map((_, i) => i).filter((i) => inPile(c, i));
  const here = all.filter((i) => num(series[i].y[row])), amounts = here.map((i) => series[i].y[row]);
  const { parts, total } = addUp(amounts, opt), out = { amounts: [], shares: [], total: null };
  here.forEach((i, k) => { out.amounts[i] = say(parts[k], opt); });
  if (opt.stack === "percent" && total > 0) {
    const whole = addUp(amounts.map((v) => (100 * v) / total), { decimals: 0 }).parts;
    here.forEach((i, k) => { out.shares[i] = shareOf(amounts[k], total, whole[k]); });
  }
  if (all.length > 1 && here.length) out.total = say(total, opt);
  return out;
}

// Where each number starts and ends on the values' axis, by series and row, or null for a gap. In a
// stack it starts where the one under it ends, those below zero on the other side of it. A part
// with no row there takes no room and is no gap: it is [from, from, true].
function spansOf(c) {
  const { opt, view } = c, out = view.series.map(() => []), shares = opt.stack === "percent";
  const absent = view.series.map((s) => new Set(s.absent));
  for (let row = c.first; row <= c.last; row++) {
    let up = 0, down = 0, whole = 0;
    if (shares) view.series.forEach((s, i) => { if (inPile(c, i)) whole += s.y[row] || 0; });
    view.series.forEach((s, i) => {
      const v = s.y[row];
      if (!inPile(c, i)) out[i][row] = num(v) ? [0, v] : null;
      // Nothing is a part of nothing: there are no shares to draw.
      else if (shares && !whole) out[i][row] = null;
      else if (!num(v)) out[i][row] = absent[i].has(row) ? [up, up, true] : null;
      else {
        const size = shares ? (100 * v) / whole : v, from = v < 0 ? down : up;
        out[i][row] = [from, from + size];
        if (v < 0) down += size;
        else up += size;
      }
    });
  }
  return out;
}

// ── the drawings ──

function drawPlot(c, g) {
  const { opt, view } = c, spans = spansOf(c), values = [], shares = opt.stack === "percent";
  if (shares) values.push(100);
  for (const s of spans) for (let row = c.first; row <= c.last; row++) if (s[row]) values.push(s[row][1]);
  const lines = [], solid = [];
  view.series.forEach((_, i) => (isLine(c, i) ? lines : solid).push(i));
  const p = plane(c, { values, zero: opt.kind !== "line", solid: solid.length > 0, lying: opt.kind === "bar",
                       unit: shares ? { suffix: "%" } : opt, full: shares });
  if (solid.length) bars(c, g, p, spans, solid);
  if (lines.length) linesOf(c, g, p, spans, lines);
  // Said, and not only drawn otherwise.
  if (unfinished(c, c.last)) c.called[c.last] = (c.called[c.last] || []).concat("Provisional");
}

const unfinished = (c, row) => c.opt.provisional === true && row === c.rows - 1;

// Lines from left to right, and in an area what is between each of them and the one below.
function linesOf(c, g, p, spans, which) {
  const { opt } = c, area = opt.kind === "area", pile = area && piled(c), count = c.last - c.first + 1;
  const layers = [[], [], [], []];                     // back to front: fills, light, lines, dots
  const put = (layer, s, tag, attrs) => layers[layer].push(mark(c, sv(tag, attrs), null, s));
  const edges = pile ? edgesOf(c, p, spans) : null;
  const roomy = (p.box.r - p.box.l) / Math.max(1, count - 1) >= 8;
  for (const s of which) {
    const look = c.looks[s], points = [];
    // A row that is not this series' own is not a gap in it: the line goes on to its next number.
    const absent = new Set(c.view.series[s].absent);
    for (let row = c.first; row <= c.last; row++) {
      const span = spans[s][row];
      if (span) points.push([p.x(row), p.y(span[1]), row, span.length > 2]);
      else if (pile || !absent.has(row)) points.push(null);
    }
    const own = points.filter((q) => q && !q[3]);
    if (!own.length) continue;
    const stroke = paintOf(c, look, "solid", [p.box.l, p.box.r]);
    const fill = area && fillOf(c, p, s, stroke, own, pile ? own.map((q) => edges[s].at[q[2] - c.first][1]) : [p.zero]);
    for (const run of runsOf(points, (a, b) => !(a[3] && b[3]))) {
      // What the area stands on: the axis, or the edge of the part below.
      const floor = run.map((q) => (pile ? edges[s].at[q[2] - c.first] : [q[0], p.zero]));
      if (run.length === 1) {
        // A point alone between two gaps has nothing to be joined to, and is still a number.
        const [x, y, , bare] = run[0];
        if (bare) continue;
        if (area) put(2, s, "path", { class: "line", d: "M" + [x, floor[0][1], x, y].map(px).join(" "), stroke: look.solid });
        put(3, s, "circle", { class: "point", cx: px(x), cy: px(y), r: 4, fill: stroke });
        continue;
      }
      const slopes = pile ? run.map((q) => edges[s + 1].slopes[q[2] - c.first]) : slopesOf(run);
      const under = pile ? run.map((q) => edges[s].slopes[q[2] - c.first]) : run.map(() => 0);
      // The way to a number that is not finished is not finished either.
      const end = run.length - 1, sure = unfinished(c, run[end][2]) ? end - 1 : end;
      for (const [from, to] of sure === end ? [[0, end]] : [[0, sure], [sure, end]]) {
        if (from === to) continue;
        const part = (list) => list.slice(from, to + 1), last = to > sure;
        const d = trace(part(run), opt.curve, part(slopes));
        if (area) {
          const back = trace(part(floor).reverse(), opt.curve, part(under).reverse());
          put(0, s, "path", { class: last ? "area unsure" : "area", d: d + "L" + back.slice(1) + "Z", ...fill });
        }
        if (opt.glow) put(1, s, "path", { class: "glow", d, stroke });
        // Over columns a line has an edge of the card's colour, or it is lost among them.
        if (p.solid) put(2, s, "path", { class: "edge", d });
        put(2, s, "path", { class: "line", d, stroke,
                            "stroke-dasharray": last ? (look.dashed ? "0.1 5" : "3 6") : look.dashed ? "7 6" : null });
      }
    }
    const dotted = opt.dots === true && roomy ? own : opt.dots ? own.slice(-1) : [];
    for (const q of dotted) put(3, s, "circle", { class: "point", cx: px(q[0]), cy: px(q[1]), r: 4, fill: stroke });
    for (const q of own) mark(c, null, q[2], s, q[0], q[1]);
    if (opt.labels && !pile && c.w >= 240 && count <= 400) {
      points.forEach((q, i) => {
        if (!q) return;
        // Under a point that the line only goes up from, and else over it.
        const beside = [points[i - 1], points[i + 1]].filter(Boolean);
        const under = beside.length && beside.every((o) => o[1] < q[1]) && q[1] + 17 < p.box.b;
        writeNumber(c, spans[s][q[2]][1], q[0], under ? q[1] + 17 : q[1] - 9, "middle", 80, opt);
      });
    }
  }
  for (const layer of layers) g.append(...layer);
  // On a stack, what it comes to: a number at an edge inside it would be read as the edge's height.
  if (opt.labels && pile && opt.stack === true && c.w >= 240 && count <= 400) {
    const top = edges[edges.length - 1].at;
    for (let row = c.first; row <= c.last; row++) {
      const [x, y] = top[row - c.first], { total } = wordsOfPile(c, row);
      if (total) write(c, total, x, y - 9, "middle", "value");
    }
  }
}

// The edges between the parts of a stacked area, from the axis up: where each is at every row, and
// how steep it is there. Each is a smooth line that passes none of its own points. Two such lines
// can still cross between two rows where the part between them is thin, so at those rows all of them
// are made flatter together, by as much as keeps every part from being less than nothing.
function edgesOf(c, p, spans) {
  const rows = Array.from({ length: c.last - c.first + 1 }, (_, i) => c.first + i);
  const level = rows.map(() => 0), edges = [];
  for (const span of [null, ...spans]) {
    if (span) rows.forEach((row, i) => { if (span[row]) level[i] = span[row][1]; });
    const at = rows.map((row, i) => [p.x(row), p.y(level[i])]);
    edges.push({ at, slopes: slopesOf(at) });
  }
  rows.forEach((_, i) => {
    let ease = 1;
    for (let k = 1; k < edges.length; k++) {
      const [under, over] = [edges[k - 1], edges[k]], grows = under.slopes[i] - over.slopes[i];
      // A part that gets thinner has until the next row to reach nothing, and one that grows began
      // at the row before.
      const next = over.at[grows < 0 ? i + 1 : i - 1];
      if (!grows || !next) continue;
      const thick = under.at[i][1] - over.at[i][1], far = Math.abs(next[0] - over.at[i][0]);
      ease = Math.min(ease, (3 * thick) / (Math.abs(grows) * far));
    }
    for (const edge of edges) edge.slopes[i] *= ease;
  });
  return edges;
}

// What an area is filled with. One on its own fades towards the axis, so that the grid and any area
// behind it are still seen; the parts of a stack hide nothing, and are as strong as a column.
//   points  its numbers        floors  what is below them, in pixels
function fillOf(c, p, s, paint, points, floors) {
  const look = c.looks[s], pile = piled(c), how = look.fill || (pile ? "solid" : "gradient");
  // Softer than on a bar: there is much more of it.
  if (how === "hatched" || how === "dotted") return { fill: paintOf(c, look, how), "fill-opacity": pile ? 0.85 : 0.55 };
  const even = how === "solid" && (pile ? 0.82 : 0.28);
  if (even && look.colours.length === 1) return { fill: paint, "fill-opacity": even };
  // The colours run along it and the fade runs down it, and one gradient cannot do both. A mask is
  // also what is left of a gradient's fill-opacity on paper, where Chromium drops it.
  const id = c.id + "-fade" + s, top = Math.min(...floors, least(points, (q) => q[1]));
  const foot = Math.max(...floors, most(points, (q) => q[1])), zero = pile ? 1 : (p.zero - top) / (foot - top || 1);
  // Several of them are seen through each other.
  const strong = pile ? 0.95 : c.looks.length > 1 ? 0.36 : 0.48, stops = even ? [[0, even], [1, even]]
    : [[0, strong], [zero, pile ? 0.3 : 0.02], [1, zero < 1 ? strong : 0]];
  c.defs.append(
    sv("linearGradient", { id: id + "-ink", gradientUnits: "userSpaceOnUse", x1: 0, x2: 0, y1: px(top), y2: px(foot) },
      ...stops.slice(0, zero < 1 ? 3 : 2).map(([offset, how]) =>
        sv("stop", { offset: px(offset), "stop-color": "#fff", "stop-opacity": how }))),
    sv("mask", { id, maskUnits: "userSpaceOnUse", x: 0, y: 0, width: px(c.w), height: px(c.h) },
      sv("rect", { width: px(c.w), height: px(c.h), fill: "url(#" + id + "-ink)" })));
  return { fill: paint, mask: "url(#" + id + ")" };
}

// The stretches of points with no gap in them. `joined` says whether two that are side by side are
// one stretch.
function runsOf(points, joined = () => true) {
  const runs = [];
  points.forEach((q, i) => {
    if (!q) return;
    if (i > 0 && points[i - 1] && joined(points[i - 1], q)) runs[runs.length - 1].push(q);
    else runs.push([q]);
  });
  return runs;
}

// How steep a smooth line is at each of its points: flat at a peak, and else no steeper than three
// times either side of it. This is the monotone cubic of Fritsch and Carlson (1980), which never
// passes a peak that the data does not have.
function slopesOf(points) {
  const sides = points.slice(1).map((q, i) => (q[1] - points[i][1]) / (q[0] - points[i][0]));
  return points.map((_, i) => {
    if (i === 0) return sides[0] || 0;
    if (i === sides.length) return sides[i - 1];
    const [a, b] = [sides[i - 1], sides[i]];
    return a * b <= 0 ? 0 : Math.sign(a) * Math.min(Math.abs(a + b) / 2, 3 * Math.abs(a), 3 * Math.abs(b));
  });
}

// A path through points in their order along x: straight from each to the next, in steps halfway
// between them, or smooth, with the slopes of `slopesOf` unless it is given others.
function trace(points, curve, slopes) {
  const to = (q) => px(q[0]) + " " + px(q[1]);
  let d = "M" + to(points[0]);
  if (curve === "step") {
    for (let i = 1; i < points.length; i++) {
      d += "H" + px((points[i - 1][0] + points[i][0]) / 2) + "V" + px(points[i][1]);
    }
    return d + "H" + px(points[points.length - 1][0]);
  }
  if (curve !== "smooth") return d + points.slice(1).map((q) => "L" + to(q)).join("");
  const at = slopes || slopesOf(points);
  for (let i = 1; i < points.length; i++) {
    const [x0, y0] = points[i - 1], [x1, y1] = points[i], third = (x1 - x0) / 3;
    d += "C" + [[x0 + third, y0 + third * at[i - 1]], [x1 - third, y1 - third * at[i]], [x1, y1]].map(to).join(" ");
  }
  return d;
}

// A bar for each number: those of one row side by side, or in one pile.
function bars(c, g, p, spans, which) {
  const { opt } = c, pile = piled(c), side = pile ? 1 : which.length;
  const each = Math.min((p.band * 0.74) / side, p.lying ? 28 : side > 1 ? 32 : 40);
  // The two rows nearest each other set the width of every bar, and on a scale that can be a hair.
  // One whose own neighbours are further off is still wide enough to see.
  const roomOf = (row) => least([row - 1, row + 1].filter((o) => o >= c.first && o <= c.last),
    (o) => Math.abs(p.x(o) - p.x(row)));
  p.thick = each;
  const chosen = chosenRow(c, which);
  // A pile on both sides of zero does not end at its sum, and a sum on some of them but not on
  // others would be a puzzle. It is in the tooltip.
  const ends = which.flatMap((s) => spans[s]).filter(Boolean).map((span) => span[1]);
  const sums = opt.stack === true && (least(ends) >= 0 || most(ends) <= 0);
  for (let row = c.first; row <= c.last; row++) {
    const share = Math.max(each, Math.min(3, (roomOf(row) * 0.74) / side));
    const gap = side > 1 ? Math.min(2, share / 3) : 0, thick = Math.max(1, share - gap);
    // The parts at the two ends of a pile, which are round there. One of nothing is not drawn, but
    // for the first of a pile of nothing.
    const parts = which.filter((s) => spans[s][row]);
    const tips = [1, -1].map((way) => parts.filter((s) => way * (spans[s][row][1] - spans[s][row][0]) > 0).pop());
    if (tips.every((s) => s === undefined)) tips[0] = parts[0];
    for (const s of parts) {
      const [from, to] = spans[s][row], down = to < from, foot = p.y(from), end = p.y(to);
      if (pile && from === to && !tips.includes(s)) continue;
      const u = p.x(row) + ((pile ? 0 : which.indexOf(s)) - side / 2) * share + gap / 2;
      // The pieces of a pile stand a little apart, so that two of a like colour are two. The room
      // comes off the foot: where each of them ends is a number.
      const apart = from ? Math.min(2, Math.abs(end - foot) / 3) * Math.sign(end - foot) : 0;
      const round = pile ? [tips.includes(s) ? ROUND : ROUND / 2, from ? ROUND / 2 : 0] : [ROUND, 0];
      const look = lookAt(c, row, s), unsure = unfinished(c, row);
      const how = unsure ? "hatched" : look.fill, open = how === "hatched" || how === "dotted";
      const way = p.lying ? (down ? "left" : "right") : down ? "down" : "up";
      const node = sv("path", { d: block(p, u, thick, foot + apart, end, down, round),
                                class: unsure ? "unsure" : chosen !== null && chosen !== row ? "faint" : null,
                                // Where a pattern ends is a number, so it has an edge.
                                stroke: open ? look.solid : null,
                                fill: paintOf(c, look, how, way) });
      g.append(mark(c, node, row, s, ...p.at(u + thick / 2, end)));
      if (!opt.labels || c.w < 240 || pile) continue;
      if (p.lying) {
        if (thick >= 9) writeNumber(c, to, end + (down ? -5 : 5), u + thick / 2 + 4, down ? "end" : "start", pastEnd(c, p, end, down), opt);
      } else {
        // A number may be wider than its column, as far as the ones beside it.
        const room = side > 1 ? thick + 2 * gap : 2 * p.band - thick - 4;
        writeNumber(c, to, u + thick / 2, end + (down ? 13 : -5), "middle", room, opt);
      }
    }
    if (opt.labels && c.w >= 240 && pile && parts.length) numberPile(c, p, spans, parts, row, thick, sums);
  }
}

// The row that stands out, or null. The largest pile is the one that comes to the most, and what is
// left over and added up is not the largest of anything.
function chosenRow(c, which) {
  const { opt, view } = c, size = [];
  for (let row = c.first; row <= c.last && opt.highlight; row++) {
    const here = which.map((s) => view.series[s].y[row]).filter(num);
    if (!here.length || (view.other_row && row === c.rows - 1)) continue;
    size[row] = piled(c) ? here.reduce((a, b) => a + b) : most(here);
  }
  const rows = Object.keys(size).map(Number);
  return !rows.length ? null : opt.highlight === "last" ? rows.pop() : rows.reduce((a, b) => (size[b] > size[a] ? b : a));
}

// The numbers of one pile: each part in its piece, where it fits, and what they come to at the end.
// All of them in full, or all of them short, so that they still add up.
function numberPile(c, p, spans, parts, row, thick, sums) {
  const middle = p.x(row), pieces = parts.map((s) => [s, ...spans[s][row].map(p.y)]);
  const down = parts.some((s) => spans[s][row][1] < 0), across = p.lying ? Infinity : thick;
  const end = p.y((down ? least : most)(parts, (s) => spans[s][row][1]));
  const beside = p.lying ? pastEnd(c, p, end, down) : 2 * p.band - thick - 4;
  for (const how of [c.opt, { ...c.opt, format: "compact", decimals: undefined }]) {
    const said = wordsOfPile(c, row, how), texts = said.shares.length ? said.shares : said.amounts;
    const tall = pieces.filter(([s, from, to]) => Math.abs(to - from) >= (p.lying ? wide(texts[s]) + 8 : 16));
    const total = sums && said.total, fits = tall.every(([s]) => wide(texts[s]) <= across) && (!total || wide(total) <= beside);
    if (!fits && how === c.opt) continue;
    for (const [s, from, to] of tall) {
      const at = p.at(middle, (from + to) / 2);
      if (p.lying ? thick >= 13 : wide(texts[s]) <= across) write(c, texts[s], at[0], at[1] + 4, "middle", "value");
    }
    if (!total || wide(total) > beside) return;
    if (p.lying) write(c, total, end + (down ? -5 : 5), middle + 4, down ? "end" : "start", "value");
    else write(c, total, middle, end + (down ? 13 : -5), "middle", "value");
    return;
  }
}

// One bar, from its foot to its end. The two corners at its end are rounded and those at its foot
// are not, unless `round` says otherwise: the foot stands on zero. Never thinner than a pixel, so
// that a small number and a zero are there and a gap is not.
function block(p, u, thick, foot, end, down, round = [ROUND, 0]) {
  const away = down !== p.lying ? 1 : -1;               // the way it grows, along the value axis
  const tall = Math.max(1, Math.abs(end - foot)), top = foot + away * tall;
  if (foot === p.zero) foot += away / 2;                 // on the line of the axis and not over it
  const [r, f] = round.map((want) => Math.min(want, thick / 2, tall / (round[1] ? 2 : 1)));
  const at = (a, v) => p.at(a, v).map(px).join(" ");
  const corner = (a, v, b, w) => (r || f ? "Q" + at(a, v) + " " + at(b, w) : "");
  return "M" + at(u, foot + away * f) + "L" + at(u, top - away * r) + corner(u, top, u + r, top) +
    "L" + at(u + thick - r, top) + corner(u + thick, top, u + thick, top - away * r) +
    "L" + at(u + thick, foot + away * f) + (f ? corner(u + thick, foot, u + thick - f, foot) +
    "L" + at(u + f, foot) + corner(u, foot, u, foot + away * f) : "") + "Z";
}

// ── in words ──

// The tooltip and the live region: a line for each series, and after the parts of a stack their sum.
function sayPlot(c, { row }) {
  const words = piled(c) && wordsOfPile(c, row);
  const rows = c.view.series.map((s, i) => {
    const amount = (words && words.amounts[i]) || say(s.y[row], c.opt), share = words && words.shares[i];
    return { look: lookAt(c, row, i), name: c.names[i], value: amount + (share ? " · " + share : ""), series: i };
  });
  const parts = rows.filter((r) => inPile(c, r.series)), others = rows.filter((r) => !inPile(c, r.series));
  if (words && words.total) parts.push({ name: "Total", value: words.total });
  return { head: headOf(c, row), rows: parts.concat(others) };
}

function tablePlot(c) {
  const said = Array.from({ length: c.rows }, (_, row) => sayPlot(c, { row }).rows);
  // A row with nothing in it has no sum, and a table has a cell for it all the same.
  const full = said.reduce((a, b) => (b.length > a.length ? b : a));
  return {
    head: [nameOfX(c)].concat(full.map((r) => r.name)),
    rows: said.map((rows, row) => [c.xText(row) + (unfinished(c, row) ? " (provisional)" : "")]
      .concat(full.map((r) => (rows.find((o) => o.series === r.series) || { value: "—" }).value))),
  };
}

// What each row of a stack comes to.
function sumsPlot(c) {
  if (!piled(c)) return null;
  return Array.from({ length: c.rows }, (_, row) => {
    const parts = c.view.series.filter((s, i) => inPile(c, i) && num(s.y[row]));
    return parts.length ? addUp(parts.map((s) => s.y[row]), c.opt).total : null;
  });
}

const titled = (name) => (c) => (!piled(c) ? name :
  (c.opt.stack === true ? "Stacked " : "100% stacked ") + name.toLowerCase());

const PLOT = { draw: drawPlot, hues: "series", say: sayPlot, table: tablePlot, sums: sumsPlot };
CHARTS.line = { ...PLOT, title: "Line chart", columns: 12, height: 240, swatch: "line" };
CHARTS.area = {
  ...PLOT,
  title: titled("Area chart"),
  columns: 12,
  height: 240,
  swatch: (c, i) => (c.looks[i].dashed ? "line" : null),
};
CHARTS.column = { ...PLOT, title: titled("Column chart"), columns: 6, height: 240 };
CHARTS.combo = {
  ...PLOT,
  title: titled("Chart of columns and a line"),
  columns: 12,
  height: 240,
  swatch: (c, i) => (isLine(c, i) ? "line" : null),
};
CHARTS.bar = {
  ...PLOT,
  title: titled("Bar chart"),
  columns: 6,
  // A row for each name, and taller ones for several bars side by side.
  height: (c) => 30 + 26 * c.rows * Math.max(1, piled(c) ? 1 : 0.6 * c.view.series.length) +
    (c.opt.x_title ? 18 : 0) + (c.opt.y_title ? 18 : 0),
};
