// Areas, combinations and stacks, and the looks a word gives to a line or a column.
//
// A stack is read back from the screen: every edge of it off the words along the axis, and every
// part against its number. A look is whatever the browser came to, and not what it was asked for.

const app = `
[app]
title = "Looks"

[app.theme]
palette = ["violet", "#0f62fe", "aqua"]

[[source]]
name = "spend"
csv = "spend.csv"

[[source]]
name = "weeks"
csv = "weeks.csv"

[[source]]
name = "holes"
csv = "holes.csv"

[[source]]
name = "quiet"
csv = "quiet.csv"

[[source]]
name = "some"
csv = "some.csv"
[[source]]
name = "long"
csv = "long.csv"

[[source]]
name = "owed"
csv = "owed.csv"

[[pane]]
id = "area"
cell = "weeks"
title = "Won"
chart = { kind = "area", x = "week", y = "won" }

[[pane]]
id = "piled"
cell = "spend"
title = "Spend by channel"
chart = { kind = "area", x = "day", y = "spend", by = "channel", stack = true, curve = "smooth", prefix = "$" }

[[pane]]
id = "shares"
cell = "spend"
title = "Shares of spend"
chart = { kind = "column", x = "day", y = "spend", by = "channel", stack = "percent", labels = true, prefix = "$" }

[[pane]]
id = "signed"
cell = "weeks"
title = "Won, lost and moved"
chart = { kind = "column", x = "week", y = ["won", "moved", "gone"], stack = true }

[[pane]]
id = "bars"
cell = "weeks"
title = "Lying down"
chart = { kind = "bar", x = "week", y = ["won", "moved"], stack = true, labels = true }

[[pane]]
id = "combo"
cell = "weeks"
title = "Won, and the goal"
layout = { height = 320 }
[pane.chart]
kind = "combo"
x = "week"
y = ["won", "moved"]
line = "goal"
stack = true
dots = "last"
series.moved.fill = "hatched"
series.goal = { color = "grey", dashed = true, label = "The goal" }

[[pane]]
id = "holes"
cell = "holes"
title = "One that is missing, and one that is not there"
chart = { kind = "area", x = "day", y = "n", by = "who", stack = true }

[[pane]]
id = "nothing"
cell = "quiet"
title = "Shares of nothing"
chart = { kind = "area", x = "day", y = ["a", "b"], stack = "percent" }

[[pane]]
id = "looks"
cell = "weeks"
title = "Every look of a line"
[pane.chart]
kind = "line"
x = "week"
y = ["won", "goal"]
curve = "smooth"
dots = true
glow = true
provisional = true
series.won = ["blue", "violet"]
series.goal.dashed = true

[[pane]]
id = "fills"
cell = "weeks"
title = "A pattern each"
[pane.chart]
kind = "column"
x = "week"
y = ["won", "goal", "moved"]
provisional = true
series.won.fill = "dotted"
series.goal.fill = "gradient"

[[pane]]
id = "tallest"
cell = "weeks"
title = "The largest stands out"
chart = { kind = "column", x = "week", y = ["won", "moved"], stack = true, highlight = "max" }

[[pane]]
id = "newest"
cell = "weeks"
title = "So does the newest"
chart = { kind = "column", x = "week", y = "won", highlight = "last", color = ["blue", "aqua"] }

[[pane]]
id = "some"
cell = "some"
title = "Not everybody has everything"
chart = { kind = "bar", x = "who", y = "n", by = "what", stack = true, labels = true }

[[pane]]
id = "somes"
cell = "some"
title = "And as shares"
chart = { kind = "bar", x = "who", y = "n", by = "what", stack = "percent", labels = true }

[[pane]]
id = "long"
cell = "long"
title = "Numbers longer than the card"
layout = { columns = 3 }
chart = { kind = "bar", x = "who", y = "n", labels = true }

[[pane]]
id = "longer"
cell = "long"
title = "And on a pile"
layout = { columns = 3 }
chart = { kind = "bar", x = "who", y = ["n", "m"], stack = true, labels = true, prefix = "$", suffix = " a month" }

[[pane]]
id = "owed"
cell = "owed"
title = "And under zero"
layout = { columns = 3 }
chart = { kind = "bar", x = "who", y = ["n", "m"], stack = true, labels = true, prefix = "$", suffix = " a month" }

[[pane]]
id = "even"
cell = "weeks"
title = "Two colours and no fade"
chart = { kind = "area", x = "week", y = "won", fill = "solid", color = ["blue", "aqua"] }
`;

const files = {
  "app.toml": app,
  // The third day comes to nothing, and thirds of anything do not come out even.
  "spend.csv": "day,channel,spend\n" + [["search", 100, 40, 0, 10, 1], ["social", 100, 0.5, 0, 200, 1], ["email", 100, 300, 0, 20, 998]]
    .flatMap(([who, ...spend]) => spend.map((v, i) => `2026-08-0${i + 1},${who},${v / 3}`)).join("\n") + "\n",
  "weeks.csv": "week,won,moved,gone,goal\nW1,10,4,-3,12\nW2,25,3,-6,14\nW3,20,12,0,16\nW4,30,1,-9,18\nW5,12,6,-2,20\n",
  "some.csv": "who,what,n\nalpha,new,50\nalpha,old,70\nbeta,old,30\ngamma,new,40\n",
  "long.csv": "who,n,m\nalpha,1000000000000,700000000000\nbeta,1,2\n",
  "owed.csv": "who,n,m\nalpha,-5000,-3500\ngamma,-12000,-8400\nzeta,-9000,-6300\n",
  "quiet.csv": "day,a,b\n2026-08-01,0,0\n2026-08-02,0,0\n",
  "holes.csv": "day,who,n\n" + ["1,old,30", "2,old,32", "2,new,5", "3,old,", "3,new,9", "4,old,28", "4,new,6", "5,old,31"]
    .map((r) => "2026-08-0" + r).join("\n") + "\n",
};

const CHARTED = ["area", "piled", "shares", "signed", "bars", "combo", "holes", "looks", "fills", "tallest", "newest", "some", "somes", "long", "longer", "owed"];
const pane = (id) => `document.querySelector('.pane[data-id=${id}]')`;
const $ = (id, selector) => `${pane(id)}.querySelector(${JSON.stringify(selector)})`;
const all = (id, selector) => `[...${pane(id)}.querySelectorAll(${JSON.stringify(selector)})]`;

// What is wrong with a stack, in a list. The words along the value axis give its scale; the end of
// each part has to be at the sum of it and those before it on its side of zero.
const PILED = (id) => `(() => {
  const wrong = [], pane = ${pane(id)}, c = panes.get("${id}").chart, lying = c.opt.kind === "bar", { series } = c.view;
  const middle = (b) => (lying ? b.left + b.right : b.top + b.bottom) / 2;
  const axis = [...pane.querySelectorAll(".back text:not(.title)")].filter((e) => e.getAttribute("text-anchor") === (lying ? "middle" : "end"))
    .map((e) => [Number(e.textContent.replace(/[$%,]/g, "")), middle(e.getBoundingClientRect())]);
  const [[v0, p0], [v1, p1]] = [axis[0], axis[axis.length - 1]];
  const place = (v) => p0 + ((p1 - p0) * (v - v0)) / (v1 - v0);
  const near = (what, is, should) => { if (!(Math.abs(is - should) <= 1.5)) wrong.push(what + " is at " + is + " and not " + should); };
  const line = [].concat(c.opt.line || []), piled = series.filter((s) => !line.includes(s.name));
  const ends = (row) => {
    let up = 0, down = 0;
    const whole = c.opt.stack === "percent" ? piled.reduce((a, s) => a + s.y[row], 0) / 100 : 1;
    return piled.map(({ y: { [row]: v } }) => (v === null ? null : v < 0 ? [down / whole, (down += v) / whole] : [up / whole, (up += v) / whole]));
  };
  const { top } = pane.querySelector(".plot svg").getBoundingClientRect();
  piled.forEach((s, i) => {
    const mine = c.marks.filter((m) => m.series === i);
    if (c.opt.kind === "area") {
      // The end of every piece of the line is a number, in their order.
      const drawn = mine.filter((m) => m.node.classList.contains("line")).flatMap((m) =>
        m.node.getAttribute("d").split(/(?=[MLC])/).map((q) => top + Number(q.trim().split(/[ ,]/).pop())));
      const rows = s.y.map((_, row) => row).filter((row) => ends(row)[i]);
      if (drawn.length !== rows.length) wrong.push(s.name + " has " + drawn.length + " points for " + rows.length);
      rows.forEach((row, k) => near(s.name + " of row " + row, drawn[k], place(ends(row)[i][1])));
      return;
    }
    s.y.forEach((v, row) => {
      const m = mine.find((m) => m.row === row), [from, to] = ends(row)[i], what = s.name + " of row " + row;
      if (!m) return v ? wrong.push(what + " is not drawn") : null;
      const b = m.node.getBoundingClientRect(), edge = m.node.hasAttribute("stroke") ? 0.5 : 0;
      const [near0, far] = lying === to >= from ? [lying ? b.left : b.top, lying ? b.right : b.bottom] : [lying ? b.right : b.bottom, lying ? b.left : b.top];
      near("the end of " + what, far, place(to));
      // Up to two pixels short of the one it stands on, so that two pieces are two.
      const gap = Math.abs(near0 - place(from));
      if (gap > 2.6 + edge || (from && Math.abs(to - from) * Math.abs((p1 - p0) / (v1 - v0)) > 8 && gap < 1)) wrong.push(what + " starts " + gap + " from " + from);
    });
  });
  return wrong;
})()`;

// Words over other words, or out of their card.
const CROWDED = `(() => {
  const wrong = [];
  for (const pane of document.querySelectorAll(".pane.charted")) {
    const card = pane.getBoundingClientRect(), id = pane.dataset.id;
    const words = [...pane.querySelectorAll("svg text")].map((e) => [e.textContent, e.getBoundingClientRect()]);
    words.forEach(([text, a], i) => {
      if (a.left < card.left - 1 || a.right > card.right + 1 || a.top < card.top - 1 || a.bottom > card.bottom + 1) wrong.push(id + ": '" + text + "' leaves its card");
      for (const [other, b] of words.slice(i + 1)) {
        if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 4) {
          wrong.push(id + ": '" + text + "' is over '" + other + "'");
        }
      }
    });
  }
  if (document.documentElement.scrollWidth > innerWidth) wrong.push("the page is wider than its window");
  return wrong;
})()`;

export default async function (t) {
  await t.serve(files);
  for (const scheme of ["dark", "light"]) {
    for (const width of [390, 1280]) {
      await t.open({ width, scheme });
      const drawn = await t.read(`${JSON.stringify(CHARTED)}.filter((id) => document.querySelectorAll('.pane[data-id=' + id + '] .marks .mark').length > 0)`);
      t.check(`every look is drawn, ${scheme}, ${width} wide`, drawn.length === CHARTED.length && !t.faults.length, { drawn, faults: t.faults });
      const crowded = await t.read(CROWDED);
      t.check(`and no words are over others, ${scheme}, ${width} wide`, !crowded.length, crowded.slice(0, 8));
      const wrong = await t.read(`[].concat(${["piled", "shares", "signed", "bars", "combo", "tallest"].map(PILED).join(", ")})`);
      t.check(`each part of a stack ends where the parts so far add up to, ${scheme}, ${width} wide`, !wrong.length, wrong.slice(0, 6));
    }
  }

  const said = (id) => t.read(`${$(id, ".said")}.textContent`);
  const summary = (id) => t.read(`${$(id, ".plot")}.getAttribute("aria-label")`);
  const table = async (id) => {
    await t.read(`${$(id, ".swap")}.click()`);
    const rows = await t.read(`${all(id, ".chart-table tr")}.map((r) => [...r.children].map((c) => c.textContent).join("|"))`);
    await t.read(`${$(id, ".swap")}.click()`);
    return rows;
  };
  // From the first row on.
  const read = async (id, ...keys) => {
    await t.read(`${$(id, ".plot")}.focus()`);
    await t.press("Escape", "ArrowRight", ...keys);
    return said(id);
  };

  // ── what a stack says ──
  t.check("the parts are read out with what they come to, and add up to it",
    (await read("piled")) === "Aug 1, 2026, search $33.34, social $33.33, email $33.33, Total $100", await said("piled"));
  t.check("one part of it is read out with the total", (await read("piled", "ArrowDown")) === "Aug 1, 2026, search $33.34, Total $100", await said("piled"));
  const spoken = await summary("piled");
  t.check("the summary of a stack is about its totals",
    spoken.startsWith("Stacked area chart: Spend by channel. 3 series, 5 values from Aug 1, 2026 to Aug 5, 2026. Highest total $333.33 at Aug 5, 2026; lowest total $0 at Aug 3, 2026"), spoken);
  t.check("a share is read out beside its amount, and a small one is not nothing",
    (await read("shares", "End")) === "Aug 5, 2026, search $0.333 · <1%, social $0.333 · <1%, email $332.66 · >99%, Total $333.33", await said("shares"));
  t.check("shares come to 100 although three thirds of 100 do not",
    (await read("shares")) === "Aug 1, 2026, search $33.34 · 34%, social $33.33 · 33%, email $33.33 · 33%, Total $100", await said("shares"));
  t.check("a day of nothing has no shares, no columns and a sentence",
    (await read("shares", "ArrowRight", "ArrowRight")) === "Aug 3, 2026, search $0, social $0, email $0, Total $0" &&
      (await t.read(`!panes.get("shares").chart.marks.some((m) => m.row === 2) && ${pane("shares")}.innerText.includes("\`2026-08-03\` adds up to 0, so it has no shares.")`)),
    [await said("shares"), await t.read(`${pane("shares")}.innerText`)]);
  t.check("the axis of shares ends at 100%", (await t.read(`${all("shares", ".back text")}.map((e) => e.textContent)`)).includes("100%") &&
    !(await t.read(`${all("shares", ".back text")}.some((e) => parseFloat(e.textContent) > 100 && e.textContent.endsWith("%"))`)),
    await t.read(`${all("shares", ".back text")}.map((e) => e.textContent)`));
  t.check("so it does when there is nothing to have a share of",
    (await t.read(`${all("nothing", ".back text")}.map((e) => e.textContent)`)).includes("100%") &&
      (await t.read(`${pane("nothing")}.innerText.includes("2 of 2 rows add up to 0, so they have no shares.")`)),
    await t.read(`${pane("nothing")}.innerText`));
  const signed = await table("signed");
  t.check("the table has a column for the total, losses and all",
    signed.join(" / ") === "week|won|moved|gone|Total / W1|10|4|-3|11 / W2|25|3|-6|22 / W3|20|12|0|32 / W4|30|1|-9|22 / W5|12|6|-2|16", signed);
  const combo = await table("combo");
  t.check("the line of a combo is not in the total, and stands after it",
    combo[0] === "week|won|moved|Total|The goal" && combo[1] === "W1|10|4|14|12", combo);
  t.check("the number at the end of a bar is what its parts come to",
    await t.read(`["14", "28", "32", "31", "18"].every((sum) => ${all("bars", ".front .value")}.some((e) => e.textContent === sum))`),
    await t.read(`${all("bars", ".front .value")}.map((e) => e.textContent)`));
  const some = await t.read(`["some", "somes"].map((id) => [...document.querySelector('.pane[data-id=' + id + ']').querySelectorAll(".front .value")].map((e) => e.textContent).sort().join(" "))`);
  t.check("a part that has no row in a pile has no number there, and the others keep theirs",
    some[0] === "120 30 30 40 40 50 70" && some[1] === "100% 100% 42% 58%", some);
  // One that runs off its card is read as another number: 1,000,000,000,0 is ten times too few. Which
  // of them have room is the font's to say, and that is not the same on every machine.
  const MAY = {
    long: ["1,000,000,000,000", "1T", "1"],
    longer: ["$1,700,000,000,000 a month", "$1.7T a month", "$3 a month"],
    owed: ["-$8500 a month", "-$20,400 a month", "-$20.4K a month", "-$15,300 a month", "-$15.3K a month"],
  };
  const ended = await t.read(`Object.fromEntries(${JSON.stringify(Object.keys(MAY))}.map((id) => {
    const pane = document.querySelector('.pane[data-id=' + id + ']'), card = pane.getBoundingClientRect();
    const box = (e) => { const b = e.getBoundingClientRect(); return [b.left, b.right, b.top, b.bottom]; };
    const others = [...pane.querySelectorAll(".back text")].map(box);
    return [id, [...pane.querySelectorAll(".front .value")].map((e) => { const [l, r, a, b] = box(e);
      return { text: e.textContent, inside: l >= card.left && r <= card.right,
               clear: !others.some((o) => o[0] < r && o[1] > l && o[2] < b && o[3] > a) }; })];
  }))`);
  t.check("a number with no room at the end of a bar is short, or is not there, and is never cut",
    Object.entries(ended).every(([id, all]) => all.length && all.every((n) => MAY[id].includes(n.text) && n.inside && n.clear)) &&
      ended.long.some((n) => n.text.startsWith("1T") || n.text.startsWith("1,")), ended);

  // ── gaps ──
  const holes = await t.read(`panes.get("holes").chart.marks.map((m) => [m.series, m.node.getAttribute("class"), m.node.getAttribute("d")])`);
  const of = (series, kind) => holes.filter(([s, name]) => s === series && name.startsWith(kind));
  t.check("a stacked area stops at a number that is missing",
    of(0, "area").length === 2, holes);
  t.check("and goes on where a part has no row, as thin as nothing",
    of(1, "area").length === 1 && of(1, "line")[0][2].split("L").length === 5, holes);
  t.check("what is missing is said to be missing, and is in no total",
    (await read("holes", "ArrowRight", "ArrowRight")) === "Aug 3, 2026, old —, new 9, Total 9" &&
      (await t.read(`${pane("holes")}.innerText.includes("\`2026-08-03\` has a number missing, so its total is of the others.")`)),
    [await said("holes"), await t.read(`${pane("holes")}.innerText`)]);

  // ── looks ──
  const style = (id, selector, ...names) => t.read(`${all(id, selector)}.map((e) => { const s = getComputedStyle(e); return ${JSON.stringify(names)}.map((n) => s[n]).join(); })`);
  const inks = await t.read(`(() => { const probe = document.body.appendChild(document.createElement("i"));
    const is = Object.fromEntries(["c-violet", "c-aqua", "c-blue", "c-orange", "panel", "accent"].map((name) => { probe.style.color = "var(--" + name + ")"; return [name, getComputedStyle(probe).color]; }));
    probe.remove(); return is; })()`);
  const fade = await t.read(`(() => { const e = ${$("area", ".marks .area")}, mask = document.getElementById(e.getAttribute("mask").slice(5, -1));
    const ink = document.getElementById(mask.firstChild.getAttribute("fill").slice(5, -1));
    return { fill: getComputedStyle(e).fill, stops: [...ink.children].map((s) => Number(s.getAttribute("stop-opacity"))), foot: Number(ink.getAttribute("y2")),
      zero: e.getBBox().y + e.getBBox().height }; })()`);
  t.check("an area nobody dressed is its colour, fading until it is gone at the axis",
    fade.fill === inks.accent && fade.stops.length === 2 && fade.stops[0] > 0.3 && fade.stops[1] < 0.05 && Math.abs(fade.foot - fade.zero) < 1, fade);
  t.check("the app's palette is what series take, in its order, and the page's own after it",
    (await style("piled", ".marks .line", "stroke")).join(" ") === [inks["c-violet"], "rgb(15, 98, 254)", inks["c-aqua"]].join(" ") &&
      (await t.read(`wheel().join()`)) === "violet,#0f62fe,aqua,blue,orange,yellow,magenta,green",
    [await style("piled", ".marks .line", "stroke"), await t.read("wheel()")]);
  const kept = await t.read(`[["red", "red"], ["bad"], ["url(//x)"], [], "red", ["red", "blue", "aqua", "green", "#111", "#222", "#333", "#444", "#555"], ["#abc", "red", "#AABBCC"], ["red", "#abc"]]
    .map((palette) => cleanTheme({ palette }).palette)`);
  t.check("a palette the server would have refused is not used", kept.slice(0, 7).every((p) => p === null || p === undefined) && kept[7].join() === "red,#abc", kept);
  t.check("a series in two colours is a gradient from left to right",
    await t.read(`(() => { const ink = document.getElementById(${$("looks", ".marks .line")}.getAttribute("stroke").slice(5, -1));
      return ink.children.length === 2 && ink.getAttribute("y1") === ink.getAttribute("y2") && Number(ink.getAttribute("x2")) > Number(ink.getAttribute("x1")); })()`),
    await t.read(`${$("looks", ".plot defs")}.innerHTML`));
  t.check("an area in two colours is seen through in a way that paper keeps",
    await t.read(`(() => { const e = ${$("even", ".marks .area")}; return getComputedStyle(e).fillOpacity === "1" && e.hasAttribute("mask"); })()`),
    await t.read(`${$("even", ".marks .area")}.outerHTML`));
  const dashes = await style("looks", ".marks .line", "strokeDasharray");
  t.check("the way to a number that is not finished is dashed, and not as a dashed series is",
    dashes.length === 4 && dashes[0] === "none" && dashes[1] !== "none" && new Set(dashes).size === 4, dashes);
  t.check("it is one curve all the same: the dashes go on from where the line stopped",
    await t.read(`(() => { const [line, rest] = ${all("looks", ".marks .line")}.map((e) => e.getAttribute("d"));
      const pairs = (d) => d.match(/-?[\\d.]+/g).map(Number), a = pairs(line).slice(-4), b = pairs(rest);
      const slope = (x0, y0, x1, y1) => (y1 - y0) / (x1 - x0);
      return a[2] === b[0] && a[3] === b[1] && Math.abs(slope(...a) - slope(...b.slice(0, 4))) < 0.02; })()`),
    await t.read(`${all("looks", ".marks .line")}.map((e) => e.getAttribute("d"))`));
  t.check("it is said as well", (await read("looks", "End")).startsWith("W5, Provisional, won 12") && (await summary("looks")).endsWith("W5 is provisional."),
    [await said("looks"), await summary("looks")]);
  t.check("every number has a dot where there is room, and only the last where that was asked",
    await t.read(`${all("looks", ".marks .point")}.length === 10 && ${all("combo", ".marks .point")}.length === 1`),
    await t.read(`[${all("looks", ".marks .point")}.length, ${all("combo", ".marks .point")}.length]`));
  const glow = await style("looks", ".marks .glow", "filter", "strokeWidth");
  t.check("a glow is a soft, wide line under the thin one",
    glow.length === 4 && glow.every((g) => /blur/.test(g) && parseFloat(g.split(",").pop()) > 4) &&
      (await t.read(`${all("looks", ".marks > *")}.map((e) => e.getAttribute("class").split(" ")[0]).join().lastIndexOf("glow") < ${all("looks", ".marks > *")}.map((e) => e.getAttribute("class").split(" ")[0]).join().indexOf("line")`)), glow);
  const bars = await t.read(`panes.get("fills").chart.marks.map((m) => { const s = getComputedStyle(m.node), id = /#([^")]+)/.exec(s.fill);
    return [m.row, m.series, id ? document.getElementById(id[1]).tagName + document.getElementById(id[1]).querySelectorAll("circle").length : "solid", s.strokeDasharray, s.stroke]; })`);
  t.check("a series is dotted, one fades and one is solid",
    bars.filter(([row]) => row < 4).every(([, s, how, dash]) => how === ["pattern1", "linearGradient0", "solid"][s] && dash === "none"), bars);
  t.check("and the last column of each is hatched, with a dashed edge",
    bars.filter(([row]) => row === 4).length === 3 && bars.filter(([row]) => row === 4).every(([, , how, dash, edge]) => how === "pattern0" && dash !== "none" && edge !== "none"), bars);
  t.check("the legend shows a pattern as one",
    (await t.read(`${all("fills", ".legend button svg")}.map((e) => e.querySelectorAll("path").length)`)).join() === "1,0,0",
    await t.read(`${all("fills", ".legend button svg")}.map((e) => e.innerHTML)`));
  t.check("in a combo the line is over the columns, on an edge of the card's colour, and a line in the legend",
    await t.read(`(() => { const kinds = ${all("combo", ".marks > *")}.map((e) => e.classList.contains("edge") ? "edge" : e.classList.contains("line") ? "line" : e.classList.contains("point") ? "point" : "bar");
      return kinds.join() === "bar,".repeat(10) + "edge,line,point" && ${all("combo", ".legend button svg")}.map((e) => e.querySelectorAll("rect").length).join() === "1,1,0"; })()`) &&
      (await style("combo", ".marks .edge", "stroke")).join() === inks.panel,
    [await t.read(`${all("combo", ".marks > *")}.map((e) => e.getAttribute("class"))`), await style("combo", ".marks .edge", "stroke")]);

  // ── highlight ──
  const strong = (id) => t.read(`panes.get("${id}").chart.marks.filter((m) => getComputedStyle(m.node).opacity === "1").map((m) => m.row)`);
  t.check("the pile that comes to the most stands out, not the one with the largest part",
    (await strong("tallest")).join() === "2,2", await strong("tallest"));
  t.check("so does the last where that was asked", (await strong("newest")).join() === "4", await strong("newest"));
  t.check("the others are fainter, and there", (await style("newest", ".marks .faint", "opacity")).join() === "0.45,0.45,0.45,0.45", await style("newest", ".marks .faint", "opacity"));
  await t.read(`${$("tallest", ".legend button")}.click()`);
  await t.until(`panes.get("tallest").chart.marks.filter((m) => m.series === 1).every((m) => getComputedStyle(m.node).opacity === "0.2")`,
    "a series that was not picked fades as it does in any chart");

  // ── on paper ──
  await t.read(`matchMedia("print").addEventListener("change", (e) => { if (e.matches) window.paper = {
    tall: ${$("combo", ".plot")}.clientHeight, layer: Number(getComputedStyle(${$("newest", ".marks")}).opacity),
    glow: getComputedStyle(${$("looks", ".marks .glow")}).display, line: getComputedStyle(${$("looks", ".marks .line")}).display }; })`);
  await t.print();
  const paper = await t.read("window.paper");
  t.check("nothing glows on paper", paper && paper.glow === "none" && paper.line !== "none", paper);
  // Chromium prints a gradient with the opacity of what came before it, and that is the rules.
  t.check("and the marks are a layer of their own, so that a gradient is as strong as on a screen",
    paper && paper.layer < 1 && paper.layer > 0.99, paper);
  t.check("and a chart in a card that was given a height is not flattened there", paper && paper.tall >= 200, paper);
}
