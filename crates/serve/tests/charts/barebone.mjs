// Lines, columns and bars, and everything that every chart shares: the frame around a drawing.

// A name is anybody's text. This one is a mark in the page if anything ever writes it as markup.
const HOSTILE = "<img src=x onerror=window.hacked=1>";
const LONG = "a region with a name so long that nobody will read all of it in a chart";

const app = `
[app]
title = "Charts"

[[source]]
name = "sales"
csv = "sales.csv"
refresh_secs = 1

[[source]]
name = "odd"
csv = "odd.csv"

[[source]]
name = "many"
csv = "many.csv"

[[source]]
name = "years"
csv = "years.csv"

[[source]]
name = "turns"
csv = "turns.csv"

[[source]]
name = "sparse"
csv = "sparse.csv"

[[input]]
name = "region"
label = "Region"
select = { options = ["all", "north", "south", "nowhere"], default = "all" }

[[cell]]
name = "chosen"
from = "sales"
[[cell.step]]
filter = { column = "region", op = "eq", param = "region", skip_when = "all" }

[[cell]]
name = "totals"
from = "chosen"
[[cell.step]]
group_by = { by = ["region"], agg = [{ column = "revenue", agg = "sum", as = "revenue" }, { column = "orders", agg = "sum", as = "orders" }] }

[[cell]]
name = "ranked"
from = "odd"
[[cell.step]]
sort = { column = "change" }

[[pane]]
id = "line"
cell = "chosen"
title = "Revenue by day"
[pane.chart]
kind = "line"
x = "day"
y = "revenue"
by = "region"
prefix = "$"
order = ["north", "south"]
marks = [
  { y = 900, label = "Goal" },
  { x = "2026-08-04", label = "Launch", color = "violet" },
  { x = ["2026-08-06", "2026-08-07"], label = "Outage", color = "red" },
]
series.south = ["orange", "violet"]

[[pane]]
id = "column"
cell = "totals"
title = "Totals"
chart = { kind = "column", x = "region", y = ["revenue", "orders"], x_title = "Region", y_title = "Total" }

[[pane]]
id = "bar"
cell = "totals"
chart = { kind = "bar", x = "region", y = "revenue", labels = true, prefix = "$" }

[[pane]]
id = "table"
cell = "totals"
title = "The same, as rows"
table = {}

[[pane]]
id = "signed"
cell = "odd"
title = "Above and below zero"
chart = { kind = "column", x = "name", y = "change", labels = true }

[[pane]]
id = "lying"
cell = "odd"
title = "Above and below zero, lying down"
chart = { kind = "bar", x = "name", y = "change", labels = true, marks = [{ y = [-0.4, -0.2], label = "Bad" }] }

[[pane]]
id = "old"
cell = "odd"
title = "A bar pane"
bar = { label_column = "name", value_column = "change" }

[[pane]]
id = "gaps"
cell = "odd"
title = "With a hole in it"
chart = { kind = "line", x = "at", y = "share", labels = true }

[[pane]]
id = "goal"
cell = "ranked"
title = "Tallest at the right"
chart = { kind = "column", x = "name", y = "change", marks = [{ y = 0.2, label = "Goal" }] }

[[pane]]
id = "folded"
cell = "odd"
title = "The largest two and the rest"
chart = { kind = "bar", x = "name", y = "share", top = 2 }

[[pane]]
id = "years"
cell = "years"
title = "Twelve numbers in a row"
chart = { kind = "column", x = "year", y = "visits", format = "compact", labels = true }

[[pane]]
id = "wide"
cell = "many"
title = "A thousand rows of eight"
chart = { kind = "line", x = "at", y = ["a", "b", "c", "d", "e", "f", "g", "h"] }

[[pane]]
id = "turns"
cell = "turns"
title = "Two sensors read in turn"
[pane.chart]
kind = "line"
x = "at"
y = "load"
by = "sensor"
marks = [{ y = [20, 100], label = "Normal" }]
series.east.label = "East side"

[[pane]]
id = "sparse"
cell = "sparse"
title = "Four days in three years"
chart = { kind = "column", x = "day", y = "n" }

[[pane]]
id = "crossed"
cell = "years"
title = "A goal across columns"
[pane.chart]
kind = "column"
x = "year"
y = "visits"
labels = true
marks = [
  { y = 5000000, label = "Goal" },
  { x = 2020, label = "The first of them" },
  { x = 2021, label = "The second of them" },
  { x = 2022, label = "The third of them" },
]

[[pane]]
id = "low"
cell = "chosen"
title = "In a low pane"
chart = { kind = "line", x = "day", y = "revenue", by = "region", x_title = "Day", y_title = "Dollars" }
layout = { columns = 4, height = 170 }

[[pane]]
id = "short"
cell = "totals"
title = "Few pixels to the unit"
chart = { kind = "bar", x = "region", y = "revenue", suffix = " a month" }
layout = { columns = 3 }

[[pane]]
id = "narrow"
cell = "odd"
title = "Unbroken_name_of_something"
chart = { kind = "column", x = "name", y = "share" }
layout = { columns = 2 }

[[pane]]
id = "late"
cell = "totals"
title = "In a closed section"
chart = { kind = "column", x = "region", y = "revenue" }

[[section]]
title = "Later"
panes = ["late"]
collapsed = true
`;

// Two weeks of two regions, and one row each of two with awkward names.
function sales(times = 1) {
  const rows = ["day,region,revenue,orders"];
  for (let d = 1; d <= 14; d++) {
    const day = `2026-08-${String(d).padStart(2, "0")}`;
    rows.push(`${day},north,${(1000 + 10 * d) * times},${10 + d}`, `${day},south,${(500 + 25 * d) * times},${20 - d}`);
  }
  rows.push(`2026-08-02,${HOSTILE},300,3`, `2026-08-09,${LONG},700,2`);
  return rows.join("\n") + "\n";
}

const files = {
  "app.toml": app,
  "sales.csv": sales(),
  "odd.csv": "name,at,change,share\nfirst,2026-08-01,0.4,1\nsecond,2026-08-02,-0.5,2\nthird,2026-08-03,0.05,\n" +
    "fourth,2026-08-04,0,5\nfifth,2026-08-05,-0.02,\nsixth,2026-08-06,0.3,4\nseventh,2026-08-07,0.1,3\n",
  // One reading of each in the middle is missing, which is a gap and not the other one's turn.
  "turns.csv": "at,sensor,load\n" + Array.from({ length: 40 }, (_, i) =>
    [new Date(Date.UTC(2026, 7, 1, 0, i)).toISOString(), i % 2 ? "east" : "west", i === 20 || i === 21 ? "" : 3000 + 40 * i].join(",")).join("\n") + "\n",
  "sparse.csv": "day,n\n2024-02-03,3\n2024-02-05,4\n2025-11-20,5\n2026-08-01,2\n",
  "years.csv": "year,visits\n" + Array.from({ length: 12 }, (_, i) => `${2015 + i},${Math.round(2.1e6 * 1.32 ** i)}`).join("\n") + "\n",
  "many.csv": "at,a,b,c,d,e,f,g,h\n" + Array.from({ length: 1000 }, (_, i) => [
    new Date(Date.UTC(2026, 7, 1, 0, i)).toISOString(),
    ...Array.from({ length: 8 }, (_, s) => Math.round(1000 * (s + Math.sin(i / 40 + s))) / 1000)].join(",")).join("\n") + "\n",
};

const CHARTED = ["line", "column", "bar", "signed", "lying", "gaps", "goal", "folded", "years", "wide",
                 "turns", "sparse", "crossed", "low", "short", "narrow"];
const pane = (id) => `document.querySelector('.pane[data-id=${id}]')`;
const $ = (id, selector) => `${pane(id)}.querySelector(${JSON.stringify(selector)})`;
const all = (id, selector) => `[...${pane(id)}.querySelectorAll(${JSON.stringify(selector)})]`;
const choose = (region) => `(() => { const s = document.querySelector('#controls select');
  s.value = '${region}'; s.dispatchEvent(new Event('change', { bubbles: true })); })()`;

// What is wrong with a drawing, in a list, read back from the screen the way a person would: the
// words along the value axis give its scale, and the end of each mark is read off that.
const READ = (id) => `(() => {
  const wrong = [], pane = ${pane(id)}, c = panes.get("${id}").chart, lying = c.opt.kind === "bar";
  const middle = (b) => (lying ? b.left + b.right : b.top + b.bottom) / 2;
  const amount = (s) => {
    const [, sign, digits, unit] = /^(-?)[^\\d.]*([\\d.,]+)([KMBT]?)$/.exec(s) || [];
    return (sign ? -1 : 1) * Number((digits || "?").replace(/,/g, "")) * { "": 1, K: 1e3, M: 1e6, B: 1e9, T: 1e12 }[unit || ""];
  };
  const grid = [...pane.querySelectorAll(".back .rule, .back .zero")].map((e) => middle(e.getBoundingClientRect()));
  const axis = [...pane.querySelectorAll(".back text:not(.title)")].filter((e) => e.getAttribute("text-anchor") === (lying ? "middle" : "end"))
    .map((e) => [amount(e.textContent), middle(e.getBoundingClientRect()), e.textContent]);
  if (axis.length < 2) return ["no axis"];
  const [[v0, p0], [v1, p1]] = [axis[0], axis[axis.length - 1]];
  const place = (v) => p0 + ((p1 - p0) * (v - v0)) / (v1 - v0);
  const near = (what, is, should) => { if (!(Math.abs(is - should) <= 1.5)) wrong.push(what + " is at " + is + " and not " + should); };
  for (const [v, p, words] of axis) {
    near("the word " + words, p, place(v));
    if (!grid.some((g) => Math.abs(g - p) <= 1.5)) wrong.push("no line at " + words);
  }
  for (const e of lying ? [] : pane.querySelectorAll(".goal-name")) {
    if (e.getBoundingClientRect().bottom > Math.max(p0, p1) + 1.5) wrong.push("'" + e.textContent + "' is under the axis");
  }
  const { top } = pane.querySelector(".plot svg").getBoundingClientRect(), { series } = c.view;
  if (c.opt.kind === "line") {
    // Each path goes through the numbers of its series, in their order.
    series.forEach((s, i) => {
      const paths = c.marks.filter((m) => m.series === i).map((m) => m.node.tagName === "circle"
        ? [Number(m.node.getAttribute("cy"))] : [...m.node.getAttribute("d").matchAll(/[ML](\\S+) ([^ML]+)/g)].map((q) => Number(q[2])));
      const drawn = paths.flat(), numbers = s.y.filter((v) => v !== null);
      if (drawn.length !== numbers.length) wrong.push(s.name + " has " + drawn.length + " points for " + numbers.length);
      numbers.forEach((v, k) => near(s.name + "'s " + v, top + drawn[k], place(v)));
    });
    return wrong;
  }
  const keys = [...pane.querySelectorAll(".legend button svg rect")].map((e) => getComputedStyle(e).fill);
  let bars = 0;
  for (const { node, row, series: i } of c.marks) {
    const v = series[i].y[row], b = node.getBoundingClientRect(), what = c.xText(row) + ", " + series[i].name;
    const [foot, end] = lying === v >= 0 ? [lying ? b.left : b.top, lying ? b.right : b.bottom] : [lying ? b.right : b.bottom, lying ? b.left : b.top];
    near("the foot of " + what, foot, place(0));
    near("the end of " + what, end, place(v));
    if (lying ? b.height < 9 : b.width < 9) wrong.push(what + " is a hair");
    if (keys.length && getComputedStyle(node).fill !== keys[i]) wrong.push(what + " is not the colour of its name");
    bars += 1;
  }
  if (bars !== series.flatMap((s) => s.y).filter((v) => v !== null).length) wrong.push(bars + " bars");
  if (c.opt.labels && lying) {
    const said = [...pane.querySelectorAll(".front .value")].map((e) => amount(e.textContent));
    if (said.join() !== series[0].y.filter((v) => v !== null).join()) wrong.push("the numbers are " + said);
  }
  return wrong;
})()`;

// What is wrong with how a page is laid out, in a list: words over other words or out of their
// card, shapes out of their card, a page wider than its window.
export const CROWDED = `(() => {
  const wrong = [];
  const inside = (box, card) => box.left >= card.left - 1 && box.right <= card.right + 1 &&
    box.top >= card.top - 1 && box.bottom <= card.bottom + 1;
  for (const pane of document.querySelectorAll(".pane.charted:not([hidden])")) {
    const card = pane.getBoundingClientRect(), name = pane.dataset.id;
    if (!card.width) continue;
    const words = [...pane.querySelectorAll("svg text, .swap, .age")].map((e) => [e.textContent, e.getBoundingClientRect()]);
    // A line of the title at a time: a box around all of them is as wide as the widest.
    const title = pane.querySelector("h2"), lines = document.createRange();
    if (title) lines.selectNodeContents(title);
    for (const line of title ? lines.getClientRects() : []) words.push([title.textContent, line]);
    words.forEach(([text, a], i) => {
      if (!inside(a, card)) wrong.push(name + ": '" + text + "' leaves its card");
      for (const [other, b] of words.slice(i + 1)) {
        const [wide, tall] = [Math.min(a.right, b.right) - Math.max(a.left, b.left),
                              Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top)];
        if (wide > 1 && tall > 4) wrong.push(name + ": '" + text + "' is over '" + other + "'");
      }
    });
    const solid = ["column", "bar"].includes(panes.get(name).chart.opt.kind);
    for (const m of pane.querySelectorAll(".mark")) {
      const a = m.getBoundingClientRect();
      if (!inside(a, card)) wrong.push(name + ": a mark leaves its card");
      for (const e of solid ? pane.querySelectorAll(".front .value") : []) {
        const b = e.getBoundingClientRect();
        if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1 &&
            Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 4) wrong.push(name + ": '" + e.textContent + "' is over a bar");
      }
    }
  }
  if (document.documentElement.scrollWidth > innerWidth) wrong.push("the page is wider than its window");
  return wrong;
})()`;

export default async function (t) {
  await t.serve(files);

  for (const scheme of ["light", "dark"]) {
    for (const width of [1280, 390]) {
      await t.open({ width, scheme });
      const drawn = await t.read(`${JSON.stringify(CHARTED)}.filter((id) =>
        document.querySelectorAll('.pane[data-id=' + id + '] .marks .mark').length > 0)`);
      t.check(`every chart is drawn, ${scheme}, ${width} wide`,
        drawn.length === CHARTED.length && !t.faults.length && !(await t.read("document.querySelector('.err')")),
        { drawn, faults: t.faults, said: await t.read("[...document.querySelectorAll('.err')].map((e) => e.textContent)") });
      const crowded = await t.read(CROWDED);
      t.check(`and nothing is over anything else, ${scheme}, ${width} wide`, !crowded.length, crowded.slice(0, 8));
    }
  }

  await t.open();
  // What a style comes to on the page, and not what was asked for: a rule can outweigh an attribute.
  const wears = `(name) => { const probe = document.body.appendChild(document.createElement("i"));
    probe.style.color = "var(--" + name + ")"; const is = getComputedStyle(probe).color; probe.remove(); return is; }`;

  // ── what is drawn ──
  for (const id of ["line", "column", "bar", "signed", "lying", "gaps", "goal", "years", "turns", "crossed"]) {
    const wrong = await t.read(READ(id));
    t.check("the drawing of '" + id + "' says the numbers it was sent", !wrong.length, wrong.slice(0, 6));
  }
  t.check("a thousand rows are one path for each series, and no point is an element until it is asked for",
    await t.read(`${all("wide", ".marks *")}.length === 8 && ${all("wide", "svg *")}.length < 80`),
    await t.read(`${all("wide", "svg *")}.length`));
  t.check("a line is not drawn over a gap, and a point between two gaps is a dot",
    await t.read(`${all("gaps", ".marks path.line")}.length === 2 && ${all("gaps", ".marks circle.point")}.length === 1`),
    await t.read(`${all("gaps", ".marks *")}.map((e) => e.outerHTML)`));
  t.check("a moment that only another series was read at is not a gap, and a lost reading is",
    await t.read(`${all("turns", ".marks path.line")}.length === 4 && ${all("turns", ".marks circle")}.length === 0`),
    await t.read(`${all("turns", ".marks *")}.map((e) => e.outerHTML)`));
  const hang = await t.read(`(() => {
    const zero = ${$("signed", "path.zero")}.getBoundingClientRect().top;
    return ${all("signed", ".marks path")}.map((e) => { const b = e.getBoundingClientRect(); return Math.abs(b.bottom - zero) < 1.5 ? "up" : Math.abs(b.top - zero) < 1.5 ? "down" : "?"; });
  })()`);
  t.check("a column stands on zero, or hangs from it when it is a loss",
    hang.join() === "up,down,up,up,down,up,up", hang);
  t.check("a goal, a moment and a band are drawn and named",
    await t.read(`${all("line", ".goal")}.length === 2 && ${all("line", ".band")}.length === 1 &&
      ["Goal $900", "Launch", "Outage"].every((w) => ${all("line", ".front text")}.some((e) => e.textContent === w))`),
    await t.read(`${all("line", ".front *")}.map((e) => e.outerHTML)`));
  // The point of a day, which the marks of that day have to be at.
  const marked = await t.read(`(() => { const c = panes.get("line").chart, { left } = ${$("line", ".plot svg")}.getBoundingClientRect();
    const day = (n) => left + c.hits.find((h) => h.row === n - 1).x;
    const launch = ${all("line", ".goal")}.map((e) => e.getBoundingClientRect()).find((b) => b.width < 2).left;
    const outage = ${$("line", ".band")}.getBoundingClientRect();
    return [launch - day(4), outage.left - day(6), outage.right - day(7)]; })()`);
  t.check("the moment is on its day, and the band goes from its first to its last",
    marked.every((by) => Math.abs(by) < 1.5), marked);
  t.check("a goal is drawn over an edge of the card's colour where it crosses a bar, and not over a line",
    await t.read(`(() => { const goals = ${all("crossed", ".front .goal")}, is = (${wears})("panel");
      return goals.length === 4 && goals.every((e) => { const under = e.previousElementSibling;
        return under.classList.contains("edge") && under.getAttribute("d") === e.getAttribute("d") && getComputedStyle(under).stroke === is &&
          parseFloat(getComputedStyle(under).strokeWidth) > parseFloat(getComputedStyle(e).strokeWidth); }) &&
        !${$("line", ".edge")}; })()`),
    await t.read(`${all("crossed", ".front path")}.map((e) => e.outerHTML)`));
  t.check("and under every word and number that is over the bars",
    await t.read(`(() => { const kinds = ${all("crossed", ".front *")}.map((e) => e.tagName);
      return kinds.lastIndexOf("path") < kinds.indexOf("text"); })()`),
    await t.read(`${all("crossed", ".front *")}.map((e) => e.tagName)`));
  t.check("a name the author gave a series is the one in the legend",
    (await t.read(`${all("turns", ".legend .name")}.map((e) => e.textContent)`)).join() === "west,East side",
    await t.read(`${all("turns", ".legend .name")}.map((e) => e.textContent)`));
  const dates = await t.read(`${all("sparse", ".back text")}.map((e) => e.textContent).filter((w) => /[a-z]/i.test(w))`);
  t.check("dates of several years say so from the first of them",
    dates[0] === "Feb 3, 2024" && dates.includes("Nov 20, 2025") && dates.includes("Aug 1, 2026"), dates);
  const widths = await t.read(`${all("sparse", ".marks path")}.map((e) => e.getBoundingClientRect().width)`);
  t.check("and a column with room to be seen is not a hair, whatever is close to another",
    widths.length === 4 && widths[2] >= 2.9 && widths[3] >= 2.9, widths);
  const low = await t.read(`[${$("low", ".plot")}.clientHeight, ${$("low", ".marks")}.getBoundingClientRect().height,
    ${$("low", ".legend")}.clientHeight, ${pane("low")}.clientHeight, ${pane("low")}.scrollHeight]`);
  t.check("a low pane is a chart and not a legend", low[1] > 8 && low[2] < low[0] && low[4] <= low[3], low);
  const lines = await t.read(`${all("low", ".back .rule, .back .zero")}.map((e) => e.getBoundingClientRect().top).sort((a, b) => a - b)`);
  t.check("nor is it titles, or lines with no room between them",
    lines[lines.length - 1] - lines[0] > low[0] / 2 && lines.every((y, i) => !i || y - lines[i - 1] >= 12), lines);
  t.check("a title in a narrow pane has all of its width",
    await t.read(`getComputedStyle(${$("narrow", "h2")}).paddingRight === "0px" && getComputedStyle(${$("low", "h2")}).paddingRight !== "0px"`),
    await t.read(`getComputedStyle(${$("narrow", "h2")}).paddingRight`));
  const short = await t.read(`[...document.querySelectorAll(".charted svg text")].map((e) =>
    [e.textContent, e.getComputedTextLength() - wide(e.textContent)]).filter(([, by]) => by > 2)`);
  t.check("no number is wider than the page took it to be", !short.length, short.slice(0, 8));
  const strokes = await t.read(`(() => { const is = ${wears}; return [${all("line", ".goal")}.map((e) => getComputedStyle(e).stroke),
    [is("muted"), is("c-violet")]]; })()`);
  t.check("each in the colour it was given", strokes[0].join() === strokes[1].join(), strokes);
  const fills = await t.read(`(() => { const is = ${wears}; return [${all("folded", ".marks path")}.map((e) => getComputedStyle(e).fill),
    [is("accent"), is("accent"), is("c-grey")], panes.get("folded").chart.view.x.names]; })()`);
  t.check("what is left over is added up in a grey bar",
    fills[0].join() === fills[1].join() && fills[2][2].startsWith("Other ("), fills);
  t.check("a series in two colours has both of them in the legend",
    (await t.read(`${all("line", ".legend button")}.map((b) => b.querySelectorAll("svg path").length)`)).join() === "1,2,1,1",
    await t.read(`${all("line", ".legend svg")}.map((e) => e.outerHTML)`));
  const numbered = await t.read(`${all("years", ".front .value")}.map((e) => e.textContent)`);
  t.check("most of twelve columns have their number, and none has it cut",
    numbered.length >= 6 && numbered.every((n) => /^\d+(\.\d+)?M$/.test(n)), numbered);
  t.check("the words of a goal are at the end of its line where no column is",
    await t.read(`(() => { const words = ${$("goal", ".goal-name")}.getBoundingClientRect();
      return ${all("goal", ".marks path")}.every((e) => { const b = e.getBoundingClientRect();
        return b.right < words.left || b.left > words.right || b.bottom < words.top || b.top > words.bottom; }); })()`),
    await t.read(`${$("goal", ".goal-name")}.outerHTML`));
  t.check("the number of a point is over it, or under it where the line only goes up from there",
    (await t.read(`panes.get("gaps").chart.hits.map((h) => {
      const words = ${all("gaps", ".front .value")}.find((e) => e.textContent === String([1, 2, 0, 5, 0, 4, 3][h.row]));
      return !words ? "none" : Number(words.getAttribute("y")) > h.y ? "under" : "over"; })`)).join() === "under,over,over,over,under",
    await t.read(`${all("gaps", ".front .value")}.map((e) => e.outerHTML)`));
  t.check("a name in the data is written as it is, and never as markup",
    await t.read(`!window.hacked && !document.querySelector(".pane img") &&
      ${all("line", ".legend .name")}.some((e) => e.textContent === ${JSON.stringify(HOSTILE)})`),
    await t.read(`${all("line", ".legend .name")}.map((e) => e.textContent)`));

  // Each bar as [where it starts, where it ends], from the zero line and in shares of a track.
  const old = await t.read(`${all("old", ".bar-track")}.map((track) => {
    const [fill, zero] = [...track.children].map((e) => e.getBoundingClientRect()), room = track.clientWidth;
    return [fill.left, fill.right].map((x) => Math.round(100 * (x - zero.left) / room)); })`);
  t.check("a `bar` pane shows numbers under 1 at their size, and a loss to the left of zero",
    [[0, 44], [-56, 0], [0, 6], [0, 0], [-2, 0], [0, 33], [0, 11]]
      .every((ends, i) => ends.every((at, k) => Math.abs(at - old[i][k]) <= 1)), old);
  t.check("and every zero of it is in one line",
    await t.read(`new Set(${all("old", ".bar-zero")}.map((e) => Math.round(e.getBoundingClientRect().left))).size === 1`),
    await t.read(`${all("old", ".bar-zero")}.map((e) => e.getBoundingClientRect().left)`));

  // ── reading it ──
  const spot = async (id, along) => t.read(`(() => { ${pane(id)}.scrollIntoView({ block: "center" });
    const b = ${$(id, ".plot")}.getBoundingClientRect(); return [b.left + b.width * ${along}, b.top + b.height / 2]; })()`);
  await t.point(...await spot("line", 0.99));
  const TIP = "(() => { const e = document.getElementById('chart-tip'); return !e || e.hidden ? null : e.innerText.replace(/\\s+/g, ' ').trim(); })()";
  const tip = await t.read(TIP);
  t.check("the tooltip names the day and every series on it",
    (tip || "").startsWith("Aug 14, 2026 north $1140 south $850 "), tip);
  t.check("and a dot marks each of them", await t.read(`${all("line", ".over circle")}.length === 2`),
    await t.read(`${all("line", ".over *")}.length`));
  // In the middle, where a tooltip that reads the last row or stands in a corner is found out.
  const [x, y] = await t.read(`(() => { const b = ${$("line", ".plot")}.getBoundingClientRect();
    return [b.left + panes.get("line").chart.hits.find((h) => h.row === 3).x + 3, b.top + b.height / 2]; })()`);
  await t.point(x, y);
  const fourth = await t.read(TIP);
  t.check("it says the day the pointer is nearest to, and what the author called it",
    (fourth || "").startsWith("Aug 4, 2026 Launch north $1040 south $600"), fourth);
  const stands = await t.read(`(() => { const b = document.getElementById("chart-tip").getBoundingClientRect();
    return { beside: Math.min(Math.abs(b.left - ${x}), Math.abs(b.right - ${x})), above: Math.min(Math.abs(b.top - ${y}), Math.abs(b.bottom - ${y})),
      inside: b.left >= 0 && b.top >= 0 && b.right <= innerWidth && b.bottom <= innerHeight }; })()`);
  t.check("beside the pointer, and inside the window", stands.inside && stands.beside < 24 && stands.above < 24, stands);
  await t.point(2, 2);
  t.check("which goes away with the pointer", (await t.read(TIP)) === null, await t.read(TIP));

  await t.read(`${$("line", ".plot")}.focus()`);
  await t.press("ArrowRight", "ArrowRight");
  const said = () => t.read(`${$("line", ".said")}.textContent`);
  t.check("what they say is read out when it is changed", (await t.read(`${$("line", ".said")}.getAttribute("aria-live")`)) === "polite",
    await t.read(`${$("line", ".said")}.outerHTML`));
  t.check("the arrow keys say a day and its numbers", (await said()).startsWith("Aug 2, 2026, north $1020, south $550, <img"), await said());
  await t.press("ArrowDown");
  t.check("down says one series of it", (await said()) === "Aug 2, 2026, north $1020", await said());
  await t.press("End", "ArrowDown");
  t.check("End goes to the last day", (await said()) === "Aug 14, 2026, south $850", await said());
  t.check("the summary is a sentence", (await t.read(`${$("line", ".plot")}.getAttribute("aria-label")`))
    .startsWith("Line chart: Revenue by day. 4 series, 14 values from Aug 1, 2026 to Aug 14, 2026. Highest $1140 at Aug 14, 2026, north"),
    await t.read(`${$("line", ".plot")}.getAttribute("aria-label")`));

  // ── new numbers under a reader ──
  await t.read(`${$("line", ".legend button")}.click()`);
  await t.until(`${all("line", ".marks .dim")}.every((e) => getComputedStyle(e).opacity < 0.5)`, "a series that was not picked fades");
  t.check("the series that was picked does not fade with the others",
    await t.read(`${all("line", ".marks .mark:not(.dim)")}.length === 1 && getComputedStyle(${$("line", ".marks .mark:not(.dim)")}).opacity === "1"`),
    await t.read(`${all("line", ".marks .mark")}.map((e) => [e.className.baseVal, getComputedStyle(e).opacity])`));
  await t.read(`${$("column", ".swap")}.click()`);
  await t.read(`${$("line", ".plot")}.focus()`);
  await t.press("ArrowLeft");
  const before = await said();
  await t.read(`window.was = { chart: ${$("line", ".chart")}, live: 0 };
    new MutationObserver(() => { was.live += 1; }).observe(${$("line", ".said")}, { childList: true, characterData: true, subtree: true })`);
  t.write("sales.csv", sales(2));
  await t.until(`${$("line", ".plot")}.getAttribute("aria-label").includes("$2280")`, "the new rows arrive");
  const kept = await t.read(`({
    same: was.chart === ${$("line", ".chart")},
    focus: document.activeElement === ${$("line", ".plot")},
    tip: ${TIP},
    picked: ${all("line", ".legend button")}.filter((b) => b.getAttribute("aria-pressed") === "true").map((b) => b.textContent),
    dimmed: ${all("line", ".marks .dim")}.length,
    table: !${$("column", ".chart-table")}.hidden,
    spoke: was.live })`);
  t.check("a refresh keeps the focus, the place and the tooltip there, with the new number in it",
    kept.same && kept.focus && (kept.tip || "").startsWith("Aug 13, 2026") && kept.tip.includes("south $1650"), kept);
  t.check("it keeps the series that was picked and the table that was asked for",
    kept.picked.join() === "north" && kept.dimmed === 3 && kept.table, kept);
  t.check("and it says nothing", kept.spoke === 0 && (await said()) === before, kept);

  // ── the table ──
  const table = await t.read(`${all("column", ".chart-table tr")}.map((r) => [...r.children].map((c) => c.textContent))`);
  const rows = await t.read(`${all("table", "tbody tr")}.map((r) => [...r.children].map((c) => c.textContent))`);
  t.check("the table has the numbers of the rows it was drawn from",
    table[0].join() === "Region,revenue,orders" && JSON.stringify(table.slice(1)) === JSON.stringify(rows) && rows.length === 4,
    { table, rows });
  await t.read(`${$("column", ".swap")}.click()`);
  t.check("and the chart comes back", await t.read(`${$("column", ".chart-table")}.hidden && ${all("column", ".marks path")}.length === 8`),
    await t.read(`${all("column", ".marks path")}.length`));

  // ── a reconnect ──
  await t.read(`${$("bar", ".swap")}.click()`);
  await t.stop();
  await t.until("document.getElementById('offline').style.display !== 'none'", "the page says that it lost its server");
  await t.start();
  await t.until(`document.getElementById('offline').style.display === 'none' && was.chart !== ${$("line", ".chart")}`, "the page is back", 40000);
  await t.settle();
  t.check("after a reconnect the same series is picked and the same table is open",
    await t.read(`${$("line", ".legend button[aria-pressed=true]")}.textContent === "north" && !${$("bar", ".chart-table")}.hidden`),
    await t.read(`${all("line", ".legend button")}.map((b) => b.outerHTML)`));
  await t.read(`${$("line", ".plot")}.focus()`);
  await t.press("ArrowRight");
  t.check("and the arrow keys go on from where they were", (await said()) === "Aug 14, 2026, south $1700", await said());
  await t.press("Escape");
  t.check("Escape lets go of all of it", await t.read(`${TIP} === null && !${$("line", ".dim")}`), await t.read(TIP));

  // ── a filter ──
  const colours = () => t.read(`Object.fromEntries(panes.get("line").chart.looks.map((l) => [l.name, l.solid]))`);
  const were = await colours();
  await t.read(choose("south"));
  await t.until(`${all("line", ".legend button")}.length === 1`, "the filter is applied");
  const are = await colours();
  t.check("a series keeps its colour when a filter leaves it alone", are.south && are.south === were.south, { were, are });
  const tall = await t.read(`${pane("line")}.offsetHeight`);
  await t.read(choose("nowhere"));
  await t.until(`${pane("line")}.innerText.includes("No rows to draw.")`, "a filter that leaves nothing says so");
  t.check("a chart with no rows says so, and is as tall as it was",
    Math.abs((await t.read(`${pane("line")}.offsetHeight`)) - tall) < 40, { was: tall, is: await t.read(`${pane("line")}.offsetHeight`) });
  await t.read(choose("all"));
  await t.until(`${all("line", ".marks path")}.length >= 2`, "and it is drawn again when there are rows");

  // ── hidden, and shown ──
  t.check("a chart in a closed section is not drawn", !(await t.read($("late", ".plot svg"))), "it was");
  await t.read(`setSection("later", "collapsed", false)`);
  await t.until(`${all("late", ".marks path")}.length === 4`, "it is drawn when the section is opened");
  t.check("and is when it is opened, to the size of its card",
    await t.read(`Math.abs(${$("late", ".plot svg")}.viewBox.baseVal.width - ${$("late", ".plot")}.clientWidth) < 1`),
    await t.read(`${$("late", ".plot svg")}.getAttribute("viewBox")`));

  const drawnLate = `${all("late", ".back text")}.map((e) => e.textContent).filter((w) => /[a-z<]/.test(w))`;
  await t.read(`setSection("later", "collapsed", true)`);
  await t.read(choose("south"));
  await t.until(`panes.get("late").chart.view.x.names.length === 1`, "a chart that is hidden is sent its numbers");
  await t.settle();
  await t.read(`setSection("later", "collapsed", false)`);
  await t.settle();
  t.check("one that was hidden while its numbers changed is drawn from the new ones when it is shown again",
    (await t.read(drawnLate)).join() === "south" && !(await t.read(READ("late"))).length,
    { names: await t.read(drawnLate), wrong: await t.read(READ("late")) });
  await t.read(choose("all"));
  await t.until(`${all("late", ".marks path")}.length === 4`, "and goes on from there");

  // ── on paper ──
  await t.open({ scheme: "dark" });
  await t.read(`matchMedia("print").addEventListener("change", (e) => { if (e.matches) window.paper = {
    late: ${all("late", ".marks path")}.length,
    fits: Math.abs(${$("line", ".plot svg")}.viewBox.baseVal.width - ${$("line", ".plot")}.getBoundingClientRect().width) < 1,
    width: ${$("line", ".plot")}.clientWidth,
    blue: getComputedStyle(document.documentElement).getPropertyValue("--c-blue"),
    buttons: ${all("line", ".swap")}.map((b) => getComputedStyle(b).display).join() }; })`);
  const wide = await t.read(`${$("line", ".plot")}.clientWidth`);
  await t.print();
  const paper = await t.read("window.paper");
  t.check("a printed page has every chart, one in a closed section too, drawn to the width of the paper",
    paper && paper.late === 4 && paper.fits && paper.width < wide, { paper, wide });
  t.check("in the light colours, with no buttons", paper && paper.blue === "#257de0" && paper.buttons === "none", paper);
  await t.settle();
  t.check("and the screen is as it was", await t.read(`${$("line", ".plot svg")}.viewBox.baseVal.width === ${wide}`),
    await t.read(`${$("line", ".plot svg")}.getAttribute("viewBox")`));

  // ── a drawing that throws ──
  await t.open();
  await t.read(`window.drawing = CHARTS.line.draw; CHARTS.line.draw = () => { throw new Error("a fault in a drawing"); };
    window.building = rowsTable; rowsTable = () => { throw new Error("a fault in a table"); }`);
  await t.read(choose("north"));
  await t.until(`${pane("line")}.innerText.includes("a fault in a drawing")`, "a drawing that throws says so in its card");
  t.check("so does any other pane", await t.read(`${pane("table")}.innerText.includes("a fault in a table")`), await t.read(`${pane("table")}.innerText`));
  t.check("and the charts after it are drawn", await t.read(`${all("bar", ".marks path")}.length === 1`), await t.read(`${all("bar", ".marks path")}.length`));
  await t.read(`CHARTS.line.draw = window.drawing; rowsTable = window.building`);
  await t.read(choose("south"));
  await t.until(`${all("line", ".marks path")}.length === 1 && ${all("table", "tbody tr")}.length === 1`,
    "the controls still work, and the next numbers are drawn");
  t.check("the controls still work, and the next numbers are drawn", true);
  t.check("what went wrong is in the console", t.faults.some((f) => f.includes("a fault in a drawing")), t.faults);
}
