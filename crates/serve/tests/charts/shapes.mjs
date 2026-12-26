// Radar, funnel, treemap and sankey: whether each shape is as large as its number, whether its
// words are where it is, and whether every spoke, step, tile and flow can be read on its own.

const HOSTILE = "<img src=x onerror=window.hacked=1>";
const LONG = "a campaign with a name so long that nobody will read all of it in a chart";

const source = (name) => `[[source]]\nname = "${name}"\ncsv = "${name}.csv"\n${name === "journey" ? "refresh_secs = 1\n" : ""}`;
const app = `
[app]
title = "Shapes"

${["skills", "steps", "spend", "journey", "plans", "even"].map(source).join("\n")}

[[pane]]
id = "radar"
cell = "skills"
title = "Two teams"
chart = { kind = "radar", x = "skill", y = "score", by = "team" }

[[pane]]
id = "goal"
cell = "skills"
title = "On a scale of ten"
[pane.chart]
kind = "radar"
x = "skill"
y = "score"
by = "team"
max = 10
series.growth = { color = ["violet", "magenta"], label = "Growth team" }

[[pane]]
id = "funnel"
cell = "steps"
title = "Visit to pay"
chart = { kind = "funnel", x = "step", y = "people" }

[[pane]]
id = "coloured"
cell = "steps"
title = "The same from violet to orange"
chart = { kind = "funnel", x = "step", y = "people", color = ["violet", "orange"], labels = false }

[[pane]]
id = "tree"
cell = "spend"
title = "Spend by campaign"
chart = { kind = "treemap", x = "campaign", y = "spend", prefix = "$", suffix = " spent in a month", series = { brand = "violet" }, top = 5 }

[[pane]]
id = "grouped"
cell = "spend"
title = "Spend by channel"
chart = { kind = "treemap", x = "campaign", y = "spend", by = "channel", prefix = "$" }

[[pane]]
id = "narrow"
cell = "spend"
title = "The same in a narrow card"
layout = { columns = 3 }
chart = { kind = "treemap", x = "campaign", y = "spend", by = "channel", prefix = "$" }

[[pane]]
id = "nothing"
cell = "even"
title = "Nothing spent"
chart = { kind = "treemap", x = "name", y = "none" }

[[pane]]
id = "journey"
cell = "journey"
title = "Where visitors go"
chart = { kind = "sankey", x = ["from", "to"], y = "visitors" }

[[pane]]
id = "plans"
cell = "plans"
title = "Who moved"
[pane.chart]
kind = "sankey"
x = ["before", "after"]
y = "accounts"
series.free = { color = "red", label = "Free plan" }

[[pane]]
id = "small"
cell = "steps"
title = "In a small pane"
chart = { kind = "funnel", x = "step", y = "people" }
layout = { columns = 2, height = 130 }

[[pane]]
id = "low"
cell = "skills"
title = "A low radar"
chart = { kind = "radar", x = "skill", y = "score", by = "team" }
layout = { columns = 3, height = 160 }
`;

const journey = (home = 1000) => "from,to,visitors\n" +
  `search,home,${home}\nmail,home,200\nmail,pricing,50\nhome,pricing,300\nhome,left,500\npricing,paid,150\npricing,left,200\n`;

const files = {
  "app.toml": app,
  // `growth` was never asked about focus.
  "skills.csv": "skill,team,score\n" + [["speed", 4, 3], ["quality", 3, 4.5], ["uptime", 4.8, 2], ["morale", 2.6, 4.4], ["focus", 3.9, ""]]
    .map(([skill, a, b]) => `${skill},payments,${a}\n${skill},growth,${b}`).join("\n") + "\n",
  "steps.csv": "step,people\nvisit,1000\nsign up,420\nactivate,480\npay,96\n",
  "spend.csv": "channel,campaign,spend\nsearch,brand,4000\nsearch,shoes,2500\nsocial,video,2000\nsocial,stories,800\n" +
    `mail,"${LONG}",900\nmail,"${HOSTILE}",300\nmail,tiny,12\nsocial,nothing,0\n`,
  "journey.csv": journey(),
  "plans.csv": "before,after,accounts\nfree,free,50\nfree,pro,12\npro,free,4\npro,pro,30\n",
  "even.csv": "name,none\na,0\nb,0\n",
};

const DRAWN = ["radar", "goal", "funnel", "coloured", "tree", "grouped", "narrow", "nothing", "journey", "plans", "small", "low"];
const pane = (id) => `document.querySelector('.pane[data-id=${id}]')`;
const $ = (id, selector) => `${pane(id)}.querySelector(${JSON.stringify(selector)})`;
const all = (id, selector) => `[...${pane(id)}.querySelectorAll(${JSON.stringify(selector)})]`;
const TIP = "(() => { const e = document.getElementById('chart-tip'); return !e || e.hidden ? null : e.innerText.replace(/\\s+/g, ' ').trim(); })()";

// What is wrong with how a page is laid out: words over other words, words or shapes out of their
// card, and a page wider than its window.
const CROWDED = `(() => {
  const wrong = [];
  for (const pane of document.querySelectorAll(".pane.charted")) {
    const card = pane.getBoundingClientRect(), name = pane.dataset.id;
    const out = (b) => b.left < card.left - 1 || b.right > card.right + 1 || b.top < card.top - 1 || b.bottom > card.bottom + 1;
    const words = [...pane.querySelectorAll("svg text, .swap, .legend li")].map((e) => [e.textContent, e.getBoundingClientRect()]);
    // The title as its lines are, and not as the box they are in, which is as wide as the card.
    const title = document.createRange();
    title.selectNodeContents(pane.querySelector("h2"));
    for (const line of title.getClientRects()) words.push(["the title", line]);
    words.forEach(([text, a], i) => {
      if (out(a)) wrong.push(name + ": '" + text + "' leaves its card");
      for (const [other, b] of words.slice(i + 1)) {
        if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 4) {
          wrong.push(name + ": '" + text + "' is over '" + other + "'");
        }
      }
    });
    for (const m of pane.querySelectorAll(".marks .mark")) if (out(m.getBoundingClientRect())) wrong.push(name + ": a mark leaves its card");
  }
  if (document.documentElement.scrollWidth > innerWidth) wrong.push("the page is wider than its window");
  return wrong;
})()`;

export default async function (t) {
  await t.serve(files);
  for (const scheme of ["light", "dark"]) {
    for (const width of [1280, 390]) {
      await t.open({ width, scheme });
      const drawn = await t.read(`${JSON.stringify(DRAWN)}.filter((id) => ${"document.querySelectorAll('.pane[data-id=' + id + '] .marks .mark')"}.length > 0)`);
      t.check(`all four kinds are drawn, ${scheme}, ${width} wide`,
        drawn.length === DRAWN.length && !t.faults.length && !(await t.read("document.querySelector('.err')")), { drawn, faults: t.faults });
      const crowded = await t.read(CROWDED);
      t.check(`and nothing is over anything else, ${scheme}, ${width} wide`, !crowded.length, crowded.slice(0, 8));
    }
  }
  await t.open();
  const said = (id) => t.read(`${$(id, ".said")}.textContent`);
  // The table, which is not filled until it is asked for, and the chart again after it.
  const table = async (id) => {
    await t.read(`${$(id, ".swap")}.click()`);
    const rows = await t.read(`${all(id, ".chart-table tr")}.map((r) => [...r.children].map((c) => c.textContent).join("|"))`);
    await t.read(`${$(id, ".swap")}.click()`);
    return rows;
  };
  // The pointer in the middle of something, and what the tooltip says there.
  const over = async (element) => {
    const [x, y] = await t.read(`(() => { const e = ${element}; e.scrollIntoView({ block: "center" });
      const b = e.getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; })()`);
    await t.settle();
    await t.point(x, y);
    await t.settle();
    return t.read(TIP);
  };

  // ── radar ──
  // The middle, and how far from it the outer ring is, up the first spoke.
  const web = (id) => t.read(`(() => {
    const c = panes.get("${id}").chart, [, y1, x, y] = c.guide(0), top = ticks(0, Math.max(4.8, c.opt.max || 0), 4).hi;
    return c.hits.filter((h) => !h.node).map((h) => [c.view.series[h.series].y[h.row], (Math.hypot(h.x - x, h.y - y) * top) / (y - y1), c.names[h.series], c.xText(h.row)]); })()`);
  for (const id of ["radar", "goal"]) {
    const points = await web(id);
    t.check(`every point of '${id}' is as far from the middle as its number, and the middle is zero`,
      points.length === 9 && points.every(([is, drawn]) => Math.abs(is - drawn) < 0.05), points);
  }
  const edges = await t.read(`${all("radar", ".marks .line")}.map((e) => [e.getAttribute("d").split("M").length - 1, /Z/.test(e.getAttribute("d"))])`);
  t.check("a web with a number on every spoke is closed, and no edge is drawn to a spoke with none",
    JSON.stringify(edges) === "[[1,true],[3,false]]", edges);
  const scale = await t.read(`${all("goal", ".front .scale")}.map((e) => e.textContent)`);
  t.check("the scale goes to the `max` that was asked for", scale.at(-1) === "10", scale);
  const spoke = await over(`(() => { const c = panes.get("radar").chart; return c.over.ownerSVGElement; })()`);
  t.check("a spoke is read wherever along it the pointer is", /^(speed|quality|uptime|morale|focus) payments \S+ growth \S+$/.test(spoke || ""), spoke);
  await t.read(`${$("radar", ".plot")}.focus()`);
  await t.press("End");
  t.check("the arrow keys go round it, and a gap is said to be one", (await said("radar")) === "focus, payments 3.90, growth —", await said("radar"));
  t.check("a name the author gave is in the legend, with both of its colours",
    await t.read(`${all("goal", ".legend .name")}.map((e) => e.textContent).join() === "payments,Growth team"`),
    await t.read(`${all("goal", ".legend .name")}.map((e) => e.textContent)`));

  // ── funnel ──
  const steps = await t.read(`${all("funnel", ".marks .step")}.map((e) => { const b = e.getBoundingClientRect(); return [b.width, b.left + b.width / 2]; })`);
  t.check("a step is as wide as its number, and they stand on one middle",
    [1000, 420, 480, 96].every((n, i) => Math.abs(steps[i][0] / steps[0][0] - n / 1000) < 0.005 && Math.abs(steps[i][1] - steps[0][1]) < 0.5), steps);
  const words = await t.read(`${all("funnel", ".front text")}.map((e) => e.textContent)`);
  t.check("it says each step's number, its share of the first and of the step before",
    ["1000", "420", "42% of the first", "↓ 42%", "↓ 114%", "10% of the first", "↓ 20%"].every((w) => words.includes(w)), words);
  const thin = await over(`${all("funnel", ".marks .step")}[3]`);
  t.check("and so does the tooltip, by the names of the steps", thin === "pay people 96 of visit 10% of activate 20%", thin);
  const shares = await table("funnel");
  t.check("so does the table", shares[3] === "activate|480|48%|114%" && shares[1] === "visit|1000|100%|—", shares);
  t.check("without labels there are its steps and no numbers",
    await t.read(`${all("coloured", ".front text")}.length === 0 && ${all("coloured", ".back text")}.length === 4`),
    await t.read(`${all("coloured", "svg text")}.map((e) => e.textContent)`));
  const ends = await t.read(`(() => { const fill = ${all("coloured", ".marks .step")}.map((e) => getComputedStyle(e).fill); return [fill, new Set(fill).size]; })()`);
  t.check("two colours run from the first step to the last", ends[1] === 4, ends);

  // ── treemap ──
  // Each tile as [number, area] with the gap around it given back.
  const tiles = (id) => t.read(`(() => { const c = panes.get("${id}").chart; return c.marks.map((m) => {
    const [w, h] = ["width", "height"].map((side) => Number(m.node.getAttribute(side))); return [c.tiles[m.row].v, w * h, (w + 3) * (h + 3), c.xText(m.row)]; }); })()`);
  for (const id of ["tree", "grouped"]) {
    const is = await tiles(id), all = is.reduce((sum, i) => sum + i[0], 0), area = is.reduce((sum, i) => sum + i[2], 0);
    // Two groups are further apart than two tiles, which a share of the whole is measured beside.
    t.check(`the area of every tile of '${id}' is its number`, is.every(([v,, drawn]) => Math.abs(v / all - drawn / area) < 0.012), is);
  }
  const rest = await t.read(`${all("tree", ".marks .tile")}.map((e) => getComputedStyle(e).stroke)`);
  t.check("a tile has the colour it was given, the rest have one, and what was added up is grey and last",
    (await t.read(`panes.get("tree").chart.tiles.map((i) => tileName(panes.get("tree").chart, i.at))`)).at(-1) === "Other (3)" &&
      new Set(rest.slice(1, 5)).size === 1 && new Set(rest).size === 3, rest);
  const outside = await t.read(`["tree", "grouped"].flatMap((id) => { const { marks, front } = panes.get(id).chart, tiles = marks.map((m) => m.node.getBoundingClientRect());
    return [...front.children].filter((e) => { const b = e.getBoundingClientRect();
      return !tiles.some((a) => b.left >= a.left && b.right <= a.right && b.top >= a.top && b.bottom <= a.bottom); }).map((e) => e.textContent); })`);
  t.check("no word is wider or higher than its tile", !outside.length, outside);
  const blank = await t.read(`["tree", "grouped", "narrow"].flatMap((id) => { const { marks, front } = panes.get(id).chart;
    const words = [...front.children].map((e) => e.getBoundingClientRect());
    return marks.map((m) => m.node.getBoundingClientRect()).filter((a) => a.width >= 48 && a.height >= 24 &&
      !words.some((b) => b.left >= a.left && b.right <= a.right && b.top >= a.top && b.bottom <= a.bottom)).map((a) => [id, a.width, a.height]); })`);
  t.check("and one with room for the beginning of its name has that", !blank.length, blank);
  const spent = await table("grouped");
  t.check("the table has every name, the ones that are no tile as well, as it is written and never as markup",
    spent.includes(HOSTILE + "|mail|$300|3%") && spent.includes("nothing|social|$0|0%") && spent.length === 9 &&
      (await t.read("!window.hacked && !document.querySelector('.pane img')")), spent);
  const tile = await over(`${$("grouped", ".marks .tile")}`);
  t.check("a tile says its name, its group, its number and its share", tile === "brand search spend $4000 of all 38%", tile);
  await t.read(`${$("grouped", ".plot")}.focus()`);
  await t.press("Home", "ArrowDown", "ArrowRight");
  t.check("both pairs of arrows go from tile to tile", (await said("grouped")).startsWith("video, social, spend $2000"), await said("grouped"));
  await t.read(`${$("grouped", ".legend button")}.click()`);
  t.check("a group is picked in the legend", await t.read(`${all("grouped", ".marks .tile:not(.dim)")}.length === 2`),
    await t.read(`${all("grouped", ".marks .tile")}.map((e) => e.className.baseVal)`));
  t.check("a treemap of nothing says 0 and draws no tile",
    await t.read(`${$("nothing", ".front text")}.textContent === "0" && !${$("nothing", ".tile")}`), await t.read(`${$("nothing", "svg")}.outerHTML`));

  // ── sankey ──
  // Each flow as [number, how high it is where it starts, and where it ends], and each name.
  const flows = await t.read(`(() => { const c = panes.get("journey").chart, { links } = c.view.flow, box = c.over.ownerSVGElement.getBoundingClientRect();
    return c.marks.filter((m) => m.node.matches(".ribbon")).map(({ node, row }) => {
      const q = [...node.getAttribute("d").matchAll(/(-?[\\d.]+) (-?[\\d.]+)/g)].map((m) => [Number(m[1]), Number(m[2])]), half = q.length / 2;
      const [from, to, v] = links[c.items[row].link], bar = (i) => c.marks.find((m) => m.node.matches(".stop") && c.items[m.row].node === i).node.getBoundingClientRect();
      const [a, b] = [bar(from), bar(to)];
      return [v, q.at(-1)[1] - q[0][1], q[half][1] - q[half - 1][1], Math.abs(q[0][0] + box.left - a.right) < 1 && Math.abs(q[half - 1][0] + box.left - b.left) < 1]; }); })()`);
  const unit = flows[0][1] / flows[0][0];
  t.check("a flow is as high as its number at both ends, and goes from its name to the other",
    flows.length === 7 && flows.every(([v, a, b, joined]) => Math.abs(a - v * unit) < 0.2 && Math.abs(b - v * unit) < 0.2 && joined), flows);
  const stages = await t.read(`panes.get("journey").chart.nodes.map((n, i) => n.s + " " + panes.get("journey").chart.view.x.names[i])`);
  t.check("the stages are the order things happen in", ["0 mail", "0 search", "1 home", "2 pricing", "3 left", "3 paid"].every((s) => stages.includes(s)), stages);
  t.check("only a name that takes in more than it lets out is hatched, by the difference",
    await t.read(`(() => { const short = ${all("journey", ".short")}; const height = (e) => Number(e.getAttribute("height"));
      return short.length === 2 && Math.abs(height(short[1]) - 400 * ${unit}) < 0.2; })()`),
    await t.read(`${all("journey", ".short")}.map((e) => e.outerHTML)`));
  const summary = await t.read(`${$("journey", ".plot")}.getAttribute("aria-label")`);
  t.check("which is said as well", summary.startsWith("Sankey diagram: Where visitors go. 7 flows between 6 names. The largest is search to home, 1000.") &&
    summary.endsWith("At home 1200 goes in and 800 comes out."), summary);

  // Chromium drops the fill-opacity of a gradient from what it prints, and a flow would hide those under it.
  t.check("nothing that is filled with a gradient is pale in the one way that paper loses",
    await t.read(`[...document.querySelectorAll('.marks [fill^="url"]')].filter((e) => getComputedStyle(e).fillOpacity !== "1").length === 0 &&
      [...document.querySelectorAll(".ribbon, .tile, .web")].every((e) => getComputedStyle(e).opacity < 1)`));

  await t.read(`${$("journey", ".plot")}.focus()`);
  const heard = [];
  for (const key of ["Home", ...Array(12).fill("ArrowRight")]) { await t.press(key); heard.push(await said("journey")); }
  t.check("the arrow keys reach every name and every flow",
    new Set(heard).size === 13 && heard.includes("home, in 1200, out 800, stops here 400") &&
      heard.includes("home to left, visitors 500, of home 42%, of left 71%"), heard);
  await t.press("Escape");
  await over(`${all("journey", ".marks .stop")}[2]`);
  await t.until(`Number(getComputedStyle(${$("journey", ".ribbon")}).opacity) < 0.2`, "the flows that are not read fade");
  const lit = await t.read(`(() => { const lit = ${all("journey", ".marks .at")}; return [lit.map((e) => e.className.baseVal), ${TIP}, lit[0].getAttribute("d").split("Z").length - 1]; })()`);
  t.check("under a name are all the flows it has, and the others fade", lit[0].length === 2 && lit[0][0].includes("trail") && lit[2] === 4 && lit[1].startsWith("home in 1200"), lit);
  const lines = await table("journey");
  t.check("the table has a line for each flow", lines[0] === "from|to|visitors" && lines.length === 8 && lines.includes("home|left|500"), lines);

  const plans = await t.read(`(() => { const c = panes.get("plans").chart; return [c.view.flow.stages, c.marks.filter((m) => m.node.matches(".stop")).map((m) => getComputedStyle(m.node).fill), ${all("plans", ".front text")}.map((e) => e.textContent)]; })()`);
  t.check("a name on both sides is drawn twice, in one colour and by the name it was given",
    plans[0].join() === "2,2" && plans[1][0] === plans[1][2] && plans[1][1] === plans[1][3] && plans[1][0] !== plans[1][1] &&
      ["Free plan 62", "Free plan 54"].every((w) => plans[2].includes(w)), plans);

  // ── new numbers under a reader ──
  await t.point(2, 2);
  await t.read(`${$("journey", ".plot")}.focus()`);
  await t.press("Home");
  while (!(await said("journey")).startsWith("home to left")) await t.press("ArrowRight");
  const names = () => t.read(`panes.get("journey").chart.view.x.names.join()`);
  const before = await names();
  t.write("journey.csv", journey(600));
  await t.until(`${$("journey", ".plot")}.getAttribute("aria-label").includes("search to home, 600")`, "the new rows arrive");
  t.check("a refresh leaves the reader on the flow they were on, and every name in its place",
    (await t.read(TIP)) === "home to left visitors 500 of home 63% of left 71%" && (await names()) === before, { tip: await t.read(TIP), names: await names(), before });
  // A name nobody has seen, which comes before the others.
  const wear = () => t.read(`(() => { const c = panes.get("journey").chart; return Object.fromEntries(c.view.x.names.map((name, i) => [name, c.hues[i].solid])); })()`);
  const wore = await wear();
  t.write("journey.csv", journey(600).replace("\n", "\nads,home,700\n"));
  await t.until(`${$("journey", ".plot")}.getAttribute("aria-label").includes("ads to home, 700")`, "a new name arrives");
  const wears = await wear();
  t.check("nor does a name that is new take the reader's place, or the colour of another",
    (await t.read(TIP)) === "home to left visitors 500 of home 33% of left 71%" && Object.keys(wore).every((name) => wears[name] === wore[name]) &&
      new Set(Object.values(wears)).size === 7, { tip: await t.read(TIP), wore, wears });
  t.write("journey.csv", journey() + "left,search,5\n");
  await t.until(`${pane("journey")}.innerText.includes("goes in a circle")`, "a flow that comes back is refused in words");
  t.write("journey.csv", journey());
  await t.until(`${all("journey", ".ribbon")}.length === 7`, "and the chart is back when it is gone");
  t.check("a flow that comes back is refused in words, and the chart is back when it is gone", true);
  t.check("nothing went wrong on the way", !t.faults.length, t.faults);

  // ── on paper ──
  await t.open({ scheme: "dark" });
  await t.read(`matchMedia("print").addEventListener("change", (e) => { if (e.matches) window.paper = ${JSON.stringify(DRAWN)}.map((id) => {
    const c = panes.get(id).chart; return [id, c.marks.length, Math.abs(c.over.ownerSVGElement.viewBox.baseVal.width - c.plot.getBoundingClientRect().width) < 1]; }); })`);
  await t.print();
  const paper = await t.read("window.paper");
  t.check("each is drawn again to the width of the paper", paper && paper.every(([, marks, fits]) => marks && fits), paper);
}
