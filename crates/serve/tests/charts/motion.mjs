// The entrance and the brush: what moves by itself, and what a reader moves.

const pane = (id, cell, title, is) => `
[[pane]]
id = "${id}"
cell = "${cell}"
title = "${title}"
chart = { ${is} }
`;

const app = `
[app]
title = "Motion"

[[source]]
name = "sales"
csv = "sales.csv"
refresh_secs = 1

[[source]]
name = "steps"
csv = "steps.csv"
refresh_secs = 1

[[input]]
name = "region"
label = "Region"
select = { options = ["all", "north", "nowhere"], default = "all" }

[[cell]]
name = "chosen"
from = "sales"
[[cell.step]]
filter = { column = "region", op = "eq", param = "region", skip_when = "all" }
${pane("line", "chosen", "Revenue by day", 'kind = "line", x = "day", y = "revenue", by = "region", brush = true')}
${pane("column", "steps", "By step", 'kind = "column", x = "step", y = "n", labels = true, brush = true')}
${pane("bar", "steps", "Lying down", 'kind = "bar", x = "step", y = "n", labels = true')}
${pane("calendar", "steps", "A calendar", 'kind = "calendar", x = "day", y = "n"')}
${pane("heat", "sales", "A heatmap", 'kind = "heatmap", x = "day", by = "region", y = "revenue"')}
${pane("many", "many", "A thousand cells", 'kind = "heatmap", x = "at", by = "who", y = "n"')}
${pane("still", "steps", "Not this one", 'kind = "column", x = "step", y = "n", animate = false')}
${pane("area", "sales", "Piled up", 'kind = "area", x = "day", y = "revenue", by = "region", stack = true, brush = true')}
${pane("combo", "steps", "Two in one", 'kind = "combo", x = "step", y = "n", line = "day_n", brush = true, provisional = true')}
${pane("waits", "sales", "How they are spread", 'kind = "histogram", x = "revenue"')}
${pane("bridge", "steps", "From one to the next", 'kind = "waterfall", x = "step", y = "n"')}
${pane("points", "steps", "Two together", 'kind = "scatter", x = "day_n", y = "n"')}
${pane("pie", "steps", "Slices", 'kind = "pie", x = "step", y = "n"')}
${pane("donut", "steps", "With a hole", 'kind = "donut", x = "step", y = "n"')}
${pane("rings", "steps", "Rings", 'kind = "radial", x = "step", y = "n", max = 200')}
${pane("gauge", "one", "On a scale", 'kind = "gauge", max = 200, marks = [{ y = [0, 60], label = "low", color = "red" }, { y = 150, label = "goal" }]')}
${pane("radar", "steps", "A web", 'kind = "radar", x = "step", y = ["n", "day_n"]')}
${pane("funnel", "steps", "Steps", 'kind = "funnel", x = "step", y = "n"')}
${pane("tiles", "steps", "Tiles", 'kind = "treemap", x = "step", y = "n"')}
${pane("flows", "steps", "Flows", 'kind = "sankey", x = ["step", "day"], y = "n"')}
${pane("late", "steps", "In a closed section", 'kind = "column", x = "step", y = "n"')}
[[source]]
name = "many"
csv = "many.csv"

[[cell]]
name = "one"
from = "steps"
[[cell.step]]
filter = { column = "step", op = "eq", value = "seen" }
[[cell.step]]
scalar = { column = "n" }

[[section]]
title = "Later"
panes = ["late"]
collapsed = true
`;

const DAY = 86400000;
const date = (i) => new Date(Date.UTC(2026, 6, 1) + i * DAY).toISOString().slice(0, 10);
const list = (many, of) => Array.from({ length: many }, (_, i) => of(i));
const sales = (from, to) => "day,region,revenue\n" + list(to - from, (i) => from + i)
  .map((i) => `${date(i)},north,${1000 + 10 * i}\n${date(i)},south,${i < 20 ? 50 : 5000}`).join("\n") + "\n";
const steps = (times = 1) => "step,day,n,day_n\n" + ["seen", "tried", "bought", "kept", "told"].map((s, i) => `${s},${date(i)},${times * (50 - 10 * i)},${3 + i}`).join("\n") + "\n";
const files = {
  "app.toml": app, "sales.csv": sales(0, 40), "steps.csv": steps(),
  "many.csv": "at,who,n\n" + list(1000, (i) => `${i % 50},${100 + Math.floor(i / 50)},${(i * 7) % 100}`).join("\n") + "\n",
};

// What each pane plays. Marks open, grow or are wiped into view, and what is in front of them is shown.
const WAYS = {
  line: ["shown", "wiped"], area: ["shown", "wiped"], many: ["shown", "wiped"],
  column: ["grown", "shown"], bar: ["grown", "shown"], waits: ["grown", "shown"], bridge: ["grown", "shown"],
  combo: ["grown", "shown", "wiped"],
  pie: ["opened", "shown"], donut: ["opened", "shown"], rings: ["opened", "shown"], gauge: ["opened", "shown"], radar: ["opened", "shown"],
  calendar: ["opened", "shown"], heat: ["opened", "shown"], points: ["opened", "shown"], funnel: ["opened", "shown"],
  tiles: ["opened", "shown"], flows: ["opened", "shown"],
};

const chart = (id) => `panes.get("${id}").chart`;
const PLAYED = "Object.fromEntries(Object.entries(window.played).map(([id, names]) => [id, [...new Set(names)].sort().join()]))";
const COUNT = "Object.values(window.played).flat().length";
// Written down before the page's own script runs: every animation that began inside a chart, and
// how far on the first one of a drawing was when it did.
const WATCH = `window.played = {}; document.addEventListener("animationstart", (e) => {
  const pane = e.target.closest && e.target.closest(".pane.charted");
  if (pane && e.animationName.startsWith("chart-")) (played[pane.dataset.id] = played[pane.dataset.id] || []).push(e.animationName);
}, true);`;
const BOXES = `Object.fromEntries([...panes].filter(([, p]) => p.chart && p.chart.marks).map(([id, p]) => [id, p.chart.marks.map(({ node }) => {
  const b = node.getBoundingClientRect(), o = p.chart.plot.getBoundingClientRect(); return [b.left - o.left, b.top - o.top, b.width, b.height].map(Math.round); })]))`;
const region = (value) => `(() => { const s = document.querySelector('#controls select');
  s.value = '${value}'; s.dispatchEvent(new Event('change', { bubbles: true })); })()`;

export default async function (t) {
  await t.serve(files);
  const watched = async (script) => {
    const { identifier } = await t.call("Page.addScriptToEvaluateOnNewDocument", { source: script });
    return () => t.call("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  };
  const unwatch = await watched(WATCH);

  // ── the entrance ──
  await t.open();
  await t.sleep(300);
  t.check("nothing moves for a reader who has asked for less motion", (await t.read(COUNT)) === 0, await t.read("window.played"));
  const whole = await t.read(BOXES);

  await t.open({ motion: true });
  await t.sleep(1000);
  const played = await t.read(PLAYED);
  t.check("every kind arrives in its own way, and one that is told not to does not",
    Object.keys(WAYS).length === Object.keys(played).length && Object.entries(WAYS).every(([id, ways]) => played[id] === ways.map((w) => "chart-" + w).join()), played);
  t.check("a thousand marks arrive as one", await t.read(`${chart("many")}.marks.length === 1000 && played.many.length < 10`), await t.read("played.many.length"));
  const landed = await t.read(BOXES);
  t.check("and what has arrived is where it would have been without", JSON.stringify(landed) === JSON.stringify(whole),
    Object.keys(whole).filter((id) => JSON.stringify(landed[id]) !== JSON.stringify(whole[id])));
  t.check("nothing is left to play again", !(await t.read("document.querySelector('.arriving')")), "a chart is still arriving");

  const before = await t.read(COUNT);
  for (const times of [2, 3]) {
    t.write("steps.csv", steps(times));
    await t.until(`${chart("bar")}.view.series[0].y[0] === ${50 * times}`, "the next numbers");
  }
  t.check("it does not play again when the numbers change", (await t.read(COUNT)) === before, [before, await t.read(COUNT)]);
  await t.read("window.old = " + chart("bar"));
  await t.stop();
  await t.sleep(300);
  await t.start();
  await t.until(`${chart("bar")} && ${chart("bar")} !== old && ${chart("bar")}.marks.length === 5`, "the page finds the server again");
  await t.sleep(300);
  t.check("nor after a reconnect, which builds every chart again", (await t.read(COUNT)) === before, [before, await t.read(COUNT)]);

  const section = "document.querySelector('.group h3 button, .group .toggle, .group summary, .group button')";
  await t.read(`${section}.click()`);
  await t.until(`${chart("late")}.marks && ${chart("late")}.marks.length === 5`, "the section is open");
  await t.until("(played.late || []).length >= 5", "it arrives when it is first seen");
  t.check("a chart in a closed section arrives when that is opened", true);
  await t.sleep(1000);
  const late = await t.read("played.late.length");
  await t.read(`${section}.click()`);
  await t.settle();
  await t.read(`${section}.click()`);
  await t.sleep(200);
  t.check("and once: it is there when the section is opened again", (await t.read("played.late.length")) === late, [late, await t.read("played.late.length")]);

  // Drawn again halfway, as a refresh or a new width would.
  await t.open({ motion: true });
  const along = await t.read(`(async () => { const c = ${chart("bar")}; c.keep.arrived = false; redraw(c);
    const far = () => c.marks.map(({ node }) => Number(node.getAnimations()[0].effect.getComputedTiming().progress));
    await new Promise((r) => setTimeout(r, 250));
    const was = far(); redraw(c); await new Promise((r) => requestAnimationFrame(r)); return [was, far()]; })()`);
  t.check("one that is drawn again on its way goes on from where it was",
    along[0][0] > 0.2 && along[0].every((was, i) => along[1][i] >= was - 0.01) && along[1][0] < 1.01 && along[0][4] < along[0][0], along);
  const paper = await t.read(`(async () => { ${chart("bar")}.keep.arrived = false; redraw(${chart("bar")}); })()`)
    .then(() => t.call("Emulation.setEmulatedMedia", { media: "print" })).then(() => t.read("document.getAnimations().filter((a) => /^chart-/.test(a.animationName)).length"));
  t.check("and on paper nothing is half way", paper === 0, paper);
  await t.call("Emulation.setEmulatedMedia", { media: "" });

  t.write("steps.csv", steps());
  await t.until(`${chart("bar")}.view.series[0].y[0] === 50`, "the first numbers again");
  const unhide = await watched("Object.defineProperty(document, 'hidden', { get: () => !window.looking });");
  await t.open({ motion: true });
  await t.read("window.looking = true; document.dispatchEvent(new Event('visibilitychange'))");
  await t.sleep(200);
  t.check("a page opened in the background is found whole", (await t.read(COUNT)) === 0 && JSON.stringify(await t.read(BOXES)).startsWith(JSON.stringify(whole).slice(0, -1)),
    await t.read(PLAYED));
  await unhide();
  await unwatch();

  // ── the brush ──
  await t.open();
  const rows = (id) => t.read(`[${chart(id)}.first, ${chart(id)}.last]`);
  const days = () => t.read(`[${chart("line")}.first, ${chart("line")}.last].map((row) => new Date(${chart("line")}.axis.at[row] * 1000).toISOString().slice(0, 10))`);
  const edges = `[...${chart("line")}.strip.querySelectorAll("input")]`;
  t.check("there is a strip where one was asked for, and nowhere else",
    (await t.read("[...document.querySelectorAll('.brush')].filter((e) => e.clientHeight).map((e) => e.closest('.pane').dataset.id)")).join() === "line,column,area,combo",
    await t.read("[...document.querySelectorAll('.brush')].map((e) => e.closest('.pane').dataset.id)"));
  t.check("with every row in it, and the whole of it chosen", (await rows("line")).join() === "0,39" && await t.read(`${chart("line")}.strip.querySelectorAll(".small .mark").length === 2 &&
    ${chart("line")}.strip.classList.contains("whole")`), await rows("line"));
  const high = await t.read(`[...${chart("line")}.back.querySelectorAll("text[text-anchor=end]")].pop().textContent`);

  // With the keyboard.
  await t.read(`${edges}[0].focus()`);
  await t.press("ArrowRight", "ArrowRight", "ArrowRight");
  t.check("an arrow key moves an edge by a row", (await rows("line")).join() === "3,39", await rows("line"));
  await t.read(`${edges}[1].focus()`);
  await t.press("Home");
  t.check("an edge stops before the other one", (await rows("line")).join() === "3,4", await rows("line"));
  await t.press(...list(8, () => "ArrowRight"));
  t.check("and says the day it is on", (await t.read(`${edges}.map((e) => e.getAttribute("aria-label") + " " + e.getAttribute("aria-valuetext"))`)).join("; ") === "From Jul 4, 2026; To Jul 13, 2026",
    await t.read(`${edges}.map((e) => e.getAttribute("aria-valuetext"))`));
  t.check("the plot is of those rows alone, on an axis that suits them",
    await t.read(`(() => { const c = ${chart("line")}, all = c.hits.map((h) => h.row), texts = [...c.back.querySelectorAll("text")].map((e) => e.textContent);
      return Math.min(...all) === 3 && Math.max(...all) === 12 && !texts.includes("${high}") && !texts.some((w) => w.startsWith("Aug")); })()`),
    await t.read(`[...${chart("line")}.back.querySelectorAll("text")].map((e) => e.textContent)`));
  t.check("and the table is of all of them", (await t.read(`tableOf(${chart("line")}).rows.length`)) === 40, "");
  await t.read(`${chart("line")}.plot.focus()`);
  await t.press("End");
  t.check("the arrow keys on the plot stay inside it", (await t.read(`${chart("line")}.live.textContent`)).startsWith("Jul 13, 2026"), await t.read(`${chart("line")}.live.textContent`));
  await t.press("Escape");

  // New rows, at both ends.
  await t.read(`${edges}[0].focus()`);
  t.write("sales.csv", sales(2, 45));
  await t.until(`${chart("line")}.rows === 43`, "the next rows");
  t.check("a refresh leaves it on its days and the focus where it was", (await days()).join() === "2026-07-04,2026-07-13" && await t.read(`document.activeElement === ${edges}[0]`), await days());
  await t.read(region("nowhere"));
  await t.until(`${chart("line")}.rows === 0`, "no rows");
  t.check("there is none when there is nothing to choose from", await t.read(`${chart("line")}.strip.hidden`), "a strip");
  await t.read(region("all"));
  await t.until(`${chart("line")}.rows === 43`, "every row again");
  t.check("and it is there again after a filter", (await days()).join() === "2026-07-04,2026-07-13", await days());
  await t.read(`${edges}[1].focus()`);
  await t.press("Escape");
  t.check("Escape shows every row", (await rows("line")).join() === "0,42", await rows("line"));

  // With the mouse.
  const strip = (id) => t.read(`(() => { const s = ${chart(id)}.strip; s.scrollIntoView({ block: "center" }); const { left, top, height } = s.getBoundingClientRect(), { x } = ${chart(id)}.inSmall;
    return { y: top + height / 2, at: Array.from({ length: ${chart(id)}.rows }, (_, row) => left + x(row)) }; })()`);
  const mouse = async (y, path, buttons = 1) => {
    const send = (type, x) => t.call("Input.dispatchMouseEvent", { type, x, y, button: "left", buttons, clickCount: 1 });
    await send("mouseMoved", path[0]);
    await send("mousePressed", path[0]);
    for (const x of path.slice(1)) await send("mouseMoved", x);
    await send("mouseReleased", path[path.length - 1]);
    await t.settle();
  };
  let { y, at } = await strip("line");
  await mouse(y, [at[10], at[14], at[20]]);
  t.check("dragging over the strip chooses what is under it", (await rows("line")).join() === "10,20", await rows("line"));
  await mouse(y, [at[15], at[18], at[25]]);
  t.check("dragging the window moves it, and it is as long as it was", (await rows("line")).join() === "20,30", await rows("line"));
  await mouse(y, [at[25], at[42] + 900, at[42] + 900, at[35]]);
  t.check("up to the end and back", (await rows("line")).join() === "30,40", await rows("line"));
  await mouse(y, [at[30] + 1, at[33], at[36]]);
  t.check("dragging an edge moves that edge", (await rows("line")).join() === "36,40", await rows("line"));
  await mouse(y, [at[5], at[5]]);
  t.check("a press outside brings the nearest edge there", (await rows("line")).join() === "5,40", await rows("line"));

  // A window on the newest rows.
  await mouse(y, [at[40], at[41], at[42]]);
  await mouse(y, [at[5], at[20], at[36]]);
  t.check("it can be on the newest row", (await days()).join() === "2026-08-08,2026-08-14", await days());
  t.write("sales.csv", sales(4, 50));
  await t.until(`${chart("line")}.rows === 46`, "newer rows");
  t.check("and goes along with it, as long as it was", (await days()).join() === "2026-08-13,2026-08-19", await days());
  await t.read("window.old = " + chart("line"));
  await t.stop();
  await t.start();
  await t.until(`${chart("line")} && ${chart("line")} !== old && ${chart("line")}.marks`, "the page finds the server again");
  t.check("after a reconnect it is still there", (await days()).join() === "2026-08-13,2026-08-19", await days());
  await t.read(`${chart("line")}.strip.dispatchEvent(new MouseEvent("dblclick", { bubbles: true }))`);
  t.check("a double press shows every row", (await rows("line")).join() === "0,45", await rows("line"));

  // Names, and a finger.
  await t.call("Emulation.setTouchEmulationEnabled", { enabled: true });
  ({ y, at } = await strip("column"));
  const touch = (type, x, down = y) => t.call("Input.dispatchTouchEvent", { type, touchPoints: type === "touchEnd" ? [] : [{ x, y: down }] });
  await touch("touchStart", at[4] + 30);
  await touch("touchMove", at[4]);
  await touch("touchMove", at[3]);
  await touch("touchMove", at[2]);
  await touch("touchEnd");
  await t.settle();
  t.check("a finger moves an edge that it is near", (await rows("column")).join() === "0,2", await rows("column"));
  t.check("a window has the whole of its first and its last bar in it", await t.read(`(() => { const c = ${chart("column")}, hold = c.strip.querySelector(".hold").getBoundingClientRect();
    const bars = [...c.strip.querySelectorAll(".small .mark")].map((e) => e.getBoundingClientRect());
    return bars.length === 5 && hold.left <= bars[0].left + 1 && hold.right >= bars[2].right - 1 && hold.right < bars[3].left; })()`), "");
  await t.call("Emulation.setTouchEmulationEnabled", { enabled: false });
  t.write("steps.csv", steps().replace("tried", "asked"));
  await t.until(`${chart("column")}.view.x.names[1] === "asked"`, "another name");
  t.check("on names it stays from the first to the last of them", (await rows("column")).join() === "0,2", await rows("column"));

  // On the other kinds that take one.
  const shown = (id, from, to) => t.read(`(() => { const c = ${chart(id)}; choose(c, ${from}, ${to}); c.nearest(0, 0); const rows = c.hits.map((h) => h.row);
    const top = (row) => Math.min(...c.hits.filter((h) => h.row === row).map((h) => h.y)), sum = (row) => c.view.series.reduce((n, s) => n + s.y[row], 0);
    return { rows: [Math.min(...rows), Math.max(...rows)].join(), top: top(${to}), sum: c.p.y(sum(${to})), unsure: c.marks.filter((m) => m.node.classList.contains("unsure")).length,
      small: c.small.querySelectorAll(".unsure").length, read: lines(c, { row: ${to}, series: null }).head.join() }; })()`);
  const pile = await shown("area", 10, 20);
  t.check("a window on a pile is of its rows, and the parts are still on top of each other",
    pile.rows === "10,20" && Math.abs(pile.top - pile.sum) < 0.01, pile);
  const [part, end] = [await shown("combo", 0, 2), await shown("combo", 2, 4)];
  t.check("the row that is not finished is the newest there is, and not the last in the window",
    part.unsure === 0 && part.read === "bought" && end.unsure > 0 && end.read === "told,Provisional" && part.small === end.small && part.small > 0, [part, end]);

  // Where there is no place for one.
  await t.read(`${chart("line")}.swap.click()`);
  t.check("it is not there beside the table", !(await t.read(`${chart("line")}.strip.clientHeight`)), "a strip");
  await t.read(`${chart("line")}.swap.click()`);
  await t.call("Emulation.setEmulatedMedia", { media: "print" });
  t.check("nor on paper", !(await t.read(`${chart("line")}.strip.clientHeight`)), "a strip");
  await t.call("Emulation.setEmulatedMedia", { media: "" });
  for (const [width, scheme] of [[390, "light"], [1280, "dark"], [390, "dark"]]) {
    await t.open({ width, scheme });
    const fits = await t.read(`(() => { const c = ${chart("line")}, s = c.strip.getBoundingClientRect(), p = c.plot.getBoundingClientRect();
      return s.height === 36 && Math.abs(s.left - p.left) < 1 && Math.abs(s.width - p.width) < 1 && s.top >= p.bottom && document.documentElement.scrollWidth <= innerWidth; })()`);
    t.check(`it is under its plot, ${scheme}, ${width} wide`, fits && !t.faults.length, t.faults);
  }
}
