
// ── tables ────────────────────────────────────────────────────────────────────────────
//
// How a column looks is the app's, in the pane's `columns`: a colour by value, a bar, a trend
// line, a link. What a viewer looks at in a table that says `browse` is theirs: the server sorts,
// searches and pages, over every row there is, and this asks it. The rows on the page are never
// sorted here, where there are fifty of them and the largest is one of the others.

// How each table is being looked through, by pane id. Outlives a connection: a reconnect opens a
// new session, which is told again.
const looking = new Map();
// What there is still to ask, the last for each pane, and the pane the one on its way is about.
const asks = new Map();
let askedOf = null;

const isLooking = (how) => !!(how.sort || how.search || how.offset);

function browse(id, change) {
  const how = { ...looking.get(id), offset: 0, ...change };
  looking.set(id, how);
  asks.set(id, { ...how });
  flush();
}

// The next question, once nothing the viewer set is waiting: a filter comes before the order of
// the rows it leaves.
function askNext() {
  const next = asks.entries().next().value;
  if (!next) return;
  const [pane, how] = next;
  asks.delete(pane);
  askedOf = pane;
  inFlight = true;
  seq += 1;
  transport.send({ type: "browse", seq, pane, ...how });
}

// A new session, which has every table as its cell made it.
function browseAgain() {
  asks.clear();
  askedOf = null;
  for (const [id, how] of looking) {
    const pane = panes.get(id);
    if (!pane || !pane.spec.browse) looking.delete(id);
    else if (isLooking(how)) asks.set(id, { ...how });
  }
}

function paintTable(pane, view) {
  if (!pane.table || pane.table.box.parentNode !== pane.body) {
    const scroll = el("div", { className: "scroll" }), foot = el("div", { className: "truncated" });
    pane.table = { scroll, foot, box: el("div", {}, scroll, foot) };
    if (pane.spec.browse) addBrowsing(pane);
    pane.body.replaceChildren(pane.table.box);
  }
  const { scroll, foot, pages } = pane.table;
  const how = looking.get(pane.spec.id);
  if (how) how.offset = view.offset || 0;
  // A header that was pressed is pressed again to turn the order round, so it keeps the keyboard.
  const at = document.activeElement, held = scroll.contains(at) ? at.dataset.column : undefined;
  scroll.replaceChildren(rowsTable(view, pane.spec, how || {}));
  if (held !== undefined) {
    const again = [...scroll.querySelectorAll("th button")].find((b) => b.dataset.column === held);
    if (again) again.focus({ preventScroll: true });
  }
  if (pages) return paintPages(pane, view);
  foot.hidden = view.total_rows <= view.rows.length;
  foot.textContent = "showing " + view.rows.length + " of " + grouped(String(view.total_rows)) + " rows";
}

function addBrowsing(pane) {
  const id = pane.spec.id, table = pane.table;
  const find = el("input", { type: "search", className: "find", placeholder: "Search", maxLength: 200,
                             value: (looking.get(id) || {}).search || "" });
  find.setAttribute("aria-label", "Search" + (pane.spec.title ? " " + pane.spec.title : " this table"));
  let waiting = null;
  const ask = () => {
    clearTimeout(waiting);
    waiting = null;
    if (((looking.get(id) || {}).search || "") !== find.value.trim()) browse(id, { search: find.value.trim() });
  };
  find.addEventListener("input", () => { clearTimeout(waiting); waiting = setTimeout(ask, 250); });
  find.addEventListener("keydown", (e) => { if (e.key === "Enter") ask(); });
  const turn = (by, label, text) => {
    const b = el("button", { type: "button", className: "tool", textContent: text });
    b.setAttribute("aria-label", label);
    // `aria-disabled` and not `disabled`: a button that is disabled under the keyboard loses it.
    b.onclick = () => {
      if (b.getAttribute("aria-disabled") === "true") return;
      browse(id, { offset: Math.max(0, (pane.view.offset || 0) + by * pane.spec.max_rows) });
    };
    return b;
  };
  const said = el("span", {}), back = turn(-1, "Previous page", "‹"), on = turn(1, "Next page", "›");
  said.setAttribute("role", "status");
  table.pages = { said, back, on };
  table.foot.classList.add("pages");
  table.foot.append(said, back, on);
  table.box.prepend(find);
}

function paintPages(pane, view) {
  const { said, back, on } = pane.table.pages;
  const many = (n) => grouped(String(n)), start = view.offset || 0, sent = view.rows.length;
  const found = typeof view.matched === "number", of = found ? view.matched : view.total_rows;
  const span = sent ? many(start + 1) + "–" + many(start + sent) + " of " : "";
  said.textContent = found
    ? (sent ? span + many(of) + " found in " : "nothing found in ") + many(view.total_rows) + " rows"
    : span + many(of) + (of === 1 ? " row" : " rows");
  back.hidden = on.hidden = of <= pane.spec.max_rows;
  back.setAttribute("aria-disabled", String(start === 0));
  on.setAttribute("aria-disabled", String(start + sent >= of));
}

function rowsTable(view, spec, how) {
  const looks = spec.columns || {};
  const lookOfColumn = (name) => (Object.prototype.hasOwnProperty.call(looks, name) ? looks[name] : {});
  const columns = view.head.map((h, i) => {
    const look = lookOfColumn(h.name), numeric = h.type === "int" || h.type === "float";
    // A decimal column with any fraction in it writes every value to two places, so `816` and
    // `771.40` line up as `816.00` and `771.40` rather than reading as different kinds of number.
    const fixed = h.type === "float" && view.rows.some((r) => {
      const c = r[i];
      return c && c.kind === "float" && typeof c.v === "number" && !Number.isInteger(c.v);
    });
    const className = (numeric ? "num" : "") + (look.bar || look.color ? " filled" : "");
    return { ...h, i, look, numeric, fixed, className, span: barSpan(look.bar, (view.spans || {})[h.name]) };
  }).filter((c) => !c.look.hide);

  const head = el("tr", {}, ...columns.map((c) => {
    const th = el("th", { className: c.className });
    if (!spec.browse || c.look.trend) {
      th.textContent = c.name;
      return th;
    }
    const sorted = how.sort === c.name;
    if (sorted) th.setAttribute("aria-sort", how.descending ? "descending" : "ascending");
    // Numbers largest first, which is what somebody sorting them is after; words from A. The other
    // way round next, and then as the app had them.
    const first = c.numeric, next = !sorted ? { sort: c.name, descending: first }
      : how.descending === first ? { sort: c.name, descending: !first } : { sort: undefined, descending: undefined };
    const b = el("button", { type: "button", onclick: () => browse(spec.id, next) }, c.name);
    b.dataset.column = c.name;
    b.title = !next.sort ? "Back to the order it came in"
      : "Sort by " + c.name + (c.numeric ? (next.descending ? ", largest first" : ", smallest first") : next.descending ? ", Z to A" : ", A to Z");
    const arrow = el("span", { className: "arrow" }, sorted ? (how.descending ? "▼" : "▲") : "");
    arrow.setAttribute("aria-hidden", "true");
    // On the side away from the edge the column lines up on.
    if (c.numeric) b.prepend(arrow);
    else b.append(arrow);
    th.append(b);
    return th;
  }));
  const body = view.rows.map((row) => el("tr", {}, ...columns.map((c) => columnCell(c, row, view.head))));
  return el("table", {}, el("thead", {}, head), el("tbody", {}, ...body));
}

function columnCell(c, row, head) {
  const cell = row[c.i], td = el("td", { className: c.className });
  const line = c.look.trend && cell && cell.kind === "text" ? trendOf(cell.v) : null;
  if (line) {
    td.append(line);
    return td;
  }
  const text = c.numeric ? shown(cell, c.name, c.fixed) : valueOf(cell);
  const to = c.look.link ? addressOf(c.look.link, cell, row, head) : null;
  if (to) td.append(el("a", { href: to, target: "_blank", rel: "noopener noreferrer" }, text));
  else td.textContent = text;
  const number = cell && c.numeric && typeof cell.v === "number" ? cell.v : null;
  const colour = c.look.color ? colourOf(c.look.color, number === null ? text : number) : null;
  // The colour is behind the value and never of it: whatever colour an app names, the words on it
  // are as easy to read as the ones beside it.
  if (c.span && number !== null) {
    const [lo, hi] = c.span, along = (v) => px(100 * (Math.max(lo, Math.min(hi, v)) - lo) / (hi - lo)) + "%";
    const from = along(Math.min(0, number)), upTo = along(Math.max(0, number)), paint = mixed(ink(colour || "accent"), 34);
    td.classList.add("barred");
    td.style.backgroundImage = "linear-gradient(90deg, transparent " + from + ", " + paint + " " + from + " " + upTo + ", transparent " + upTo + ")";
  } else if (colour) {
    const paint = mixed(ink(colour), 24);
    td.style.backgroundImage = "linear-gradient(" + paint + ", " + paint + ")";
  }
  return td;
}

// From the least to the most a bar may be, zero among them; null for a column with none.
function barSpan(bar, span) {
  if (bar && typeof bar === "object") return [0, bar.max];
  if (!bar || !Array.isArray(span)) return null;
  const lo = Math.min(0, span[0]), hi = Math.max(0, span[1]);
  return hi > lo ? [lo, hi] : null;
}

// The colour a value takes. A word is looked up. A number takes its own colour, or the one of the
// nearest number it is below or above: of "< 0" and "< 50", -3 is the first and 20 the second.
function colourOf(colours, value) {
  if (typeof value === "string") return Object.prototype.hasOwnProperty.call(colours, value) ? colours[value] : null;
  let nearest = Infinity, colour = null;
  for (const [said, paint] of Object.entries(colours)) {
    const m = /^\s*(<=|>=|<|>|=|)\s*(\S+)\s*$/.exec(said), at = m ? Number(m[2]) : NaN;
    const holds = { "": value === at, "=": value === at, "<": value < at, "<=": value <= at, ">": value > at, ">=": value >= at }[m && m[1]];
    // Of `< 5` and `<= 5` at once, below five, it is the one that says less.
    const far = Math.abs(value - at) + (m && m[1].length === 2 ? 1e-9 : 0);
    if (!holds) continue;
    if (m[1] === "" || m[1] === "=") return paint;
    if (far < nearest) { nearest = far; colour = paint; }
  }
  return colour;
}

// Where a value leads, or null where that is nowhere a page should send anybody. The server has
// read the app's half of the address; the half from the data is read here, as what it is.
function addressOf(link, cell, row, head) {
  const plain = (v) => (!v || v.kind === "null" || v.v === "" ? null : String(v.v));
  if (link === true) {
    try {
      const to = new URL(plain(cell));
      return ["https:", "http:", "mailto:"].includes(to.protocol) ? to.href : null;
    } catch (_) { return null; }
  }
  let whole = plain(cell) !== null;
  const mail = link.startsWith("mailto:");
  const to = link.replace(/\{([^}]*)\}/g, (_, name) => {
    const at = head.findIndex((h) => h.name === name), v = at < 0 ? null : plain(row[at]);
    if (v === null) whole = false;
    const safe = encodeURIComponent(v);
    return mail ? safe.replace(/%40/g, "@") : safe;
  });
  return whole ? to : null;
}

// A few numbers as a line, on a scale of their own: what it says is which way they went. Null for
// text that is not numbers, which is then shown as it is.
function trendOf(text) {
  const values = text.replace(/^\s*\[|\]\s*$/g, "").split(",").map((t) => {
    const said = t.trim();
    return said === "" || said === "null" ? null : Number(said);
  });
  const known = values.filter((v) => v !== null);
  if (!known.length || !known.every(Number.isFinite)) return null;
  const W = 96, H = 22, pad = 3;
  // Not `Math.min(...known)`: a text cell may hold more numbers than a call takes arguments.
  let lo = Infinity, hi = -Infinity;
  for (const v of known) { lo = Math.min(lo, v); hi = Math.max(hi, v); }
  const x = (i) => px(values.length === 1 ? W / 2 : pad + (W - 2 * pad) * i / (values.length - 1));
  const y = (v) => px(hi === lo ? H / 2 : H - pad - (H - 2 * pad) * (v - lo) / (hi - lo));
  let d = "", last = null;
  values.forEach((v, i) => {
    if (v === null) return;
    const starts = i === 0 || values[i - 1] === null;
    d += (starts ? "M" : "L") + x(i) + "," + y(v);
    // One with nothing on either side is a line of no length, which round ends make a dot.
    if (starts && (i + 1 === values.length || values[i + 1] === null)) d += "h0";
    last = i;
  });
  const n = (v) => grouped(format(v));
  const words = known.length === 1 ? n(known[0])
    : n(known[0]) + " to " + n(known[known.length - 1]) + ", lowest " + n(lo) + ", highest " + n(hi);
  return sv("svg", { class: "trend", viewBox: "0 0 " + W + " " + H, width: W, height: H, role: "img", "aria-label": words },
    sv("title", {}, words), sv("path", { d }), sv("circle", { cx: x(last), cy: y(values[last]), r: 2 }));
}
