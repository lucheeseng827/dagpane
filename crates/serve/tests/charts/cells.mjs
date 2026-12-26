// Heatmaps and calendars: cells whose colour is the number.

const HOSTILE = "<img src=x onerror=window.hacked=1>";

const pane = (id, title, chart, layout = "") => `
[[pane]]
id = "${id}"
cell = "${chart.cell}"
title = "${title}"
chart = { ${chart.is} }
${layout}`;
const source = (name, more = "") => `
[[source]]
name = "${name}"
csv = "${name}.csv"
${more}`;

const app = `
[app]
title = "Cells"
${source("hours")}${source("days", "refresh_secs = 1\n")}${source("years")}${source("hosts")}${source("same")}
${pane("heat", "Orders by hour", { cell: "hours", is: 'kind = "heatmap", x = "hour", by = "weekday", y = "orders", order = ["Mon", "Tue", "Wed"], labels = true, color = ["aqua", "blue", "violet"]' })}
${pane("dated", "By day", { cell: "days", is: 'kind = "heatmap", x = "day", by = "of", y = "n", min = -100, prefix = "$"' })}
${pane("week", "Errors by day", { cell: "days", is: 'kind = "calendar", x = "day", y = "n"' })}
${pane("years", "Two years", { cell: "years", is: 'kind = "calendar", x = "day", y = "n", color = "blue"' })}
${pane("hosts", "Every host", { cell: "hosts", is: 'kind = "heatmap", x = "day", by = "host", y = "load"' })}
${pane("same", "All alike", { cell: "same", is: 'kind = "heatmap", x = "a", by = "b", y = "n", labels = true' }, "layout = { columns = 6 }")}
${pane("low", "In a low pane", { cell: "years", is: 'kind = "calendar", x = "day", y = "n"' }, "layout = { columns = 6, height = 200 }")}
`;

const DAY = 86400000;
const date = (first, i) => new Date(Date.parse(first) + i * DAY).toISOString().slice(0, 10);
const list = (many, of) => Array.from({ length: many }, (_, i) => of(i));

// Six weeks from a Wednesday, but for the second Sunday and the days after it.
const gone = [11, 12, 13];
const days = (times = 1) => "day,of,n\n" + list(42, (i) => i).filter((i) => !gone.includes(i))
  .map((i) => `${date("2026-07-15", i)},errors,${i * times}`).join("\n") + "\n";
// Orders are ten times the hour, and a hundred more each day. Two were never taken.
const NAMES = ["Mon", "Tue", "Wed", HOSTILE];
const files = {
  "app.toml": app,
  "hours.csv": "weekday,hour,orders\n" + NAMES.flatMap((name, d) => list(24, (h) =>
    (d === 2 && h === 5) || (d === 1 && h === 0) ? null : `${name},${h},${d * 100 + h * 10}`)).filter(Boolean).join("\n") + "\n",
  "days.csv": days(),
  "years.csv": "day,n\n" + list(700, (i) => `${date("2024-10-20", i)},${(i * 37) % 101}`).join("\n") + "\n",
  "hosts.csv": "day,host,load\n" + list(100, (i) => list(60, (h) => (i === 7 && h === 3 ? null : `${date("2026-01-01", i)},h${String(h).padStart(2, "0")},${(i * h) % 97}`)))
    .flat().filter(Boolean).join("\n") + "\n",
  "same.csv": "a,b,n\nx,p,0\ny,p,0\n",
};

const chart = (id) => `panes.get("${id}").chart`;
const box = (id, row, series = 0) => `(() => { const m = ${chart(id)}.marks.find((m) => m.row === ${row} && m.series === ${series});
  const { left, top, width, height } = m.node.getBoundingClientRect(); return { left, top, width, height, x: left + width / 2, y: top + height / 2 }; })()`;
const TIP = `(() => { const tip = document.getElementById("chart-tip"); return !tip || tip.hidden ? null
  : [...tip.children].map((e) => [...e.children].map((k) => k.textContent).filter(Boolean).join(" ") || e.textContent); })()`;
const said = (id) => `${chart(id)}.live.textContent`;
const view = (id) => `document.querySelector('.pane[data-id=${id}]').scrollIntoView({ block: "center" })`;

// What a colour comes to on the screen, whatever it was mixed from, and how much light that is.
const SEEN = `const seen = (() => { const x = document.createElement("canvas").getContext("2d", { willReadFrequently: true });
    return (colour) => { x.clearRect(0, 0, 1, 1); x.fillStyle = colour; x.fillRect(0, 0, 1, 1); return [...x.getImageData(0, 0, 1, 1).data]; }; })();
  const bright = (colour) => { const [r, g, b] = seen(colour).map((v) => { v /= 255; return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4; });
    return 0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05; };
  const contrast = (a, b) => { const [p, q] = [bright(a), bright(b)]; return Math.max(p, q) / Math.min(p, q); };`;

// What is wrong with the colours of a chart, in a list: a larger number is never nearer to the
// card, and a place with no number has a line round it and nothing in it.
const COLOURS = (id) => `(() => { ${SEEN}
  const wrong = [], c = ${chart(id)}, card = getComputedStyle(c.el).getPropertyValue("--panel"), out = [];
  for (const { node, row, series } of c.marks) {
    const v = c.view.series[series].y[row], style = getComputedStyle(node), what = row + ", " + series;
    if (v === null) {
      if (seen(style.fill)[3] !== 0 || style.stroke === "none") wrong.push(what + " is not empty");
    } else {
      if (seen(style.fill)[3] !== 255) wrong.push(what + " is not filled");
      out.push([v, contrast(style.fill, card)]);
    }
  }
  out.sort((a, b) => a[0] - b[0]).forEach(([v, far], i) => { if (i && far < out[i - 1][1] - 0.02) wrong.push(v + " is paler than " + out[i - 1][0]); });
  if (new Set(out.map(([, far]) => far.toFixed(2))).size < 5) wrong.push("fewer than five colours");
  return wrong;
})()`;

// What is wrong with the words of every card, in a list: over one another, or out of their card.
const CROWDED = `(() => {
  const wrong = [];
  for (const [id, { chart: c }] of panes) {
    if (!c) continue;
    const card = c.el.closest(".pane").getBoundingClientRect();
    const words = [...c.el.closest(".pane").querySelectorAll("svg text, .swap, h2, .legend li")].map((e) => {
      const lines = document.createRange(); lines.selectNodeContents(e);
      return [e.textContent, e.tagName === "text" ? e.getBoundingClientRect() : lines.getBoundingClientRect()]; }).filter(([, b]) => b.width);
    words.forEach(([text, a], i) => {
      if (a.left < card.left - 1 || a.right > card.right + 1 || a.bottom > card.bottom + 1) wrong.push(id + ": '" + text + "' leaves its card");
      for (const [other, b] of words.slice(i + 1)) {
        if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 4) wrong.push(id + ": '" + text + "' is over '" + other + "'");
      }
    });
    for (const { node } of c.marks) {
      const a = node.getBoundingClientRect();
      if (a.left < card.left || a.right > card.right || a.bottom > card.bottom) { wrong.push(id + ": a cell leaves its card"); break; }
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
      const drawn = await t.read(`[...panes].filter(([, p]) => p.chart && p.chart.marks.length).map(([id]) => id)`);
      t.check(`every chart is drawn, ${scheme}, ${width} wide`, drawn.length === 7 && !t.faults.length,
        { drawn, faults: t.faults, said: await t.read("[...document.querySelectorAll('.err')].map((e) => e.textContent)") });
      const crowded = await t.read(CROWDED);
      t.check(`and nothing is over anything else, ${scheme}, ${width} wide`, !crowded.length, crowded.slice(0, 8));
      const wrong = (await t.read(COLOURS("heat"))).concat(await t.read(COLOURS("week")), await t.read(COLOURS("years")));
      t.check(`more is never nearer to the card, and nothing is an outline, ${scheme}, ${width} wide`, !wrong.length, wrong.slice(0, 6));
    }
    await t.open({ scheme });
    const faint = await t.read(`(() => { ${SEEN}
      const c = ${chart("heat")}, texts = [...c.front.querySelectorAll("text")].concat([...c.plot.querySelectorAll(".marks text")]);
      const out = texts.map((e) => { const b = e.getBoundingClientRect(), x = b.left + b.width / 2, y = b.top + b.height / 2;
        const under = c.marks.find((m) => { const a = m.node.getBoundingClientRect(); return a.left <= b.left && a.right >= b.right && a.top <= y && a.bottom >= y; });
        const v = under && c.view.series[under.series].y[under.row];
        return [e.textContent, under && String(v), under ? contrast(getComputedStyle(e).fill, getComputedStyle(under.node).fill) : 0]; });
      return { many: out.length, wrong: out.filter(([is, should, plain]) => is !== should || plain < 4.5) }; })()`);
    t.check(`every number is on its own cell and can be read there, ${scheme}`, faint.many === 94 && !faint.wrong.length, faint);
  }

  await t.open();
  // ── the key ──
  const key = (id) => t.read(`[...${chart(id)}.key.children].map((e) => e.textContent)`);
  t.check("the key says which numbers its ends are, and what an empty place is",
    JSON.stringify([await key("heat"), await key("week")]) === JSON.stringify([["0", "", "", "", "530", "no value"], ["0", "", "", "", "41", "no value"]]),
    [await key("heat"), await key("week")]);
  t.check("`min` moves the end of it", (await key("dated")).join() === "-$100,,,,$41", await key("dated"));
  t.check("numbers that are all alike have one colour and one entry", (await key("same")).join() === "0", await key("same"));
  const swatches = await t.read(`(() => { const c = ${chart("heat")}, of = (e) => getComputedStyle(e).backgroundColor;
    const keyed = [...c.key.querySelectorAll("li:not(.blank) i")].map(of);
    const worn = new Set(c.marks.filter((m) => m.node.classList.contains("cell")).map((m) => getComputedStyle(m.node).fill));
    return [keyed.length, [...worn].every((w) => keyed.includes(w)), worn.size]; })()`);
  t.check("in the colours the cells have", swatches[0] === 5 && swatches[1] && swatches[2] === 5, swatches);

  // ── where things are ──
  const places = await t.read(`(() => { const c = ${chart("week")}, at = c.axis.at, first = c.marks[0].node.getBoundingClientRect();
    return c.marks.map((m) => { const b = m.node.getBoundingClientRect(), day = new Date(at[m.row] * 1000), weekday = (day.getUTCDay() + 6) % 7;
      // The first is a Wednesday, two from the top of its week.
      const weeks = Math.round((at[m.row] / 86400 - weekday - (at[0] / 86400 - 2)) / 7);
      return [Math.round((b.top - first.top) / b.height * 0.86) - (weekday - 2), Math.round((b.left - first.left) / b.width * 0.94) - weeks]; }); })()`);
  t.check("a day is under its week, Mondays at the top", places.length === 39 && places.every(([down, along]) => !down && !along), places);
  const hollow = await t.read(`(() => { const all = [...${chart("week")}.plot.querySelectorAll(".empty")]; return [all.length, all.filter((e) => e.classList.contains("mark")).length]; })()`);
  t.check("a day with no row is an outline, and is nothing to read", hollow.join() === "3,0", hollow);
  const words = (id) => t.read(`[...${chart(id)}.back.querySelectorAll("text")].map((e) => e.textContent)`);
  t.check("a strip of weeks is named by its year, its months and its days", (await words("week")).join() === "2026,Mon,Wed,Fri,Jul,Aug", await words("week"));
  const years = await words("years");
  t.check("years are under one another, a month under itself",
    years.filter((w) => /^20/.test(w)).join() === "2024,2025,2026" && await t.read(`(() => {
      const mays = [...${chart("years")}.back.querySelectorAll("text")].filter((e) => e.textContent === "May").map((e) => e.getBoundingClientRect());
      return mays.length === 2 && Math.abs(mays[0].left - mays[1].left) < 30 && mays[1].top > mays[0].bottom; })()`), years);
  const lines = await t.read(`${chart("years")}.back.querySelectorAll(".month").length`);
  t.check("with a line between any two months", lines === 2 + 11 + 8, lines);
  t.check("a heatmap's dates are written as dates, and its other names as they are",
    (await words("dated")).includes("Jul 15") && (await words("heat")).includes("23"), [await words("dated"), await words("heat")]);
  t.check("a name in the data is written as it is, and never as markup",
    (await words("heat")).some((w) => w.startsWith("<img")) && !(await t.read("window.hacked || document.querySelector('.chart img')")), await words("heat"));
  const many = await t.read(`(() => { const c = ${chart("hosts")}; return [c.hits.length, c.plot.querySelectorAll(".marks *").length]; })()`);
  t.check("six thousand cells are a path for each colour", many[0] === 6000 && many[1] === 5, many);
  const low = await t.read(`(() => { const p = document.querySelector('.pane[data-id=low]'); return [p.clientHeight, p.scrollHeight]; })()`);
  t.check("a calendar in a low pane stays in it", low[1] <= low[0], low);

  // ── reading ──
  // Going to a chart scrolls it into view, and a scroll puts the tooltip away.
  const focus = async (id) => { await t.read(`${chart(id)}.plot.focus()`); await t.settle(); };
  const point = async (id, row, series) => {
    await t.read(view(id));
    await t.settle();
    const { x, y } = await t.read(box(id, row, series));
    await t.point(x, y);
    return t.read(TIP);
  };
  t.check("pointing at a cell says which it is and its number", (await point("heat", 7, 1)).join() === "7,Tue 170", await t.read(TIP));
  t.check("and at an empty one that there is none", (await point("heat", 5, 2)).join() === "5,Wed —", await t.read(TIP));
  t.check("a day says which day of the week it is", (await point("week", 5)).join() === "Mon, Jul 20, 2026,n 5", await t.read(TIP));
  const blank = await t.read(`(() => { const b = ${chart("week")}.plot.querySelector(".empty").getBoundingClientRect(); return [b.left + b.width / 2, b.top + b.height / 2]; })()`);
  await t.point(...blank);
  t.check("a day with no row does not answer for the one beside it", (await t.read(TIP)) === null, await t.read(TIP));
  t.check("one of six thousand is found by where it is", await t.read(`(() => { const c = ${chart("hosts")}; ${view("hosts")};
    const h = c.hits.find((h) => h.row === 40 && h.series === 3), b = c.plot.getBoundingClientRect();
    point(c, { clientX: b.left + h.x + 1, clientY: b.top + h.y - 2, target: c.plot });
    const { row, series } = c.at; focusOn(c, null); return row === 40 && series === 3; })()`), await t.read(TIP));

  await focus("heat");
  await t.press("ArrowRight", "ArrowRight");
  t.check("the arrow keys say a column", (await t.read(said("heat"))) === `1, Mon 10, Tue 110, Wed 210, ${HOSTILE} 310`, await t.read(said("heat")));
  await t.press("ArrowDown");
  t.check("and then one cell of it", (await t.read(said("heat"))) === "1, Mon 10", await t.read(said("heat")));
  await t.press("Escape");
  await focus("hosts");
  await t.press("Home");
  await t.press("ArrowRight");
  const tall = await t.read(said("hosts"));
  t.check("a column of sixty says its highest and its lowest", /Highest and lowest of 60, h59 59, h00 0$/.test(tall), tall);
  await t.press("Escape");
  await focus("week");
  await t.press("End");
  t.check("End is the last day", (await t.read(said("week"))) === "Tue, Aug 25, 2026, n 41", await t.read(said("week")));

  // ── new numbers under a reader ──
  t.write("days.csv", days(3));
  await t.until(`${chart("week")}.view.series[0].y[38] === 123`, "the next numbers");
  t.check("a refresh keeps the day that is being read, with its new number",
    (await t.read(TIP)).join() === "Tue, Aug 25, 2026,n 123" && (await key("week"))[4] === "123", [await t.read(TIP), await key("week")]);

  const table = await t.read(`(() => { const c = ${chart("heat")}; c.swap.click();
    const rows = [...c.table.querySelectorAll("tr")].map((r) => [...r.children].map((e) => e.textContent)); c.swap.click(); return [rows.length, rows[1], rows[6]]; })()`);
  t.check("the table has every cell, an empty one too", JSON.stringify(table) === JSON.stringify([25, ["0", "0", "—", "200", "300"], ["5", "50", "150", "—", "350"]]), table);

  await t.open({ scheme: "dark" });
  await t.read(`(() => { window.paper = null; matchMedia("print").addEventListener("change", (e) => { if (!e.matches || paper) return;
    window.paper = [getComputedStyle(${chart("heat")}.el).getPropertyValue("--panel"), ${chart("years")}.marks.length]; }); })()`);
  await t.print();
  const paper = await t.read("paper");
  t.check("on paper they are drawn in the light colours", paper && /^#fff(fff)?$/.test(paper[0].trim()) && paper[1] === 700, paper);
  t.check("and nothing went wrong on the way", !t.faults.length, t.faults);
}
