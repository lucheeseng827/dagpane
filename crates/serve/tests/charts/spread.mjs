// Histogram, waterfall and scatter: what is drawn is read back off the axes beside it.

import { CROWDED } from "./barebone.mjs";

// A name is anybody's text. This one is a mark in the page if anything ever writes it as markup.
const HOSTILE = "<img src=x onerror=window.hacked=1>";

const app = `
[app]
title = "Spread"

[[source]]
name = "waits"
csv = "waits.csv"
refresh_secs = 1
[[source]]
name = "bridge"
csv = "bridge.csv"
refresh_secs = 1
[[source]]
name = "shops"
csv = "shops.csv"
refresh_secs = 1
[[source]]
name = "cloud"
csv = "cloud.csv"
[[source]]
name = "one"
csv = "one.csv"

[[pane]]
id = "waits"
cell = "waits"
title = "Waiting times"
[pane.chart]
kind = "histogram"
x = "ms"
suffix = " ms"
y_title = "requests"
marks = [{ x = 250, label = "Promised" }]
fill = "hatched"

[[pane]]
id = "counted"
cell = "waits"
title = "With the counts"
chart = { kind = "histogram", x = "ms", bins = 6, labels = true, color = ["blue", "violet"] }

[[pane]]
id = "bridge"
cell = "bridge"
title = "Opening to closing"
chart = { kind = "waterfall", x = "step", y = "mrr", totals = ["Opening", "Closing"], prefix = "$", series.fall = { color = "red", label = "lost" } }

[[pane]]
id = "sums"
cell = "one"
title = "Changes alone"
chart = { kind = "waterfall", x = "name", y = "n" }

[[pane]]
id = "shops"
cell = "shops"
title = "Shops"
[pane.chart]
kind = "scatter"
x = "rent"
y = "sales"
by = "kind"
size = "people"
name = "shop"
x_title = "Rent"
prefix = "$"
marks = [{ y = 400, label = "Goal" }]

[[pane]]
id = "cloud"
cell = "cloud"
title = "A thousand points"
chart = { kind = "scatter", x = "x", y = "y", by = "group" }

[[pane]]
id = "point"
cell = "one"
title = "One point"
chart = { kind = "scatter", x = "x", y = "n" }
`;

// The same numbers every time: a failure that cannot be had again is no use to anybody.
let seed = 20260801;
const random = () => (seed = (seed * 16807) % 2147483647) / 2147483647;
const waits = (n) => "ms\n" + Array.from({ length: n }, () => Math.floor(40 + 900 * random() ** 3)).join("\n") + "\n";

const files = {
  "app.toml": app,
  "waits.csv": waits(500),
  "bridge.csv": "step,mrr\nOpening,1200\nNew,450\nExpansion,125\nContraction,-80\nChurn,-1900\nBack,400\nClosing,195\n",
  "shops.csv": `shop,kind,rent,sales,people\nHarbour,cafe,1200,310,4\nStation,cafe,2600,640,16\n${HOSTILE},bar,1900,450,9\nHill,bar,900,120,1\n`,
  "cloud.csv": "x,y,group\n" + Array.from({ length: 1000 }, (_, i) =>
    [(1000 * random()).toFixed(1), (50 * random() + 30 * random()).toFixed(2), "abcdef"[i % 6]].join(",")).join("\n") + "\n",
  "one.csv": "name,x,n\nOnly,3,42\n",
};

const DRAWN = ["waits", "counted", "bridge", "sums", "shops", "cloud", "point"];
const pane = (id) => `document.querySelector('.pane[data-id=${id}]')`;
const $ = (id, selector) => `${pane(id)}.querySelector(${JSON.stringify(selector)})`;
const all = (id, selector) => `[...${pane(id)}.querySelectorAll(${JSON.stringify(selector)})]`;
const TIP = "(() => { const e = document.getElementById('chart-tip'); return !e || e.hidden ? null : e.innerText.replace(/\\s+/g, ' ').trim(); })()";

// The two scales of a drawing as its words give them, as functions from an amount to a place, and
// the shapes that are drawn, as { row, series, l, r, t, b } without the line around them.
const SCALES = `window.scales = (id) => {
  const c = panes.get(id).chart, svg = c.el.querySelector(".plot svg"), { left, top } = svg.getBoundingClientRect();
  const amount = (s) => { const [, sign, digits, unit] = /^(-?)[^\\d.-]*([\\d.,]+)([KMBT]?)/.exec(s);
    return (sign ? -1 : 1) * Number(digits.replace(/,/g, "")) * { "": 1, K: 1e3, M: 1e6 }[unit]; };
  const words = [...svg.querySelectorAll(".back text:not(.title)")].map((e) => [e, e.getBoundingClientRect()]);
  const scale = (list) => { const [[v0, p0], [v1, p1]] = [list[0], list[list.length - 1]];
    return (v) => p0 + ((p1 - p0) * (v - v0)) / (v1 - v0); };
  const x = words.filter(([e]) => e.getAttribute("text-anchor") === "middle" && /^-?\\$?\\d/.test(e.textContent))
    .map(([e, b]) => [amount(e.textContent), (b.left + b.right) / 2]);
  const y = words.filter(([e]) => e.getAttribute("text-anchor") === "end").map(([e, b]) => [amount(e.textContent), (b.top + b.bottom) / 2]);
  const shapes = c.marks.filter((m) => m.row !== null && m.node).map((m) => { const b = m.node.getBBox();
    return { row: m.row, series: m.series, l: left + b.x, r: left + b.x + b.width, t: top + b.y, b: top + b.y + b.height }; });
  return { x: x.length > 1 ? scale(x) : null, y: scale(y), shapes, view: c.view, c };
}; true`;

export default async function (t) {
  await t.serve(files);

  for (const scheme of ["light", "dark"]) {
    for (const width of [1280, 390]) {
      await t.open({ width, scheme });
      await t.read(SCALES);
      const drawn = await t.read(`${JSON.stringify(DRAWN)}.filter((id) =>
        document.querySelectorAll('.pane[data-id=' + id + '] .marks .mark').length > 0)`);
      t.check(`every chart is drawn, ${scheme}, ${width} wide`, drawn.length === DRAWN.length && !t.faults.length, { drawn, faults: t.faults });
      const crowded = await t.read(CROWDED);
      t.check(`and nothing is over anything else, ${scheme}, ${width} wide`, !crowded.length, crowded.slice(0, 8));
      // A number stands over its own bar, and never on it or on the one beside it.
      const covered = await t.read(`["counted", "bridge"].flatMap((id) => { const { shapes, c } = scales(id);
        return [...c.el.querySelectorAll(".front .value")].filter((e) => { const b = e.getBoundingClientRect();
          return shapes.some((s) => Math.min(b.right, s.r) - Math.max(b.left, s.l) > 1 && Math.min(b.bottom, s.b) - Math.max(b.top, s.t) > 3); })
          .map((e) => id + ": " + e.textContent); })`);
      t.check(`nor is a number on a bar, ${scheme}, ${width} wide`, !covered.length, covered);
    }
  }
  await t.open();
  await t.read(SCALES);

  // ── histogram ──
  const ranges = await t.read(`(() => { const { x, y, shapes, view, c } = scales("waits"), edges = c.axis.at, n = view.series[0].y, wrong = [];
    if (edges.length !== n.length + 1) wrong.push(edges.length + " edges");
    if (n.reduce((a, b) => a + b, 0) !== 500) wrong.push("the rows are not all counted");
    for (const s of shapes) {
      if (s.l < x(edges[s.row]) - 0.5 || s.r > x(edges[s.row + 1]) + 0.5 || s.r - s.l < x(edges[s.row + 1]) - x(edges[s.row]) - 3) wrong.push("the sides of " + s.row);
      if (Math.abs(s.t - y(n[s.row])) > 1.5 || Math.abs(s.b - y(0)) > 1.5) wrong.push("the height of " + s.row);
    }
    if (shapes.length !== n.filter((v) => v).length) wrong.push(shapes.length + " bars");
    return wrong; })()`);
  t.check("a bar of a histogram covers its range and is as tall as its count", !ranges.length, ranges);
  t.check("and is filled as it was asked to be",
    await t.read(`(() => { const fill = scales("waits").c.marks.find((m) => m.node).node.getAttribute("fill");
      return document.getElementById(fill.slice(5, -1)).tagName === "pattern"; })()`));
  t.check("its scale wears the unit, and its counts do not",
    await t.read(`${all("waits", ".back text")}.some((e) => / ms$/.test(e.textContent)) && ${all("waits", ".back text")}.filter((e) => e.getAttribute("text-anchor") === "end").every((e) => /^\\d+$/.test(e.textContent))`),
    await t.read(`${all("waits", ".back text")}.map((e) => e.textContent)`));
  t.check("a mark is at its number and not at the nearest bar",
    await t.read(`(() => { const { x } = scales("waits"), b = ${$("waits", ".goal")}.getBoundingClientRect(); return Math.abs(b.left - x(250)) < 1.5; })()`),
    await t.read(`${$("waits", ".goal")}.outerHTML`));

  // ── waterfall ──
  const steps = await t.read(`(() => { const { y, shapes } = scales("bridge");
    const ends = [[0, 1200], [1200, 1650], [1650, 1775], [1775, 1695], [1695, -205], [-205, 195], [0, 195]];
    return ends.filter(([from, to], row) => { const s = shapes.find((o) => o.row === row);
      return !s || Math.abs(s.t - y(Math.max(from, to))) > 1.5 || Math.abs(s.b - y(Math.min(from, to))) > 1.5; }); })()`);
  t.check("each step goes from the sum before it to the sum after it, under zero too", !steps.length, steps);
  t.check("a rise has a plus, a fall a minus and a total neither",
    (await t.read(`${all("bridge", ".front .value")}.map((e) => e.textContent)`)).join() === "$1200,+$450,+$125,-$80,-$1900,+$400,$195",
    await t.read(`${all("bridge", ".front .value")}.map((e) => e.textContent)`));
  t.check("a total nobody named is added at the end",
    await t.read(`panes.get("sums").chart.view.x.names.join() === "Only,Total" && ${all("sums", ".marks .mark")}.length === 2`),
    await t.read(`panes.get("sums").chart.view.x`));

  // ── scatter ──
  const dots = await t.read(`(() => { const { x, y, shapes, view, c } = scales("shops"), wrong = [], size = view.points.size;
    const one = shapes.filter((s, i) => c.marks.filter((m) => m.row !== null)[i].node.classList.contains("dot"));
    for (const s of one) {
      if (Math.abs((s.l + s.r) / 2 - x(c.axis.at[s.row])) > 1.5 || Math.abs((s.t + s.b) / 2 - y(view.series[0].y[s.row])) > 1.5) wrong.push("the place of " + s.row);
      const by = ((s.r - s.l) / (one[0].r - one[0].l)) ** 2, should = size[s.row] / size[one[0].row];
      if (Math.abs(by / should - 1) > 0.05) wrong.push("the area of " + s.row + " is " + by + " and not " + should);
    }
    if (one.length !== 4) wrong.push(one.length + " points");
    return wrong; })()`);
  t.check("a point is where its two numbers are, and its area is its size", !dots.length, dots);
  t.check("which the chart says", await t.read(`${pane("shops")}.innerText.includes("The area of a point is its people. The largest is 16.")`),
    await t.read(`${pane("shops")}.innerText`));
  t.check("each group has a shape as well as a colour",
    await t.read(`new Set(${all("shops", ".marks .heart")}.map((e) => e.getAttribute("d").replace(/[-\\d.]+/g, ""))).size === 2 &&
      new Set(${all("shops", ".legend svg path")}.map((e) => e.getAttribute("d"))).size === 2`),
    await t.read(`${all("shops", ".marks .heart")}.map((e) => e.outerHTML)`));

  // The point a hand means is the nearest, wherever in a crowd it is.
  await t.read(`${pane("cloud")}.scrollIntoView({ block: "center" })`);
  await t.settle();
  const aims = await t.read(`(() => { const { shapes } = scales("cloud");
    window.dots = shapes.map((s) => [s.row, (s.l + s.r) / 2, (s.t + s.b) / 2]);
    return Array.from({ length: 25 }, (_, i) => { const [, x, y] = dots[i * 39]; return [x + (i % 5) - 2, y + (i % 3) - 1]; }); })()`);
  const missed = [];
  for (const [x, y] of aims) {
    await t.point(x, y);
    const off = await t.read(`(() => { const at = panes.get("cloud").chart.at; if (!at) return "nothing"; const far = ([, x, y]) => Math.hypot(x - ${x}, y - ${y});
      return far(dots.find(([row]) => row === at.row)) - Math.min(...dots.map(far)); })()`);
    if (!(off < 0.6)) missed.push([x, y, off]);
  }
  t.check("among a thousand points the one that is read is the one the pointer is at", !missed.length, missed);
  t.check("and it is seen whole, over the others", await t.read(`${all("cloud", ".over .dot.at")}.length === 1`), await t.read(`${$("cloud", ".over")}.innerHTML`));
  // Generous, because it is a shared machine: it is there to find a drawing that asks for a layout each point.
  const took = await t.read(`(() => { const c = panes.get("cloud").chart, from = performance.now(); for (let i = 0; i < 5; i++) redraw(c); return (performance.now() - from) / 5; })()`);
  t.check("a thousand points are drawn in a moment", took < 150, took + " ms");

  // ── reading them ──
  // In view first: a page that scrolls puts the tooltip away.
  const spoken = async (id, ...keys) => {
    await t.read(`${$(id, ".plot")}.scrollIntoView({ block: "center" })`);
    await t.settle();
    await t.read(`${$(id, ".plot")}.focus()`);
    await t.press("Home", ...keys);
    return t.read(`${$(id, ".said")}.textContent`);
  };
  const said = { waits: await spoken("waits"), bridge: await spoken("bridge", "ArrowRight", "ArrowRight", "ArrowRight"), shops: await spoken("shops", "End") };
  t.check("the arrow keys say a range with its rows and their share", /^\d+ ms to \d+ ms, requests \d+ · \d+%$/.test(said.waits), said.waits);
  t.check("a step with what it did and what it came to", said.bridge === "Contraction, lost -$80, total $1695", said.bridge);
  t.check("a point with its name, its group and all of its numbers", said.shops === "Station, cafe, Rent 2600, sales $640, people 16", said.shops);
  const tip = await t.read(TIP);
  t.check("and the tooltip has the same", tip === "Station cafe Rent 2600 sales $640 people 16", tip);
  await t.press("Escape");
  const sentences = await t.read(`["waits", "bridge", "shops"].map((id) => document.querySelector('.pane[data-id=' + id + '] .plot').getAttribute("aria-label"))`);
  t.check("the summary of each is a sentence",
    sentences[0].startsWith("Histogram: Waiting times. 500 rows in ") && sentences[0].endsWith("Marked: Promised at 250.") &&
      sentences[1] === "Waterfall: Opening to closing. From $1200 at Opening to $195 at Closing, in 5 changes. Largest rise +$450 at New. Largest fall -$1900 at Churn." &&
      sentences[2] === "Scatter plot: Shops. 4 points in 2 groups. rent from 900 to 2600. sales from $120 to $640. Marked: Goal at $400.", sentences);

  const table = (id) => t.read(`(() => { ${$(id, ".swap")}.click(); const rows = ${all(id, ".chart-table tr")}.map((r) => [...r.children].map((c) => c.textContent)); ${$(id, ".swap")}.click(); return rows; })()`);
  const tables = { waits: await table("waits"), bridge: await table("bridge"), shops: await table("shops") };
  t.check("the table of a histogram has every range, its rows and their share",
    tables.waits[0].join() === "ms,requests,share" && tables.waits.slice(1).reduce((n, row) => n + Number(row[1]), 0) === 500, tables.waits);
  t.check("that of a waterfall has the changes and the totals",
    tables.bridge[0].join() === "step,mrr,total" && tables.bridge[1].join() === "Opening,—,$1200" && tables.bridge[5].join() === "Churn,-$1900,-$205", tables.bridge);
  t.check("and that of a scatter the names, as they were written, and every number",
    tables.shops[0].join() === "shop,kind,Rent,sales,people" && tables.shops.some((row) => row.join() === HOSTILE + ",bar,1900,$450,9") &&
      !(await t.read("window.hacked")), tables.shops);

  // ── new numbers under a reader ──
  await spoken("waits", "ArrowRight");
  t.write("waits.csv", waits(800));
  await t.until(`${$("waits", ".plot")}.getAttribute("aria-label").includes("800 rows in")`, "the new rows arrive");
  t.check("a refresh keeps the range that is being read", await t.read(`panes.get("waits").chart.at.row === 1 && ${TIP} !== null`), await t.read(TIP));

  // Three shops with one rent: its place along x would find the first of them.
  await spoken("shops", "End");
  t.write("shops.csv", "shop,kind,rent,sales,people\nHarbour,cafe,1200,310,4\nHill,bar,1200,120,1\nStation,cafe,1200,700,16\n");
  await t.until(`panes.get("shops").chart.rows === 3`, "the shops have changed");
  const shop = await t.read(TIP);
  t.check("and the same point, by its name, when others have come to stand over it", (shop || "").startsWith("Station cafe Rent 1200 sales $700"), shop);

  // From the pointer to the keyboard, on a point of the second group.
  await t.read(`${$("shops", ".plot")}.focus()`);
  const hill = await t.read(`(() => { const c = panes.get("shops").chart, h = c.hits.find((h) => placeOf(c, h.row) === "Hill bar");
    const box = c.plot.getBoundingClientRect(); return [box.left + h.x, box.top + h.y]; })()`);
  await t.point(...hill);
  await t.until(`(${TIP} || "").startsWith("Hill bar")`, "the pointer is on a point of the second group");
  await t.press("Home");
  const walked = await t.read(`(() => { const c = panes.get("shops").chart, h = c.hits.find((h) => h.row === c.at.row);
    const spot = spotOf(c, c.at), box = c.plot.getBoundingClientRect(); return [c.at.series, Math.hypot(spot[0] - box.left - h.x, spot[1] - box.top - h.y)]; })()`);
  t.check("the arrow keys go on from the pointer, to a point of any group", walked[0] === null && walked[1] < 1, walked);
  const reading = await t.read(TIP);
  t.write("shops.csv", "shop,kind,rent,sales,people\nHarbour,cafe,1200,310,4\nHill,bar,1200,120,1\nStation,cafe,1200,710,16\nPier,cafe,1900,300,3\n");
  await t.until(`panes.get("shops").chart.rows === 4`, "there is another shop");
  t.check("and that is still the one that is read after a refresh", (await t.read(TIP)) === reading, [reading, await t.read(TIP)]);

  t.write("bridge.csv", "step,mrr\nOpening,1200\nNew,450\nClosing,1600\n");
  await t.until(`!${$("bridge", ".marks .mark")}`, "a refresh that does not add up is noticed");
  t.check("a total that is not the sum before it is refused in words, and not drawn",
    await t.read(`${pane("bridge")}.innerText.includes("1650") && ${pane("bridge")}.innerText.includes("1600")`), await t.read(`${pane("bridge")}.innerText`));
  t.write("bridge.csv", files["bridge.csv"]);
  await t.until(`${all("bridge", ".marks .mark")}.length === 7`, "and it is drawn again when it does");

  await t.read(`matchMedia("print").addEventListener("change", (e) => { if (e.matches) window.paper = ${JSON.stringify(DRAWN)}.map((id) => {
    const p = document.querySelector('.pane[data-id=' + id + '] .plot'); return [p.querySelectorAll(".marks .mark").length > 0, p.querySelector("svg").viewBox.baseVal.width - p.getBoundingClientRect().width]; }); })`);
  await t.print();
  const paper = await t.read("window.paper");
  t.check("on paper each is drawn to its width", paper && paper.every(([drawn, off]) => drawn && Math.abs(off) < 1), paper);
  t.check("nothing went wrong on the way", !t.faults.length, t.faults);
}
