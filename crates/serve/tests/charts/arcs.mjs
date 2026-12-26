// Pie, donut, rings and gauge. What is drawn is read back by asking the page what is at a place
// around the middle: an angle is the number, and a path can say one and show another.

import { CROWDED } from "./barebone.mjs";

// A name is anybody's text. This one is a mark in the page if anything ever writes it as markup.
const HOSTILE = "<img src=x onerror=window.hacked=1>";

const source = (name, more = "") => `
[[source]]
name = "${name}"
csv = "${name}.csv"
${more}`;
const pane = (id, cell, chart) => `
[[pane]]
id = "${id}"
cell = "${cell}"
title = "The ${id}"
chart = { ${chart} }
`;

const app = `
[app]
title = "Arcs"
${source("plans", "refresh_secs = 1")}${source("one")}${source("zeros")}${source("equal")}${source("tiny")}${source("goals")}${source("levels")}

[[input]]
name = "level"
label = "Level"
select = { options = ["low", "fair", "over", "under"], default = "fair" }

[[cell]]
name = "level_now"
from = "levels"
[[cell.step]]
filter = { column = "name", op = "eq", param = "level" }
[[cell.step]]
scalar = { column = "n" }
${pane("pie", "plans", 'kind = "pie", x = "plan", y = "seats"')}
${pane("donut", "plans", 'kind = "donut", x = "plan", y = "seats", y_title = "seats", prefix = "$", labels = true')}
${pane("folded", "plans", 'kind = "donut", x = "plan", y = "seats", top = 2')}
${pane("full", "one", 'kind = "pie", x = "name", y = "n"')}
${pane("whole", "one", 'kind = "donut", x = "name", y = "n"')}
${pane("nothing", "zeros", 'kind = "pie", x = "name", y = "n"')}
${pane("empty", "zeros", 'kind = "donut", x = "name", y = "n"')}
${pane("equal", "equal", 'kind = "pie", x = "name", y = "n"')}
${pane("tiny", "tiny", 'kind = "pie", x = "name", y = "n", labels = true')}
${pane("rings", "goals", 'kind = "radial", x = "goal", y = "done", max = 80, suffix = "%"')}
${pane("ring", "one", 'kind = "radial", x = "name", y = "n", max = 100, labels = true')}
${pane("gauge", "level_now", 'kind = "gauge", min = 20, max = 120, suffix = " ms", y_title = "wait"')}

[[pane]]
id = "zones"
cell = "level_now"
title = "The zones"
[pane.chart]
kind = "gauge"
max = 120
marks = [
  { y = [0, 40], label = "Slow", color = "red" },
  { y = [40, 90], label = "Fair", color = "yellow" },
  { y = [90, 120], label = "Fast", color = "green" },
  { y = 100, label = "Target" },
]

[[pane]]
id = "close"
cell = "level_now"
title = "A long name"
[pane.chart]
kind = "gauge"
max = 120
marks = [{ y = [0, 90], label = "Good enough", color = "yellow" }, { y = 110, label = "What was promised" }]
`;

const files = {
  "app.toml": app,
  "plans.csv": `plan,seats\nScale,50\nTeam,25\n${HOSTILE},15\nSolo,7\nTrial,3\n`,
  "one.csv": "name,n\nOnly,42\n",
  "zeros.csv": "name,n\na,0\nb,0\n",
  "equal.csv": "name,n\na,5\nb,5\nc,5\n",
  "tiny.csv": "name,n\nBig,99990\nSmall,5\nNone,0\nUnknown,\nAlso,5\n",
  "goals.csv": "goal,done\nHalf,40\nQuarter,20\nPast,90\nNone,0\n",
  "levels.csv": "name,n\nlow,30\nfair,70\nover,200\nunder,5\n",
};

const DRAWN = ["pie", "donut", "folded", "full", "whole", "nothing", "empty", "equal", "tiny", "rings", "ring", "gauge", "zones", "close"];
const card = (id) => `document.querySelector('.pane[data-id=${id}]')`;
const $ = (id, selector) => `${card(id)}.querySelector(${JSON.stringify(selector)})`;
const all = (id, selector) => `[...${card(id)}.querySelectorAll(${JSON.stringify(selector)})]`;
const TIP = "(() => { const e = document.getElementById('chart-tip'); return !e || e.hidden ? null : e.innerText.replace(/\\s+/g, ' ').trim(); })()";

// `seenAround(id, selector, far)`: what the page has at 720 places around the middle of the first shape
// that `selector` finds, `far` of the way from there to its rim, as rows or null. A place is half a
// degree, and the first is just past the top.
const AROUND = `window.seenAround = (id, selector, far, middle) => {
  const c = panes.get(id).chart, svg = c.el.querySelector(".plot svg");
  svg.scrollIntoView({ block: "center" });
  const b = svg.getBoundingClientRect(), s = [...svg.querySelectorAll(selector)].map((e) => e.getBoundingClientRect());
  const [l, r, t] = [Math.min(...s.map((e) => e.left)), Math.max(...s.map((e) => e.right)), Math.min(...s.map((e) => e.top))];
  const x = (l + r) / 2, y = middle === "foot" ? t + (r - l) / 2 : b.top + b.height / 2, rim = (r - l) / 2;
  return Array.from({ length: 720 }, (_, i) => { const a = ((i + 0.5) / 360) * Math.PI, at = [x + far * rim * Math.sin(a), y - far * rim * Math.cos(a)];
    const node = document.elementFromPoint(...at), m = c.marks.find((o) => o.node === node);
    return !m || node.classList.contains("track") || node.tagName === "rect" ? null : m.row; });
}; true`;
// How many half degrees each row has, in the order they come.
const runs = (list) => list.reduce((out, row) => { const last = out[out.length - 1];
  if (last && last[0] === row) last[1] += 1; else out.push([row, 1]); return out; }, []);

export default async function (t) {
  await t.serve(files);

  for (const scheme of ["light", "dark"]) {
    for (const width of [1280, 390]) {
      await t.open({ width, scheme });
      const drawn = await t.read(`${JSON.stringify(DRAWN)}.filter((id) =>
        document.querySelectorAll('.pane[data-id=' + id + '] .marks .mark').length > 0)`);
      t.check(`every chart is drawn, ${scheme}, ${width} wide`, drawn.length === DRAWN.length && !t.faults.length, { drawn, faults: t.faults });
      const crowded = await t.read(CROWDED);
      t.check(`and nothing is over anything else, ${scheme}, ${width} wide`, !crowded.length, crowded.slice(0, 8));
    }
  }
  await t.open();
  await t.read(AROUND);

  // ── parts of a whole ──
  for (const [id, far] of [["pie", 0.6], ["donut", 0.8]]) {
    const seen = await t.read(`seenAround("${id}", ".slice", ${far})`), should = [50, 25, 15, 7, 3].map((share) => 7.2 * share);
    const found = should.map((_, i) => seen.filter((row) => row === i).length);
    // Without the seam at the top, which is the edge of the last slice as much as of the first.
    const order = runs(seen.slice(4, -4).filter((row) => row !== null)).map(([row]) => row);
    t.check(`the slices of a ${id} go round from the top in the order of the rows, each as far as its share`,
      order.join() === "0,1,2,3,4" && found.every((n, i) => Math.abs(n - should[i]) <= 5), { order, found });
  }
  for (const [id, far, what] of [["full", 0.6, "pie"], ["whole", 0.8, "donut"]]) {
    const found = await t.read(`seenAround("${id}", ".slice", ${far})`);
    t.check(`one row alone is all of a ${what}`, found.every((row) => row === 0), runs(found));
  }
  t.check("nothing but zeros is an outline with a nought in it, and no slices",
    await t.read(`["nothing", "empty"].every((id) => { const e = document.querySelector('.pane[data-id=' + id + ']');
      return e.querySelector(".marks .empty") && !e.querySelector(".slice") && e.querySelector(".big").textContent === "0"; })`),
    await t.read(`${$("nothing", ".plot svg")}.outerHTML`));
  const shares = (id) => t.read(`${$(id, ".legend")}.innerText.replace(/\\s+/g, " ")`);
  const [pie, equal, tiny] = [await shares("pie"), await shares("equal"), await shares("tiny")];
  t.check("the shares are beside the names, and add up to 100",
    pie.match(/\d+%/g).map(parseFloat).join() === "50,25,15,7,3" && pie.includes(HOSTILE) && !(await t.read("window.hacked")), pie);
  t.check("or the chart says why they do not", equal.match(/\d+%/g).join() === "33%,33%,33%" &&
    (await t.read(`${card("equal")}.innerText`)).includes("Shares are rounded, and add up to 99%."), equal);
  t.check("what is hardly there is not nothing, and what is not known is not nought",
    /Big >99% Small <1% None 0% Unknown — Also <1%/.test(tiny), tiny);
  t.check("a slice too thin to see is drawn wide enough to be seen",
    (await t.read(`seenAround("tiny", ".slice", 0.98)`)).filter((row) => row === 1 || row === 4).length >= 1, runs(await t.read(`seenAround("tiny", ".slice", 0.98)`)));
  t.check("small slices are folded into a grey one that says how many they are",
    await t.read(`(() => { const c = panes.get("folded").chart; return c.view.x.names.join() === "Scale,Team,Other (3)" && c.looks[2].colours.join() === "grey"; })()`),
    await t.read(`panes.get("folded").chart.looks`));

  // ── the middle of a donut ──
  const middle = (id) => t.read(`${all(id, ".front .big, .front .caption")}.map((e) => e.textContent).join(" ")`);
  t.check("the middle of a donut is all of it", (await middle("donut")) === "$100 seats", await middle("donut"));
  const at = await t.read(`(() => { ${card("donut")}.scrollIntoView({ block: "center" }); const c = panes.get("donut").chart, h = c.hits.find((o) => o.row === 1),
    b = ${$("donut", ".plot svg")}.getBoundingClientRect(); return [b.left + h.x, b.top + h.y]; })()`);
  await t.settle();
  await t.point(...at);
  t.check("until a slice is pointed at, and then it is that", (await middle("donut")) === "$25 Team 25%", await middle("donut"));
  const tip = await t.read(TIP);
  t.check("which the tooltip says as well", tip === "Team seats $25 · 25%", tip);
  await t.point(2, 2);
  t.check("and it is all of it again when the pointer has gone", (await middle("donut")) === "$100 seats", await middle("donut"));
  await t.read(`${all("donut", ".legend button")}[3].click()`);
  t.check("a slice picked by its name is in the middle too, and the others fade",
    (await middle("donut")) === "$7 Solo 7%" && await t.read(`${all("donut", ".slice.dim")}.length === 4`), await middle("donut"));
  t.check("the number of each slice is beside it", (await t.read(`${all("donut", ".front .value")}.map((e) => e.textContent).sort()`)).join() === "$15,$25,$3,$50,$7",
    await t.read(`${all("donut", ".front .value")}.map((e) => e.textContent)`));

  // ── rings ──
  const rings = await t.read(`(() => { const c = panes.get("rings").chart, tracks = [...c.el.querySelectorAll(".track")].map((e) => e.getBoundingClientRect().width / 2);
    return tracks.map((r) => seenAround("rings", ".track", (r - 5) / tracks[0])); })()`);
  const lengths = rings.map((list, row) => list.filter((o) => o === row).length);
  t.check("a ring is as long as its number is of the largest, and one that is past it is full",
    [360, 180, 720, 0].every((n, i) => Math.abs(lengths[i] - n) <= 8), lengths);
  t.check("which is said, with the number it really has",
    (await t.read(`${card("rings")}.innerText.replace(/\\s+/g, " ")`)).includes("Past a full ring, which is 80%: Past.") &&
      (await shares("rings")).includes("Past 90%"), await t.read(`${card("rings")}.innerText`));
  t.check("one ring has its number in the middle, once", (await t.read(`${all("ring", ".front text")}.map((e) => e.textContent)`)).join() === "42,Only",
    await t.read(`${all("ring", ".front text")}.map((e) => e.textContent)`));

  // ── gauge ──
  const choose = async (level, says) => {
    await t.read(`(() => { const s = document.querySelector('#controls select'); s.value = '${level}'; s.dispatchEvent(new Event('change', { bubbles: true })); })()`);
    await t.until(`${$("gauge", ".big")}.textContent === '${says}'`, "the gauge says " + says);
    await t.settle();
    // From the left end to the right one, in the 360 half degrees of the upper half.
    const far = await t.read(`(() => { const list = seenAround("gauge", ".track", 0.92, "foot"); return list.slice(540).concat(list.slice(0, 180)).filter((row) => row === 0).length; })()`);
    return { far, note: await t.read(`${$("gauge", ".note")}.textContent`) };
  };
  const [fair, over, low] = [await choose("fair", "70 ms"), await choose("over", "200 ms"), await choose("under", "5 ms")];
  t.check("a gauge is filled as far as its number is between its ends", Math.abs(fair.far - 180) <= 5, fair);
  t.check("one past the end is full, and says so", over.far >= 352 && over.note.includes("200 ms is past the end of the scale."), over);
  t.check("and one under the start is empty, and says so", low.far === 0 && low.note.includes("5 ms is under the start of the scale."), low);
  await choose("fair", "70 ms");
  t.check("every zone and target has its words, and the zone it is in is under the number",
    await t.read(`["Slow", "Fair", "Fast", "Target 100"].every((w) => ${all("zones", ".goal-name")}.some((e) => e.textContent === w)) &&
      ${$("zones", ".caption")}.textContent === "Fair"`), await t.read(`${all("zones", ".front text")}.map((e) => e.textContent)`));

  const close = await t.read(`(() => { const box = (s) => ${card("close")}.querySelector(s).getBoundingClientRect(), [arc, plot, big, target] = [".track", ".plot", ".big", ".target"].map(box);
    return { share: arc.width / Math.min(plot.width, 2 * plot.height), apart: target.left - big.right, names: ${all("close", ".goal-name")}.map((e) => e.textContent).join() }; })()`);
  t.check("a name with no room beside a gauge gives way to it, and the others stay",
    close.share > 0.45 && close.apart > 4 && close.names === "Good enough", close);

  // ── reading them ──
  // In view first: a page that scrolls puts the tooltip away.
  const spoken = async (id, ...keys) => {
    await t.read(`${$(id, ".plot")}.scrollIntoView({ block: "center" })`);
    await t.settle();
    await t.read(`${$(id, ".plot")}.focus()`);
    await t.press("Home", ...keys);
    return t.read(`${$(id, ".said")}.textContent`);
  };
  const said = { pie: await spoken("pie", "ArrowRight"), rings: await spoken("rings", "End", "ArrowLeft"), zones: await spoken("zones") };
  t.check("the arrow keys say a slice with its number and share", said.pie === "Team, seats 25 · 25%", said.pie);
  t.check("a ring with what it is out of", said.rings === "Past, done 90% of 80%", said.rings);
  t.check("and a gauge with its scale, its zones and its target",
    said.zones === "The zones, Fair, value 70, scale 0 to 120, Slow 0 to 40, Fair 40 to 90, Fast 90 to 120, Target 100", said.zones);
  const sentences = await t.read(`["pie", "rings", "zones"].map((id) => document.querySelector('.pane[data-id=' + id + '] .plot').getAttribute("aria-label"))`);
  t.check("the summary of each is a sentence",
    sentences[0] === "Pie chart: The pie. 5 parts of 100. Largest Scale, 50, 50%; smallest Trial, 3, 3%." &&
      sentences[1] === "Progress rings: The rings. A full ring is 80%. Half 40%, Quarter 20%, Past 90%, None 0%." &&
      sentences[2].startsWith("Gauge: The zones. 70, on a scale from 0 to 120: Fair. Marked: Slow at 0 to 40; "), sentences);
  const table = (id) => t.read(`(() => { ${$(id, ".swap")}.click(); const rows = ${all(id, ".chart-table tr")}.map((r) => [...r.children].map((c) => c.textContent)); ${$(id, ".swap")}.click(); return rows; })()`);
  const tables = [await table("pie"), await table("rings"), await table("zones")];
  t.check("the table of a pie has the shares and what they add up to",
    tables[0][0].join() === "plan,seats,share" && tables[0][3].join() === HOSTILE + ",15,15%" && tables[0][6].join() === "All,100,100%", tables[0]);
  t.check("and those of rings and a gauge have the scale",
    tables[1][3].join() === "Past,90%,80%" && tables[2].some((row) => row.join() === "scale,0 to 120") && tables[2].some((row) => row.join() === "Target,100"), tables);

  // ── new numbers under a reader ──
  await spoken("pie", "ArrowRight");
  t.write("plans.csv", "plan,seats\nScale,50\nNew,25\nTeam,25\n");
  await t.until(`panes.get("pie").chart.rows === 3`, "the new rows arrive");
  const kept = await t.read(TIP);
  t.check("a refresh keeps the slice that is being read, wherever it has gone", kept === "Team seats 25 · 25%", kept);
  // A quarter of the way round, which is in the first slice until it is a tenth.
  await t.point(...await t.read(`(() => { const b = ${$("pie", ".plot svg")}.getBoundingClientRect(); return [b.left + b.width / 2 + b.height / 4, b.top + b.height / 2]; })()`));
  const under = async () => (await t.read(TIP) || "").split(" ")[0], was = await under();
  t.write("plans.csv", "plan,seats\nScale,10\nNew,65\nTeam,25\n");
  await t.until(`panes.get("pie").chart.view.series[0].y[0] === 10`, "the next rows arrive");
  t.check("and a pointer that has not moved reads what is under it now", was === "Scale" && await under() === "New", [was, await under()]);

  await t.read(`matchMedia("print").addEventListener("change", (e) => { if (e.matches) window.paper = ${JSON.stringify(DRAWN)}.map((id) => {
    const p = document.querySelector('.pane[data-id=' + id + '] .plot'); return [p.querySelectorAll(".marks .mark").length > 0, p.querySelector("svg").viewBox.baseVal.width - p.getBoundingClientRect().width]; }); })`);
  await t.print();
  const paper = await t.read("window.paper");
  t.check("on paper each is drawn to its width", paper && paper.every(([drawn, off]) => drawn && Math.abs(off) < 1), paper);
  t.check("nothing went wrong on the way", !t.faults.length, t.faults);
}
