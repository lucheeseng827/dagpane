// The controls that hold a list, clicking a mark to filter, and a pane's rows as a file.
//
// The total beside them is worked out by the server, so a check that reads it has been all the way
// there and back.

const REGIONS = ["north", "south", "east", "west", "centre", "coast", "islands", "hills", "valley"];
const rowsOf = (regions) => "region,day,amount\n" +
  regions.map((r, i) => `${r},2026-${String(i % 3 + 1).padStart(2, "0")}-15,${2 ** i}`).join("\n") + "\n";

const app = (extra = "") => `
[app]
title = "Controls"
${extra}

[[source]]
name = "sales"
csv = "sales.csv"
refresh_secs = 1

[[source]]
name = "odd"
csv = "odd.csv"

[[input]]
name = "regions"
label = "Regions"
multi_select = { options_from = { source = "sales", column = "region" } }

[[input]]
name = "days"
label = "Days"
date_range = {}

[[input]]
name = "one"
label = "One region"
select = { options = ["all", "north", "south"], default = "all" }

[[cell]]
name = "picked"
from = "sales"
[[cell.step]]
filter = { column = "region", op = "in", param = "regions", skip_when = [] }
[[cell.step]]
filter = { column = "day", op = "between", param = "days" }
[[cell.step]]
filter = { column = "region", op = "eq", param = "one", skip_when = "all" }

[[cell]]
name = "total"
from = "picked"
[[cell.step]]
group_by = { agg = [{ column = "amount", agg = "sum", as = "t" }] }
[[cell.step]]
scalar = { column = "t" }

[[cell]]
name = "by_month"
from = "sales"
[[cell.step]]
group_by = { by = ["day"], agg = [{ column = "amount", agg = "sum", as = "amount" }] }
[[cell.step]]
sort = { column = "day" }

[[pane]]
cell = "total"
metric = { label = "Total", change = false }

[[pane]]
id = "columns"
cell = "sales"
title = "By region"
on_click = "regions"
chart = { kind = "column", x = "region", y = "amount" }

[[pane]]
id = "pie"
cell = "sales"
title = "A few, and the rest"
on_click = "regions"
chart = { kind = "donut", x = "region", y = "amount", top = 4 }

[[pane]]
id = "bars"
cell = "sales"
title = "One of them"
on_click = "one"
bar = { label_column = "region", value_column = "amount" }

[[pane]]
id = "days"
cell = "by_month"
title = "By day"
on_click = "days"
chart = { kind = "line", x = "day", y = "amount" }

[[pane]]
id = "odd"
cell = "odd"
title = "Odd: rows / names"
table = { max_rows = 3 }
`;

// Times of day, which are choices as the data writes them, and names that are long, or blank.
const LONG = Array.from({ length: 45 }, (_, i) => `${i} `.padEnd(100, "x"));
const TIMES = `
[app]
title = "Times"

[[source]]
name = "log"
csv = "log.csv"

[[source]]
name = "names"
csv = "names.csv"

[[input]]
name = "when"
label = "When"
multi_select = { options_from = { source = "log", column = "at" } }

[[input]]
name = "who"
label = "Who"
multi_select = { options = ["", "West"], default = ["", "West"] }

[[input]]
name = "long"
label = "Long"
multi_select = { options_from = { source = "names", column = "name" } }

[[cell]]
name = "some"
from = "log"
[[cell.step]]
filter = { column = "at", op = "in", param = "when", skip_when = [] }

[[cell]]
name = "rows"
from = "some"
[[cell.step]]
group_by = { agg = [{ column = "n", agg = "sum", as = "n" }] }
[[cell.step]]
scalar = { column = "n" }

[[pane]]
id = "total"
cell = "rows"
metric = { label = "Total", change = false }

[[pane]]
id = "times"
cell = "log"
title = "By time"
on_click = "when"
chart = { kind = "column", x = "at", y = "n" }

[[view]]
name = "Morning"
set = { when = ["2026-01-01 09:30:00"] }
`;
const LOG = "at,n\n2026-01-01 09:30:00,1\n2026-01-01 15:00:00,2\n2026-01-02 09:30:00,4\n";

const ODD = 'name,n\n"=1+1",1\n"a ""b"", c",2\n-5,3\nlast,4\n';

const TOTAL = `document.querySelector("[data-id=total] .metric-value").textContent.replace(/,/g, "")`;
const total = (n) => `${TOTAL} === "${n}"`;
const control = (i) => `document.getElementById("controls").children[${i}]`;
const held = (name) => `JSON.stringify(current(shownControls.find((w) => w.cell === "${name}")).v.map((v) => v.v))`;

export default async function controls(t) {
  await t.serve({ "app.toml": app(), "sales.csv": rowsOf(REGIONS), "odd.csv": ODD });
  await t.open({ width: 1280, height: 1500 });
  const sum = (regions) => regions.reduce((s, r) => s + 2 ** REGIONS.indexOf(r), 0);
  const box = (i) => `${control(0)}.querySelectorAll("input[type=checkbox]")[${i}]`;
  t.check("the page opens on every row", await t.read(total(511)), await t.read(TOTAL));

  // ── several at once ──
  const options = await t.read(`[...${control(0)}.querySelectorAll(".choices span")].map((s) => s.textContent)`);
  t.check("the choices are the ones in the data, in order", options.join() === [...REGIONS].sort().join(), options);
  await t.read(`(${box(options.indexOf("north"))}.click(), ${box(options.indexOf("east"))}.click())`);
  await t.until(total(sum(["north", "east"])), "two regions picked");
  t.check("two are picked, and the control says so",
    await t.read(`${control(0)}.querySelector(".readout").textContent`) === "2 of 9",
    await t.read(`${control(0)}.querySelector(".readout").textContent`));
  await t.read(`(() => { const find = ${control(0)}.querySelector("[type=search]"); find.value = "LL"; find.dispatchEvent(new Event("input")); })()`);
  const found = await t.read(`[...${control(0)}.querySelectorAll(".choices label")].filter((l) => l.offsetHeight).map((l) => l.textContent)`);
  t.check("typing finds a choice", found.join() === "hills,valley", found);
  const named = await t.read(`(() => { const g = ${control(0)}; return [g.getAttribute("role"),
    document.getElementById(g.getAttribute("aria-labelledby")).textContent]; })()`);
  t.check("the control has a name as one", named[0] === "group" && named[1].startsWith("Regions"), named);

  // ── kept, and in a link ──
  await t.call("Page.reload", {});
  await t.until("typeof painted === 'boolean' && painted", "drawn again");
  t.check("what was picked is there after a reload", await t.read(total(sum(["north", "east"]))), await t.read(TOTAL));

  // ── the data moves ──
  t.write("sales.csv", rowsOf([...REGIONS, "added"]));
  await t.until(`${control(0)}.textContent.includes("added")`, "a new choice after a refresh");
  t.check("a choice that is new in the data is offered, and what was picked still is",
    await t.read(held("regions")) === '["east","north"]', await t.read(held("regions")));
  await t.read(`${box(0)}.focus()`);
  t.write("sales.csv", rowsOf(REGIONS));
  await t.sleep(2500);
  t.check("choices do not move while the control is being used", await t.read(`${control(0)}.textContent.includes("added")`), "gone");
  await t.read("document.activeElement.blur()");
  await t.until(`!${control(0)}.textContent.includes("added")`, "the choices moved once it was left");

  // ── a range of days ──
  await t.read(`(() => { const w = shownControls[0]; set(w.cell, w.default); rebuildControl(w.cell); })()`);
  await t.until(total(511), "nothing picked");
  const day = (i, value) => `(() => { const d = ${control(1)}.querySelectorAll("[type=date]")[${i}]; d.value = "${value}"; d.dispatchEvent(new Event("change")); })()`;
  await t.read(day(0, "2026-02-01"));
  const from = REGIONS.filter((_, i) => i % 3 >= 1);
  await t.until(total(sum(from)), "from a day on");
  await t.read(day(1, "2026-02-15"));
  await t.until(total(sum(REGIONS.filter((_, i) => i % 3 === 1))), "to a day, with that day in it");
  await t.read(day(1, "2026-01-02"));
  t.check("a range that is backwards is said and not sent",
    (await t.read(`${control(1)}.querySelector(".note").textContent`)).includes("after the last")
      && await t.read(held("days")) === '["2026-02-01","2026-02-15"]', await t.read(held("days")));
  await t.read(`(() => { const s = ${control(1)}.querySelector("select"); s.value = "0"; s.dispatchEvent(new Event("change")); })()`);
  await t.until(total(511), "any time again");
  const spans = await t.read("JSON.stringify(spans(new Date(2028, 2, 1)))");
  t.check("last month is a whole month, in a leap year too",
    spans.includes('["Last month","2028-02-01","2028-02-29"]') && spans.includes('["Last 7 days","2028-02-24","2028-03-01"]'), spans);

  // ── clicking ──
  const plot = (id) => `panes.get("${id}").chart`;
  const at = async (id, row) => t.read(`(() => { const c = ${plot(id)}; c.plot.scrollIntoView({ block: "center" });
    const h = c.hits.find((h) => h.row === ${row}), b = c.plot.getBoundingClientRect(); return [b.left + h.x, b.top + h.y]; })()`);
  const names = await t.read(`${plot("columns")}.view.x.names`);
  const tap = async (id, row, down = 0) => { const [x, y] = await at(id, row); await t.settle(); await t.click(x, y + down); };
  await tap("columns", names.indexOf("valley"), 4);
  await t.until(total(sum(["valley"])), "a click on a column filters");
  t.check("the control shows what was clicked", await t.read(`${box(options.indexOf("valley"))}.checked`), "not checked");
  const dim = await t.read(`${plot("columns")}.marks.filter((m) => !m.node.classList.contains("dim")).map((m) => m.row)`);
  t.check("the others are faded", new Set(dim).size === 1 && dim[0] === names.indexOf("valley"), dim);
  t.check("it says so to a reader that cannot see it",
    (await t.read(`${plot("columns")}.live.textContent`)).includes("Regions: valley"), await t.read(`${plot("columns")}.live.textContent`));
  await tap("columns", names.indexOf("hills"), 4);
  await t.until(total(sum(["valley", "hills"])), "a second click adds to it");
  await tap("columns", names.indexOf("hills"), 4);
  await tap("columns", names.indexOf("valley"), 4);
  await t.until(total(511), "clicking them again takes them off");

  await t.read(`(${plot("columns")}.plot.focus(), true)`);
  await t.press("Home", "Enter");
  await t.until(total(sum([names[0]])), "Enter filters by the one being read");
  await t.press("Space");
  await t.until(total(511), "and Space takes it off again");

  const last = await t.read(`${plot("pie")}.view.x.names.length - 1`);
  t.check("the donut has a slice for the rest", (await t.read(`${plot("pie")}.view.x.names`))[last].startsWith("Other ("), last);
  await tap("pie", last);
  await t.settle();
  t.check("a click on the rest filters by nothing", await t.read(held("regions")) === "[]", await t.read(held("regions")));

  const row = (i) => `document.querySelectorAll("[data-id=bars] .bar-row")[${i}]`;
  await t.read(`${row(1)}.click()`);
  await t.until(total(2), "a click on a bar sets a select");
  t.check("the select shows it", await t.read(`${control(2)}.querySelector("select").value`) === "south", "it does not");
  t.check("the bar says it is pressed", await t.read(`${row(1)}.getAttribute("aria-pressed")`) === "true", "it does not");
  await t.read(`${row(2)}.click()`);
  await t.settle();
  t.check("a bar that is not a choice sets nothing", await t.read(`${control(2)}.querySelector("select").value`) === "south", "it did");
  await t.read(`${row(1)}.focus()`);
  await t.press("Space");
  await t.until(total(511), "the same bar puts it back");

  await tap("days", 0);
  await t.until(`${held("days")} === '["2026-01-15","2026-01-15"]'`, "a click on a day sets the range to that day");
  await tap("days", 0);
  await t.until(total(511), "and clicking it again to any time");

  // ── the rows as a file ──
  const file = (id) => t.read(`(async () => {
    const made = [], url = URL.createObjectURL, click = HTMLAnchorElement.prototype.click;
    URL.createObjectURL = (blob) => { made.push(blob); return url.call(URL, blob); };
    HTMLAnchorElement.prototype.click = function () { made.push(this.download); };
    try { panes.get("${id}").csv.click(); } finally { URL.createObjectURL = url; HTMLAnchorElement.prototype.click = click; }
    return [made[1], await made[0].text()]; })()`);
  const [name, text] = await file("odd");
  t.check("a table that is cut short says so in the name of its file", name === "odd-rows-names-first-3-of-4.csv", name);
  t.check("a formula is written as text, a quote is doubled and a number is left alone",
    text === "name,n\r\n'=1+1,1\r\n\"a \"\"b\"\", c\",2\r\n-5,3\r\n", text);
  const [, chart] = await file("days");
  t.check("a chart's file has its dates as dates", chart.startsWith("day,amount\r\n2026-01-15,"), chart.slice(0, 60));
  t.check("a number on its own has no file", await t.read(`panes.get("total").csv.hidden`), "it has");

  // ── times, blanks and long names ──
  await t.serve({ "app.toml": TIMES, "log.csv": LOG, "names.csv": "name\n" + LONG.join("\n") + "\n" });
  await t.open({ width: 1280, height: 1500 });
  await tap("times", 1, 4);
  await t.until(total(2), "a click on a time of day filters by that time");
  t.check("the choice is the time as the data writes it", await t.read(held("when")) === '["2026-01-01 15:00:00"]', await t.read(held("when")));
  await tap("times", 1, 4);
  await t.until(total(7), "and clicking it again takes it off");
  const words = `clicked({ on_click: "when" }, { name: "2026-01-01", from: "2026-01-01", to: "2026-01-01", at: 1 })`;
  t.check("a time that is not a choice is said and not set",
    (await t.read(words)).includes("is not a choice") && await t.read(held("when")) === "[]", await t.read(held("when")));
  await t.read("(applyView(authorViews[0]), true)");
  await t.until(total(1), "a view of the author's sets a control that holds a list");
  t.check("one's own keeps a list too",
    await t.read(`JSON.stringify(cleanView({ name: "mine", set: currentSet() }).set) === JSON.stringify(currentSet()) && "when" in currentSet()`), "it was lost");
  await t.read(`set("who", texts(["West", ""]))`);
  t.check("a blank is one of a set, in whatever order", !(await t.read(`"who" in currentSet()`)), "it differs");
  await t.read(`(() => { for (const b of ${control(2)}.querySelectorAll("[type=checkbox]")) b.click(); })()`);
  const kept = await t.read(`textsOf(saved.long).length`);
  t.check("names too long for a link are refused before they lose the rest",
    kept > 20 && kept < LONG.length && await t.read("fitsResume(saved)") &&
      (await t.read(`${control(2)}.querySelector(".note").textContent`)).includes("No room"), kept);
  await t.call("Page.reload", {});
  await t.until("typeof painted === 'boolean' && painted", "drawn again with a full address");
  t.check("and all of it is there after a reload", await t.read("textsOf(saved.long).length") === kept && await t.read(total(1)), await t.read(TOTAL));

  await t.serve({ "app.toml": app("download = false") });
  await t.open();
  t.check("an app can offer no files", await t.read(`[...panes.values()].every((p) => p.csv.hidden)`), "it offers some");
  t.check("nothing went wrong on the page", t.faults.length === 0, t.faults);
}
