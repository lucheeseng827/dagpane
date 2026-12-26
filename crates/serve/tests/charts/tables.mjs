// Tables: what a column can look like, and a viewer sorting, searching and paging one.
//
// The largest value is in a row the page is not sent, so a sort that only turned round what is on
// the screen would be seen to.

const ROWS = 60;
const orders = "id,customer,site,note,margin,score,when\n" + Array.from({ length: ROWS }, (_, i) => {
  const n = i + 1;
  const site = n === 1 ? "javascript:alert(1)" : n === 2 ? "" : `https://example.com/${n}`;
  return [n, n % 2 ? "Acme & Co" : "Birch", site, n % 3 ? "ok" : "late", n - 20, n, `2026-01-${String(n % 28 + 1).padStart(2, "0")}`].join();
}).join("\n") + "\n";

const app = (extra = "") => `
[app]
title = "Tables"
${extra}

[[source]]
name = "orders"
csv = "orders.csv"
refresh_secs = 1

[[source]]
name = "lines"
csv = "lines.csv"

[[input]]
name = "who"
select = { options = ["all", "Birch"], default = "all" }

[[cell]]
name = "some"
from = "orders"
[[cell.step]]
filter = { column = "customer", op = "eq", param = "who", skip_when = "all" }

[[cell]]
name = "each"
from = "lines"
[[cell.step]]
group_by = { by = ["name"], agg = [{ column = "n", agg = "list", as = "went" }] }

[[pane]]
id = "orders"
cell = "some"
title = "Orders"
[pane.table]
max_rows = 10
browse = true
[pane.table.columns]
id = { hide = true }
customer = { link = "https://crm.example/{customer}?id={id}" }
site = { link = true }
note = { color = { late = "bad" } }
margin = { bar = true, color = { "< -10" = "bad", "< 0" = "orange" } }
score = { bar = { max = 40 } }

[[pane]]
id = "each"
cell = "each"
title = "Each"
[pane.table.columns]
went = { trend = true }
`;
const LINES = "name,n\nup,1\nup,2\nup,\nup,4\nflat,3\nflat,3\none,7\n";

const pane = (id) => `document.querySelector("[data-id=${id}]")`;
const cells = (column) => `(() => { const p = ${pane("orders")};
  const at = [...p.querySelectorAll("th")].findIndex((h) => h.textContent.includes("${column}"));
  return [...p.querySelectorAll("tbody tr")].map((r) => r.cells[at].textContent); })()`;
const first = (n) => `${cells("score")}[0] === "${n}"`;
const header = (column) => `${pane("orders")}.querySelector('th button[data-column="${column}"]')`;
const said = `${pane("orders")}.querySelector(".pages span").textContent`;
const turn = (way) => `${pane("orders")}.querySelector('[aria-label="${way} page"]')`;
const type = (words) => `(() => { const f = ${pane("orders")}.querySelector(".find"); f.focus(); f.value = "${words}"; f.dispatchEvent(new Event("input")); })()`;

export default async function tables(t) {
  await t.serve({ "app.toml": app(), "orders.csv": orders, "lines.csv": LINES });
  await t.open({ width: 1280, height: 1500 });

  // ── what a column looks like ──
  const heads = await t.read(`[...${pane("orders")}.querySelectorAll("th")].map((h) => h.textContent)`);
  t.check("a hidden column is not drawn", heads.join() === "customer,site,note,margin,score,when", heads);
  const links = await t.read(`[...${pane("orders")}.querySelectorAll("tbody a")].slice(0, 3).map((a) => [a.getAttribute("href"), a.rel, a.target])`);
  t.check("a link is made from the row, and each part of it is written as one part",
    links[0].join() === "https://crm.example/Acme%20%26%20Co?id=1,noopener noreferrer,_blank", links[0]);
  const sites = await t.read(`[...${pane("orders")}.querySelectorAll("tbody tr")].slice(0, 3).map((r) => { const a = r.cells[1].querySelector("a"); return a && a.href; })`);
  t.check("a value is a link only where it is an address that is safe to follow",
    sites[0] === null && sites[1] === null && sites[2] === "https://example.com/3", sites);
  const fill = (row, cell) => t.read(`${pane("orders")}.querySelectorAll("tbody tr")[${row}].cells[${cell}].style.backgroundImage`);
  t.check("a word has the colour the app gave it, and another has none",
    (await fill(2, 2)).includes("gradient") && await fill(0, 2) === "", [await fill(2, 2), await fill(0, 2)]);
  const bars = [await fill(0, 3), await fill(9, 3)];
  t.check("a bar starts from zero, wherever that is", bars[0].includes("32.2%") && bars[0] !== bars[1], bars);
  const colours = { "< -10": "bad", "< 0": "orange", "5": "good", ">= 50": "blue", "> 90": "purple" };
  const picked = await t.read(`[-20, -10, -1, 0, 5, 50, 90, 91].map((v) => colourOf(${JSON.stringify(colours)}, v))`);
  t.check("a number takes the colour of the nearest number it is below or above",
    JSON.stringify(picked) === '["bad","orange","orange",null,"good","blue","blue","purple"]', picked);

  const lines = await t.read(`[...${pane("each")}.querySelectorAll("tbody tr")].map((r) => {
    const s = r.querySelector("svg"); return [r.cells[0].textContent, s.getAttribute("aria-label"), s.querySelector("path").getAttribute("d")]; })`);
  const went = Object.fromEntries(lines.map((l) => [l[0], l.slice(1)]));
  t.check("a trend says in words what it draws", went.up[0] === "1 to 4, lowest 1, highest 4" && went.one[0] === "7", went);
  t.check("a gap in it is a gap", went.up[1].split("M").length === 3, went.up[1]);
  t.check("one that is flat or a single number is drawn too", !/NaN/.test(JSON.stringify(went)), went);
  t.check("text that is not numbers is shown as it is", await t.read(`trendOf("n/a") === null && trendOf("[1, 2, null]") !== null`), "it is not");

  // ── sorting ──
  t.check("it says which rows these are", await t.read(said) === "1–10 of 60 rows", await t.read(said));
  await t.read(`${header("score")}.focus()`);
  await t.press("Enter");
  await t.until(first(60), "sorted, largest first, from every row there is");
  t.check("a reader that cannot see it is told", await t.read(`${header("score")}.parentNode.getAttribute("aria-sort")`) === "descending", "it is not");
  t.check("the header keeps the keyboard", await t.read(`document.activeElement === ${header("score")}`), "it does not");
  t.check("no cell ran for it", (await t.read(`document.getElementById("stats").textContent`)).includes("ran 0"), await t.read(`document.getElementById("stats").textContent`));
  await t.press("Enter");
  await t.until(first(1), "smallest first");
  await t.press("Enter");
  await t.until(`!${header("score")}.parentNode.hasAttribute("aria-sort")`, "and as it came, though that is the same rows");
  await t.read(`${header("score")}.click()`);
  await t.until(first(60), "sorted again");

  // ── paging ──
  await t.read(`${turn("Next")}.click()`);
  await t.until(first(50), "the next page of the same order");
  t.check("the first page is a page back", await t.read(`${turn("Previous")}.getAttribute("aria-disabled")`) === "false", "it is not");
  const file = await t.read(`csvName(panes.get("orders"), 10, 60, 10)`);
  t.check("a file of a later page is named for its rows", file.endsWith("-rows-11-to-20-of-60.csv") || file.endsWith("-11-to-20-of-60.csv"), file);
  const kept = await t.read(`JSON.stringify(rowsOf(panes.get("orders").view, panes.get("orders").spec).rows[0])`);
  t.check("a hidden column is not in the file either", !kept.includes('"id"'), kept);

  // ── searching ──
  await t.read(type("birch LATE"));
  await t.until(`${said}.includes("found")`, "a search");
  t.check("every word is looked for in every row", await t.read(said) === "1–10 of 10 found in 60 rows", await t.read(said));
  t.check("the order is kept", (await t.read(cells("score"))).join() === "60,54,48,42,36,30,24,18,12,6", await t.read(cells("score")));
  t.check("the box keeps the keyboard and the words", await t.read(`document.activeElement.className === "find" && document.activeElement.value === "birch LATE"`), "it does not");
  await t.read(type("nobody"));
  await t.until(`${said} === "nothing found in 60 rows"`, "nothing found");
  await t.read(type(""));
  await t.until(`${said} === "1–10 of 60 rows"`, "every row again");

  // ── what moves under it ──
  await t.read(`${turn("Next")}.click()`);
  await t.until(first(50), "the second page");
  t.write("orders.csv", orders + "61,New,,ok,1,61,2026-02-01\n");
  await t.until(first(51), "a refresh keeps the order and the page");
  await t.read(`(() => { const s = document.querySelector("#controls select"); s.value = "Birch"; s.dispatchEvent(new Event("change")); })()`);
  await t.until(first(60), "a filter goes back to the first page and keeps the order");
  t.check("of the rows it leaves", await t.read(said) === "1–10 of 30 rows", await t.read(said));

  // ── a connection that goes ──
  await t.read(`${turn("Next")}.click()`);
  await t.until(first(40), "the second page of those");
  // What the old session painted is marked, so that it is not taken for the new one's.
  const old = `${pane("orders")}.querySelector("tbody [data-old]")`;
  await t.read(`${pane("orders")}.querySelectorAll("tbody tr").forEach((r) => { r.dataset.old = ""; })`);
  await t.stop();
  await t.start();
  await t.until(`!${old} && ${first(40)} && ${said} === "11–20 of 30 rows"`, "a new session is told what the viewer was looking at", 20000);

  // ── too narrow, and an app that offers none ──
  await t.call("Emulation.setDeviceMetricsOverride", { width: 360, height: 800, deviceScaleFactor: 1, mobile: false });
  await t.settle();
  t.check("a narrow page scrolls the table and not itself", await t.read("document.documentElement.scrollWidth <= innerWidth"),
    await t.read("document.documentElement.scrollWidth"));
  await t.serve({ "app.toml": app().replace("browse = true", ""), "orders.csv": orders, "lines.csv": LINES });
  await t.open({ width: 1280, height: 1500 });
  t.check("a table that offers none has no button and no search", await t.read(`!${pane("orders")}.querySelector("th button, .find, .pages")`), "it has");
  t.check("and says how many it shows", (await t.read(`${pane("orders")}.querySelector(".truncated").textContent`)) === "showing 10 of 60 rows",
    await t.read(`${pane("orders")}.querySelector(".truncated").textContent`));
  t.check("nothing went wrong on the page", t.faults.length === 0, t.faults);
}
