// ── charts: the entrance and the brush ────────────────────────────────────────────────

// ── the entrance ──
//
// The first drawing of a pane that somebody can see arrives, and no other does: not after a refresh,
// not after a reconnect. The stylesheet moves it, on a screen and for a reader who has not asked for
// less motion. What is said here is how each mark arrives and how long ago the first of them began:
// a drawing made again while it plays goes on from there, because every delay is that much shorter.
const ENTRANCE = 700;                 // milliseconds, and the longest of them in the stylesheet

function arrive(c, g) {
  if (printing) return;
  const { keep, p, first, last } = c, now = performance.now();
  // A tab in the background has nobody to see it, and is found whole.
  if (keep.arrived === false) keep.arrived = document.hidden || c.opt.animate === false ? -ENTRANCE : now;
  const gone = now - keep.arrived, svg = g.parentNode;
  if (gone >= ENTRANCE) return;
  svg.classList.add("arriving");
  svg.style.setProperty("--gone", Math.round(gone) + "ms");
  // Where marks grow from: the middle of a round chart, or the zero of an axis.
  const foot = c.middle || (p && p.at(0, p.zero));
  if (foot) svg.style.setProperty("--foot", foot.map((n) => px(n) + "px").join(" "));
  if (p) svg.style.setProperty("--flat", p.lying ? "scaleX(0)" : "scaleY(0)");
  // A thousand moving shapes would stutter. They are uncovered as one.
  if (c.marks.length > 800) g.classList.add("wiped");
  else for (const { node, row } of c.marks) {
    node.classList.add(c.middle ? "opened" : row === null ? "wiped" : p && p.solid ? "grown" : "popped");
    if (row !== null && last > first) node.style.setProperty("--at", px((row - first) / (last - first)));
  }
  // Or it would play again when a closed section is opened.
  setTimeout(() => svg.classList.remove("arriving"), ENTRANCE - gone + 50);
}

// ── the brush ──
//
// A strip under the plot with every row in small, and a window on it that says which of them the plot
// shows. What was chosen is kept as values and not as places, so new rows do not move it:
//   c.keep.window   { from, to, live, span }, or null for every row
// `live` is a window up to the newest row. It stays there as rows arrive, and as long as it is.
//
// Its two edges are native range inputs, for the keyboard and a screen reader. They step from row to
// row, and rows may be anyhow apart on the strip, so a pointer is read here and not by them.

// The rows the brush has chosen, as [first, last], or null for all of them.
function windowOf(c) {
  const { keep, rows, axis: { at }, view } = c, { names } = view.x, w = keep.window;
  if (!c.opt.brush) return null;
  if (!c.strip) makeStrip(c);
  c.strip.hidden = c.el.clientWidth < 240 || rows < 3 || !view.series.some((s) => s.y.some(num));
  if (c.strip.hidden || !w) return null;
  let from, to;
  if (names) {
    to = w.live ? rows - 1 : names.indexOf(w.to);
    from = w.live ? Math.max(0, to - w.span) : names.indexOf(w.from);
  } else {
    const end = w.live ? at[rows - 1] : w.to, start = w.live ? end - w.span * (1 + 1e-9) : w.from;
    from = at.findIndex((s) => s >= start);
    to = at.findLastIndex((s) => s <= end);
  }
  // Less than two of them are here, after a filter say. All are shown, and it is kept for later.
  return from >= 0 && to > from ? [from, to] : null;
}

// Show the rows from `from` to `to`.
function choose(c, from, to) {
  const { rows, axis: { at }, view } = c, { names } = view.x, value = names || at;
  if (from === c.first && to === c.last) return;
  c.keep.window = from === 0 && to === rows - 1 ? null
    : { from: value[from], to: value[to], live: to === rows - 1, span: names ? to - from : at[to] - at[from] };
  focusOn(c, null);
  redrawOrSay(c);
}

function makeStrip(c) {
  const edge = (words, moved) => el("input", { type: "range", min: 0, "aria-label": words,
    oninput: (e) => moved(Number(e.target.value)) });
  c.edges = [edge("From", (row) => choose(c, Math.min(row, c.last - 1), c.last)),
             edge("To", (row) => choose(c, c.first, Math.max(row, c.first + 1)))];
  c.small = el("div", { className: "small" });
  c.strip = el("div", { className: "brush", role: "group",
                        "aria-label": "Rows shown" + (c.spec.title ? " of " + c.spec.title : "") },
    c.small, ...c.edges, el("div", { className: "hold" }, el("i"), el("i")));
  c.stage.classList.add("brushed");
  c.stage.appendChild(c.strip);

  const all = () => choose(c, 0, c.rows - 1);
  c.strip.addEventListener("dblclick", all);
  c.strip.addEventListener("keydown", (e) => {
    if (e.key !== "Escape" || !c.window) return;
    e.stopPropagation();              // this Escape was for the brush, not for a menu behind it
    all();
  });

  // What a pointer has hold of: an edge, the whole window, or nothing yet, and then a new one is drawn.
  let held = null;
  const across = (e) => e.clientX - c.strip.getBoundingClientRect().left;
  c.strip.addEventListener("pointerdown", (e) => {
    if (e.button) return;
    const x = across(e), ends = windowEnds(c), [l, r] = ends, near = x < (l + r) / 2 ? 0 : 1;
    // A finger is wide, and must still find the middle of a narrow window.
    const reach = Math.min(e.pointerType === "touch" ? 24 : 8, x > l && x < r ? (r - l) / 3 : Infinity);
    const at = Math.abs(x - ends[near]) <= reach;
    held = at || (c.window && (x < l || x > r)) ? { edge: near, off: at ? ends[near] - x : 0 }
      : c.window ? { row: rowNear(c, x) } : { from: x };
    c.strip.setPointerCapture(e.pointerId);
  });
  const move = (e) => {
    if (!held) return;
    const x = across(e), row = rowNear(c, x + (held.off || 0)), { first, last } = c;
    if (held.edge === 0) choose(c, Math.min(row, last - 1), last);
    else if (held.edge === 1) choose(c, first, Math.max(row, first + 1));
    else if (held.row !== undefined) {
      const by = Math.max(-first, Math.min(c.rows - 1 - last, row - held.row));
      held.row += by;
      choose(c, first + by, last + by);
    } else {
      const other = rowNear(c, held.from);
      if (row !== other) choose(c, Math.min(row, other), Math.max(row, other));
    }
  };
  c.strip.addEventListener("pointermove", move);
  // Where it was pressed is not acted on before now, in case the finger was on its way down the page.
  c.strip.addEventListener("pointerup", (e) => { move(e); held = null; });
  c.strip.addEventListener("pointercancel", () => { held = null; });
}

// The two edges of the window on the strip, in pixels. Bars are inside it with the whole of them.
function windowEnds(c) {
  const { x, band, solid } = c.inSmall, half = solid ? band / 2 : 0;
  return [x(c.first) - half, x(c.last) + half];
}

function rowNear(c, x) {
  let best = 0;
  for (let row = 1; row < c.rows; row++) {
    if (Math.abs(c.inSmall.x(row) - x) < Math.abs(c.inSmall.x(best) - x)) best = row;
  }
  return best;
}

// The plane of a drawing is known. If it has a strip, this puts the window where it is now.
function brushOf(c, p) {
  c.p = p;
  if (!c.opt.brush || c.strip.hidden) return;
  // Moving the window does not change what is under it.
  if (c.smallOf !== c.view || c.inSmall.w !== c.w) {
    c.smallOf = c.view;
    c.inSmall = drawSmall(c);
  }
  windowEnds(c).forEach((x, i) => c.strip.style.setProperty(i ? "--to" : "--from", px(x) + "px"));
  c.strip.classList.toggle("whole", !c.window);
  [c.first, c.last].forEach((row, i) => {
    const input = c.edges[i];
    input.max = c.rows - 1;
    input.value = row;
    input.setAttribute("aria-valuetext", c.xText(row));
  });
}

// The chart's own drawing again, of every row and with no words, in the strip. Whatever a drawing
// writes down about itself it writes on this copy, and the chart does not hear of it. It is drawn as
// tall as a chart and made flat, or an axis this low would end at the next round number far above.
function drawSmall(c) {
  const m = Object.create(c), g = sv("g"), layer = () => sv("g"), { w } = c, h = 200;
  Object.assign(m, { w, h, id: c.id + "-small", first: 0, last: c.rows - 1, window: null, left: 0,
    marks: [], hits: [], called: [], words: [], later: [], paints: new Map(), defs: sv("defs"),
    back: layer(), under: layer(), front: layer(), over: layer(),
    opt: { ...c.opt, axes: false, grid: false, labels: false, dots: false, glow: false, brush: false, marks: undefined } });
  kindSays(m, "draw", g);
  c.small.replaceChildren(sv("svg", { viewBox: "0 0 " + px(w) + " " + h, preserveAspectRatio: "none", "aria-hidden": "true" }, m.defs, g));
  return { ...m.p, w };
}
