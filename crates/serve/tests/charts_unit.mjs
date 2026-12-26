// The arithmetic under the page's charts, in bare Node with no browser and no npm.
//
//   node --test crates/serve/tests/charts_unit.mjs
//
// What is drawn is `charts.mjs`'s to look at. This is what can be wrong with a chart that looks
// right: a tick that is not round, a number written another way than the metric beside it, a
// curve through a peak nobody measured, and two series in one colour.

import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const read = (path) => readFileSync(new URL(path, import.meta.url), "utf8");
const client = read("../src/client.html");

// The page is one script in several files, so the parts under test are run together as they are
// in it, with what they borrow from the rest of the page beside them.
function lifted(name) {
  const from = client.indexOf("\nfunction " + name + "(");
  assert.notEqual(from, -1, name + " is still in the page");
  return client.slice(from, client.indexOf("\n}\n", from) + 3);
}

const charts = ["frame", "plot", "spread", "arcs", "cells", "shapes", "motion"]
  .map((file) => read(`../src/charts/${file}.js`)).join("\n");
// Everything the charts declare at the top, by name.
const declared = [...charts.matchAll(/^(?:function|const) (\w+)/gm)].map(([, name]) => name);
const page = vm.runInNewContext(
  `"use strict";
   const HEX = ${/^const HEX = (.+);$/m.exec(client)[1]};
   const themeNow = () => ({});
   const panes = new Map();
   // Every letter seven pixels wide.
   const document = { body: null, createElement: () => ({ getContext: () => ({ measureText: (s) => ({ width: 7 * [...s].length }) }) }) };
   const getComputedStyle = () => ({ fontFamily: "" });
   ${lifted("grouped")}
   ${charts}
   ({ ${declared.join(", ")} })`,
  { Intl });
const { ticks, timeTicks, tickText, say, fixed, trace, runsOf, block, clip, looks, slots, pinColours, shape, wordsAlong, momentOf, covered, SLOTS } = page;
const { slopesOf, edgesOf, spansOf, wordsOfPile } = page;
const { shareOf, radii, ring, roomAround, sharesOf, wide } = page;
const { ramp, calendarIn, weekOf, monthOf, monthAt, cell, datesOf, windowOf, choose, rowNear, DAY } = page;
const { squares, tilesOf, flowPlaces, flowItems, ribbon } = page;

// A list from the page belongs to the page's own realm, and is compared by what is in it.
const plain = (v) => JSON.parse(JSON.stringify(v));

// The same numbers every time: a failure that cannot be had again is no use to anybody.
let seed = 20260801;
const random = () => (seed = (seed * 16807) % 2147483647) / 2147483647;

test("no two functions of the page have one name", () => {
  // It is one script, so the later of two would take the place of the first, and nothing would say so.
  const all = [...(client + charts).matchAll(/^(?:async )?(?:function|const|let) (\w+)/gm)].map(([, name]) => name);
  assert.ok(all.length > 200, "they were found");
  assert.deepEqual(all.filter((name, i) => all.indexOf(name) !== i), []);
});

test("a number reads as the server writes it", () => {
  const cases = JSON.parse(read("../../app/tests/number_words.json"));
  assert.ok(cases.length > 20, "the list was read");
  for (const { value, options, text } of cases) {
    assert.equal(say(value, options), text, JSON.stringify({ value, options }));
  }
});

test("a tie is rounded to the even digit, as the server rounds it", () => {
  const cases = [[0.125, 2, "0.12"], [0.375, 2, "0.38"], [2.5, 0, "2"], [3.5, 0, "4"], [12.25, 1, "12.2"],
                 [0.5, 0, "0"], [1.005, 2, "1.00"], [2.675, 2, "2.67"], [1e12 + 0.125, 2, "1000000000000.12"],
                 [1e12 + 0.375, 2, "1000000000000.38"], [-1e12 - 0.125, 2, "-1000000000000.12"], [2 ** 50 + 0.5, 0, "1125899906842624"], [1e21, 0, (1e21).toFixed(0)]];
  for (const [n, places, text] of cases) assert.equal(fixed(n, places), text, n + " to " + places);
});

test("a part is never none of the whole, nor all of it, because of rounding", () => {
  const cases = [[42, 100, "42%"], [1, 3, "33%"], [0, 810, "0%"], [1, 810, "<1%"], [8, 810, "1%"], [809, 810, ">99%"], [810, 810, "100%"],
                 [55, 40, "138%"], [1003, 1000, "100%"], [3, 0, "—"], [0, 0, "—"], [null, 5, "—"], [5, null, "—"], [5, undefined, "—"]];
  for (const [part, whole, text] of cases) assert.equal(shareOf(part, whole), text, part + " of " + whole);
  // Settled among all the parts, it is the one it was given.
  assert.deepEqual([shareOf(1, 3, 34), shareOf(1, 400, 0), shareOf(399, 400, 100)], ["34%", "<1%", ">99%"]);
});

test("ticks are round, go past the data at both ends, and are about as many as were asked for", () => {
  for (let i = 0; i < 4000; i++) {
    const size = Math.pow(10, Math.floor(random() * 17) - 4);
    const a = (random() - 0.4) * size, b = i % 10 ? (random() - 0.4) * size : a;
    const [lo, hi] = [Math.min(a, b), Math.max(a, b)], want = 2 + Math.floor(random() * 10);
    const t = ticks(lo, hi, want), said = JSON.stringify({ lo, hi, want, t });
    assert.ok(t.lo <= lo && t.hi >= hi, "the data is inside: " + said);
    assert.ok(t.hi > t.lo, "an axis has a length: " + said);
    assert.ok(t.at.length >= 2 && t.at.length <= want * 1.5 + 3, "not a crowd: " + said);
    const first = Number(t.step.toExponential(6).split("e")[0]);
    assert.ok([1, 2, 5].includes(first), "a step of 1, 2 or 5: " + said);
    // 0.3, and not 0.30000000000000004.
    for (const v of t.at) assert.ok(String(Math.abs(v)).replace(/e.*|\D/g, "").replace(/^0+|0+$/g, "").length <= 14, said);
  }
});

test("numbers too close, too large or too many for an axis still end in one", () => {
  const cases = [[1e15, 1e15 + 0.25], [1e300, 1e300 * (1 + 1e-15)], [-1e-300, 1e-300], [5e-324, 1], [-1e15, 1e15], [0, 0]];
  for (const [lo, hi] of cases) {
    const t = ticks(lo, hi, 5);
    assert.ok(t.at.length >= 2 && t.at.length < 20 && t.lo <= lo && t.hi >= hi, JSON.stringify({ lo, hi, t }));
    for (const v of t.at) assert.ok(tickText(v, t, {}).length < 24, tickText(v, t, {}));
  }
  assert.deepEqual(plain(timeTicks(9e12, 9.1e12, 5)), [], "a year no calendar has");
});

test("two ticks of one axis never read the same", () => {
  for (let i = 0; i < 4000; i++) {
    const size = Math.pow(10, Math.floor(random() * 17) - 4), from = random() * size;
    const t = ticks(from, from + size * random() * (i % 3 ? 1 : 0.01) + size * 1e-4, 5);
    const words = t.at.map((v) => tickText(v, t, { prefix: "$" }));
    assert.equal(new Set(words).size, words.length, words.join(" "));
  }
});

test("a date axis is ticked on midnights and on firsts of months", () => {
  const day = (text) => Date.parse(text) / 1000;
  const at = (lo, hi, want) => plain(timeTicks(day(lo), day(hi), want)).map(([t]) => new Date(t * 1000).toISOString().slice(0, 16));
  assert.deepEqual(at("2026-08-01", "2026-08-29", 5), ["2026-08-01T00:00", "2026-08-08T00:00", "2026-08-15T00:00",
                                                       "2026-08-22T00:00", "2026-08-29T00:00"]);
  assert.deepEqual(at("2025-11-10", "2026-02-20", 4), ["2025-12-01T00:00", "2026-01-01T00:00", "2026-02-01T00:00"]);
  assert.deepEqual(at("2026-08-01T21:10Z", "2026-08-02T04:00Z", 3), ["2026-08-02T00:00", "2026-08-02T03:00"]);
  // Weekly rows are named on the weekday they fall on, whichever it is.
  assert.deepEqual(at("2026-08-05", "2026-08-26", 4), ["2026-08-05T00:00", "2026-08-12T00:00", "2026-08-19T00:00", "2026-08-26T00:00"]);
  for (let i = 0; i < 1000; i++) {
    const lo = day("1990-01-01") + random() * 1e9, hi = lo + Math.pow(10, 1 + random() * 9), want = 2 + random() * 10;
    const t = plain(timeTicks(lo, hi, want)).map(([s]) => s);
    assert.ok(t.every((s) => s >= lo && s <= hi), "none falls outside");
    assert.ok(t.every((s, k) => k === 0 || s > t[k - 1]), "they go forward");
    assert.ok(t.length <= want * 1.3 + 2, t.length + " for " + want);
  }
});

test("a short stretch of time in a narrow chart has more than one moment named", () => {
  const at = Array.from({ length: 180 }, (_, i) => Date.UTC(2026, 7, 1, 22, 10 + i) / 1000);
  const place = (n) => 40 + (250 * (n - at[0])) / (at[179] - at[0]);
  const c = { axis: { type: "seconds", at }, first: 0, last: 179, w: 300 };
  const p = { band: 1.4, box: { l: 40, r: 290 }, x: (row) => place(at[row]), place, lo: at[0], hi: at[179] };
  const words = plain(wordsAlong(c, p, false));
  assert.ok(words.length >= 2 && words.some(([, text]) => text === "Aug 2"), JSON.stringify(words));
});

test("a mark's date is the server's, wherever it is read", () => {
  const zone = process.env.TZ;
  process.env.TZ = "America/New_York";
  try {
    const ten = Date.UTC(2026, 7, 12, 10) / 1000;
    for (const said of ["2026-08-12T10:00", "2026-08-12 10:00", "2026-08-12T10:00:00Z", "2026-08-12t10:00z",
                        "2026-08-12 12:00+02:00", " 2026-08-12T10:00:00.000 ",
                        "2026-08-12 10:00:00+00", "2026-08-12 05:00:00-05", "2026-08-12T15:30+0530"]) {
      assert.equal(momentOf(said), ten, said);
    }
    assert.equal(momentOf("2026-08-12"), Date.UTC(2026, 7, 12) / 1000);
    assert.equal(momentOf("2026-08"), Date.UTC(2026, 7, 1) / 1000);
    for (const said of ["north", "north west", "2026-08-12T", "2026-08-12T10:00+2"]) assert.ok(Number.isNaN(momentOf(said)), said);
  } finally {
    if (zone === undefined) delete process.env.TZ;
    else process.env.TZ = zone;
  }
});

test("the first of several dates says its year when the others will be in another", () => {
  const named = (type, days, solid) => {
    const at = days.map((d) => Date.parse(d) / 1000), place = (n) => 40 + (900 * (n - at[0])) / (at[at.length - 1] - at[0]);
    const c = { axis: { type, at }, first: 0, last: at.length - 1, w: 1000 };
    const p = { band: 90, box: { l: 40, r: 940 }, x: (row) => place(at[row]), place, lo: at[0], hi: at[at.length - 1] };
    return plain(wordsAlong(c, p, solid)).map(([, text]) => text);
  };
  assert.deepEqual(named("days", ["2025-12-30", "2025-12-31", "2026-01-01", "2026-01-02"], true),
    ["Dec 30, 2025", "Dec 31", "Jan 1, 2026", "Jan 2"]);
  assert.deepEqual(named("days", ["2026-08-01", "2026-08-02"], true), ["Aug 1", "Aug 2"]);
  // Named by round dates, because there are more rows than words.
  const winter = Array.from({ length: 40 }, (_, i) => new Date(Date.UTC(2025, 11, 10 + i)).toISOString());
  const words = named("days", winter, false);
  assert.equal(words[0], "Dec 10, 2025");
  assert.deepEqual(words.filter((w) => w.includes("20")), ["Dec 10, 2025", words.find((w) => w.includes("2026"))]);
});

test("words are over a bar when they are, and not when they are under its foot", () => {
  const c = { hits: [{ x: 100, y: 40 }] };                       // a column from zero at 200 up to 40
  const p = { thick: 60, zero: 200, lying: false, at: (u, v) => [u, v] };
  assert.equal(covered(c, p, "Even 0", 100, 215, "end"), 0, "under it");
  assert.equal(covered(c, p, "Even 0", 100, 194, "end"), 1, "on it");
  assert.equal(covered(c, p, "Even 0", 180, 194, "start"), 0, "beside it");
  const lying = { ...p, zero: 20, lying: true, at: (u, v) => [v, u] };
  assert.equal(covered({ hits: [{ x: 160, y: 100 }] }, lying, "Even 0", 166, 104, "start"), 0, "after the end of a bar");
  assert.equal(covered({ hits: [{ x: 160, y: 100 }] }, lying, "Even 0", 150, 125, "start"), 1, "over its lower edge");
});

// The places a path goes through, a hundred of them on each curved stretch, as [x, y, k]: k is
// which point of the line it is on its way to.
function walked(d) {
  const out = [];
  let at = null, k = 0;
  for (const [, letter, rest] of d.matchAll(/([MLHVC])([^MLHVC]*)/g)) {
    const n = rest.trim().split(/[ ,]+/).map(Number);
    if (letter === "M" || letter === "L") at = [n[0], n[1]];
    else if (letter === "H") at = [n[0], at[1]];
    else if (letter === "V") at = [at[0], n[0]];
    else {
      const p = [at, [n[0], n[1]], [n[2], n[3]], [n[4], n[5]]];
      for (let i = 1; i < 100; i++) {
        const t = i / 100, w = [(1 - t) ** 3, 3 * t * (1 - t) ** 2, 3 * t * t * (1 - t), t ** 3];
        out.push([...[0, 1].map((axis) => w.reduce((s, f, j) => s + f * p[j][axis], 0)), k]);
      }
      at = p[3];
    }
    out.push([...at, k]);
    if (letter !== "H") k += 1;
  }
  return out;
}

test("columns of hours are named at round hours, and at midnight by the day", () => {
  // Thirty hours from five in the morning, in columns twenty pixels wide.
  const at = Array.from({ length: 30 }, (_, i) => Date.UTC(2026, 7, 1, 5 + i) / 1000);
  const c = { axis: { type: "seconds", at }, first: 0, last: 29, w: 640 };
  const p = { band: 20, box: { l: 30, r: 630 }, x: (row) => 40 + 20 * row };
  const words = plain(wordsAlong(c, p, true));
  assert.ok(words.length >= 3, JSON.stringify(words));
  for (const [x, text] of words) {
    const hour = (5 + Math.round((x - 40) / 20)) % 24;
    assert.equal(hour % 6, 0, text + " is over " + hour);
    assert.equal(text === "Aug 2", hour === 0, text + " is over " + hour);
  }
});

test("a curve goes through its points and never past the two it is between", () => {
  for (const curve of ["linear", "smooth", "step"]) {
    for (let i = 0; i < 300; i++) {
      let x = 0;
      const points = Array.from({ length: 2 + Math.floor(random() * 20) }, () =>
        // Flat stretches, sudden jumps and uneven gaps are where a curve gives itself away.
        [x += 1 + random() * (random() < 0.2 ? 300 : 20), random() < 0.3 ? 100 : Math.round(random() * 200)]);
      const path = walked(trace(points, curve));
      for (const [, py, k] of path) {
        const [y0, y1] = [points[Math.max(0, k - 1)][1], points[Math.min(k, points.length - 1)][1]];
        const slack = 0.01;                          // the path is written to a hundredth of a pixel
        assert.ok(py >= Math.min(y0, y1) - slack && py <= Math.max(y0, y1) + slack,
          `${curve}: ${py} is not between ${y0} and ${y1}`);
      }
      for (const q of points) {
        assert.ok(path.some((p) => Math.abs(p[1] - q[1]) < 0.01), curve + " misses " + q);
      }
      assert.ok(path.every((p, k) => k === 0 || p[0] >= path[k - 1][0] - 1e-9), curve + " goes back on itself");
    }
  }
});

test("a line stops at a gap and starts again after it", () => {
  const p = [[0, 1], [1, 1], null, [3, 1], null, null, [6, 1], [7, 1]];
  assert.deepEqual(plain(runsOf(p)), [[[0, 1], [1, 1]], [[3, 1]], [[6, 1], [7, 1]]]);
  assert.deepEqual(plain(runsOf([null, null])), []);
});

// ── stacks ──

// A stack of these numbers, a list for each row, as the drawings are given it.
const stacked = (rows, opt = {}, absent = []) => ({
  opt: { kind: "area", stack: true, ...opt }, first: 0, last: rows.length - 1, rows: rows.length,
  view: { series: rows[0].map((_, s) => ({ name: "s" + s, y: rows.map((row) => row[s]), absent: absent[s] })) },
});
const amount = (words) => {
  const [, sign, digits, unit] = /^(-?)([\d.,]+(?:e-\d+)?)([KMBT]?)$/.exec(words);
  return (sign ? -1 : 1) * Number(digits.replace(/,/g, "")) * { "": 1, K: 1e3, M: 1e6, B: 1e9, T: 1e12 }[unit];
};

test("the parts of a stack are written so that they add up to the total beside them", () => {
  let moved = 0;
  const ways = [{}, { decimals: 0 }, { decimals: 1 }, { decimals: 3 }, { format: "compact" }, { format: "plain", decimals: 2 }];
  for (let i = 0; i < 12000; i++) {
    const opt = ways[i % ways.length], size = Math.pow(10, Math.floor(random() * 13) - (opt.decimals === undefined ? 2 : 0));
    // Losses only where every number has as many places: a small sum of large ones has finer digits.
    const loss = opt.decimals !== undefined && i % 5 === 0 ? 0.3 : 0;
    const row = Array.from({ length: 2 + Math.floor(random() * 7) }, () =>
      (random() < 0.1 ? 0 : Number(((random() - loss) * size).toPrecision(6))));
    const said = wordsOfPile(stacked([row], { kind: "column", ...opt }), 0), about = JSON.stringify({ row, opt, said });
    // As anybody would add them up, and not as a computer does.
    const sum = Number(said.amounts.reduce((a, words) => a + amount(words), 0).toPrecision(15));
    assert.equal(amount(say(sum, opt)), amount(said.total), about);
    row.forEach((v, k) => {
      const nearest = say(v, opt), off = Math.abs(amount(said.amounts[k]) - v);
      if (said.amounts[k] !== nearest) moved += 1;
      assert.ok(off <= Math.max(1.6 * Math.abs(v) * 0.01, opt.decimals === undefined ? 0.016 : 1.6 * Math.pow(10, -opt.decimals)), "no part is far from what it was: " + about);
      if (v === 0) assert.equal(said.amounts[k], "0" + (opt.decimals ? "." + "0".repeat(opt.decimals) : ""), about);
    });
  }
  assert.ok(moved > 1000, "rounding each by itself would not have done: " + moved);
});

test("shares are whole, come to 100, and neither hide a little nor claim it all", () => {
  const shares = (...row) => plain(wordsOfPile(stacked([row], { stack: "percent" }), 0).shares);
  assert.deepEqual(shares(1, 1, 1), ["34%", "33%", "33%"]);
  assert.deepEqual(shares(2, 1, 0), ["67%", "33%", "0%"]);
  assert.deepEqual(shares(9999, 1), [">99%", "<1%"]);
  assert.deepEqual(shares(5, null, 5), ["50%", null, "50%"]);
  assert.deepEqual(shares(7, 0), ["100%", "0%"]);
  assert.deepEqual(shares(0, 0), [], "nothing is a part of nothing");
  for (let i = 0; i < 4000; i++) {
    const row = Array.from({ length: 2 + Math.floor(random() * 7) }, () => 5 + random() * 100);
    assert.equal(shares(...row).reduce((a, words) => a + parseFloat(words), 0), 100, JSON.stringify(row));
  }
});

test("a part of a stack starts where the one below it ends, and a loss is piled the other way", () => {
  const spans = (...of) => plain(spansOf(stacked(...of)));
  assert.deepEqual(spans([[3, -2, 4, -1]], { kind: "column" }), [[[0, 3]], [[0, -2]], [[3, 7]], [[-2, -3]]]);
  // A number that is missing is a hole, and those above it stand on what is there.
  assert.deepEqual(spans([[3, null, 4]]), [[[0, 3]], [null], [[3, 7]]]);
  // A part that has no row there is no hole: it is as thin as nothing.
  assert.deepEqual(spans([[3, null, 4]], {}, [[], [0], []]), [[[0, 3]], [[3, 3, true]], [[3, 7]]]);
  assert.deepEqual(spans([[1, 3], [0, 0]], { stack: "percent" }), [[[0, 25], null], [[25, 100], null]]);
  // The line of a combo is no part of its stack.
  const combo = stacked([[1, 3, 9]], { kind: "combo", stack: "percent", line: "s2" });
  assert.deepEqual(plain(spansOf(combo)), [[[0, 25]], [[25, 100]], [[0, 9]]]);
  assert.equal(wordsOfPile(combo, 0).total, "4");
});

test("no part of a smooth stack is ever less than nothing, and no edge goes past its data", () => {
  const p = { x: (row) => 10 + row * 37 + (row % 3) * 9, y: (v) => 300 - 2 * v };
  let close = 0;
  for (let i = 0; i < 400; i++) {
    // Mostly thin, and now and then not: where two smooth lines are likeliest to cross.
    const rows = Array.from({ length: 12 }, () => Array.from({ length: 4 }, () => (random() < 0.6 ? random() * 2 : random() * 60)));
    const c = stacked(rows), edges = edgesOf(c, p, spansOf(c));
    assert.equal(edges.length, 5, "the axis, and one for each part");
    // The height of an edge a share of the way from one row to the next.
    const at = ({ at: points, slopes }, r, t) => {
      const [[x0, y0], [x1, y1]] = [points[r], points[r + 1]], third = (x1 - x0) / 3, u = 1 - t;
      return u ** 3 * y0 + 3 * u * u * t * (y0 + third * slopes[r]) + 3 * u * t * t * (y1 - third * slopes[r + 1]) + t ** 3 * y1;
    };
    for (let r = 0; r + 1 < rows.length; r++) {
      for (let t = 0; t <= 1; t += 0.05) {
        for (let k = 1; k < edges.length; k++) {
          const thick = at(edges[k - 1], r, t) - at(edges[k], r, t), [a, b] = [edges[k].at[r][1], edges[k].at[r + 1][1]];
          assert.ok(thick >= -1e-6, "part " + k + " after row " + r + " is " + thick + " thick: " + JSON.stringify(rows));
          assert.ok(at(edges[k], r, t) >= Math.min(a, b) - 1e-6 && at(edges[k], r, t) <= Math.max(a, b) + 1e-6, "past its data");
          if (thick < 0.5) close += 1;
        }
      }
    }
  }
  assert.ok(close > 1000, "they came close to it: " + close);
});

test("a bar is as long as its number, from zero towards it, and never thinner than a pixel", () => {
  const box = (d) => {
    const n = d.match(/-?[\d.]+/g).map(Number);
    const xs = n.filter((_, i) => i % 2 === 0), ys = n.filter((_, i) => i % 2);
    return [Math.min(...xs), Math.min(...ys), Math.max(...xs), Math.max(...ys)];
  };
  const upright = { lying: false, at: (u, v) => [u, v] }, lying = { lying: true, at: (u, v) => [v, u] };
  assert.deepEqual(box(block(upright, 10, 20, 100, 40, false)), [10, 40, 30, 100], "up from zero at 100");
  assert.deepEqual(box(block(upright, 10, 20, 100, 160, true)), [10, 100, 30, 160], "down from it");
  assert.deepEqual(box(block(lying, 10, 20, 100, 160, false)), [100, 10, 160, 30], "to the right");
  assert.deepEqual(box(block(lying, 10, 20, 100, 40, true)), [40, 10, 100, 30], "to the left");
  assert.deepEqual(box(block(upright, 10, 20, 100, 100, false)), [10, 99, 30, 100], "a zero is there");
});

test("a name is cut between letters and says that it was", () => {
  assert.equal(clip("north", 35), "north");
  assert.equal(clip("northern", 35), "nort…");
  assert.equal(clip("👩‍🚀👩‍🚀👩‍🚀👩‍🚀", 28).includes("\ufffd"), false);
  assert.equal(clip("north", 3), "");
  assert.ok(clip("x".repeat(1e6), 70).length <= 10, "a name of a million letters is no trouble");
});

// ── colours ──

const chart = (names, opt = {}, more = {}) =>
  ({ opt: { kind: "line", x: "day", y: "n", by: "region", ...opt }, view: { series: names.map((name) => ({ name, y: [] })), ...more } });
const worn = (c) => plain(looks(c)).map((l) => l.solid);
const slot = (i) => `var(--c-${SLOTS[i]})`;

test("a series keeps its colour when a filter takes away its neighbours", () => {
  slots.clear();
  assert.deepEqual(worn(chart(["north", "south", "east"])), [slot(0), slot(1), slot(2)]);
  assert.deepEqual(worn(chart(["south", "east"])), [slot(1), slot(2)]);
  assert.deepEqual(worn(chart(["east"])), [slot(2)], "and when it is the only one left");
  assert.deepEqual(worn(chart(["west", "east"], { by: "side" })), [slot(0), slot(1)], "another column starts again");
});

test("two series of one chart never look the same, and a colour given to one goes to no other", () => {
  slots.clear();
  const nine = Array.from({ length: 9 }, (_, i) => "r" + i);
  worn(chart(nine));
  // r8 shares the first slot with r0, so side by side one of them must move.
  assert.equal(new Set(worn(chart(["r8", "r0", "r1"]))).size, 3);
  assert.deepEqual(worn(chart(["r0", "r1", "r2"], { series: { r2: "blue" } })), [slot(2), slot(1), slot(0)]);
  assert.deepEqual(worn(chart(["r0", "r1"], { series: { r1: { color: ["#123456", "red"] } } })), [slot(0), "#123456"]);
});

test("one series wears the accent, and what is left over is grey", () => {
  slots.clear();
  assert.deepEqual(worn(chart(["n"], { by: undefined })), ["var(--accent)"]);
  assert.deepEqual(worn(chart(["n"], { by: undefined, color: "violet" })), ["var(--c-violet)"]);
  assert.deepEqual(worn(chart(["a", "Other (4)"], {}, { other_series: true })), [slot(0), "var(--c-grey)"]);
});

test("`order` gives a name its place's colour before anything is drawn", () => {
  slots.clear();
  const spec = { chart: { kind: "line", x: "day", y: "n", by: "region", order: ["east", "north"] } };
  pinColours([spec]);
  assert.deepEqual(worn(chart(["south", "north", "east"])), [slot(2), slot(1), slot(0)]);
  pinColours([spec]);
  assert.deepEqual(worn(chart(["south"])), [slot(2)], "the same frame again, after a reconnect, repaints nothing");
});

test("only a colour this page knows gets into a style", () => {
  slots.clear();
  const hostile = "red;background:url(//elsewhere)";
  assert.deepEqual(worn(chart(["a", "b"], { series: { a: hostile, b: "#fff" } })), ["var(--c-grey)", "#fff"]);
  assert.deepEqual(worn(chart(["__proto__", "constructor"])), [slot(0), slot(1)], "a name is never looked up as anything else");
});

test("an outline is closed and stays inside the size it was given", () => {
  for (let i = 0; i < 8; i++) {
    const n = shape(i, 0, 0, 10);
    assert.match(n, /^M.*Z$/);
    if (i % 4) for (const v of n.match(/-?[\d.]+/g)) assert.ok(Math.abs(v) <= 13.01, n);
  }
});

// ── spread ──

test("the area of a point is its number, and not its radius", () => {
  const size = [100, 400, 1600, 0, null, -0];
  const r = radii({ view: { points: { size } }, opt: { size: "people" }, rows: size.length, w: 900, h: 400 });
  assert.ok(Math.abs(r(1) ** 2 / r(0) ** 2 - 4) < 1e-9 && Math.abs(r(2) ** 2 / r(0) ** 2 - 16) < 1e-9, [0, 1, 2].map(r).join());
  assert.ok(r(2) <= 30 && r(3) > 0 && r(4) > 0 && r(3) < r(0), "one with no size is a dot, and can be pointed at");
  const none = radii({ view: { points: { size: [0, 0] } }, opt: { size: "people" }, rows: 2, w: 900, h: 400 });
  assert.ok(none(0) > 0 && none(0) === none(1), "nothing but zeros is not a division by zero");
});

test("the edges of ranges wear the unit of what was counted", () => {
  const c = { axis: { type: "edges", at: [0, 500, 1000, 1500, 2000], unit: { prefix: "$" } }, first: 0, last: 3, w: 600, view: { x: {} } };
  const p = { lo: 0, hi: 2000, place: (v) => v / 4, x: (row) => 125 * row + 62, band: 125, box: { l: 0, r: 500 } };
  const words = plain(wordsAlong(c, p, true)).map(([, text]) => text);
  assert.ok(words.length >= 3 && words.every((w) => /^\$[\d.]+K?$/.test(w)), words.join());
});

// ── arcs ──

// The places a path goes through, as [how far from the middle, turns clockwise from the top].
const places = (d) => [...d.matchAll(/([MLA])([^MLAZ]+)/g)].map(([, , args]) => {
  const [x, y] = args.trim().split(/\s+/).map(Number).slice(-2);
  return [Math.hypot(x, y), Math.atan2(x, -y) / (2 * Math.PI)];
});

test("a piece of a ring has its ends where its number is, however round its corners are", () => {
  for (let i = 0; i < 2000; i++) {
    const r = 20 + random() * 200, width = i % 3 ? r * (0.05 + 0.8 * random()) : r, from = random() - 0.5;
    const to = from + 0.002 + random() * 0.95, d = ring(0, 0, r, width, from, to, random() * 40), said = JSON.stringify({ r, width, from, to, d });
    assert.ok(!/NaN|Infinity|e/.test(d), said);
    const at = places(d);
    for (const [far] of at) assert.ok(far <= r + 0.02 && far >= r - width - 0.02, far + " is outside the ring: " + said);
    // Places at the very middle have no direction, and what is near it has hardly one.
    const turns = at.filter(([far]) => far > 5).map(([far, turn]) => [((turn - from + 2) % 1), 0.02 / far]);
    const slack = Math.max(...turns.map(([, s]) => s));
    const inside = turns.map(([t, s]) => (t > 1 - s ? 0 : t));
    assert.ok(Math.min(...inside) <= slack && Math.abs(Math.max(...inside) - (to - from)) <= slack, "it starts and ends elsewhere: " + said);
  }
});

test("a full turn is drawn, as two arcs that each go half way", () => {
  for (const [width, circles] of [[50, 1], [20, 2]]) {
    const d = ring(0, 0, 50, width, 0, 1, 5), arcs = d.match(/A[^AMLZ]+/g), at = places(d);
    assert.equal(arcs.length, 2 * circles, d);
    // An arc between two places that are the same is not drawn at all.
    at.slice(1).forEach(([, turn], i) => { if (i % 3 < 2) assert.ok(Math.abs(Math.abs(turn - at[i][1]) - 0.5) < 1e-6, d); });
    assert.equal(d.split("M").length - 1, circles, d);
  }
});

test("shares add up to 100, or the chart is told what they add up to", () => {
  const whole = (text) => (text === "<1%" ? 0 : text === ">99%" ? 100 : Number(text.replace("%", "")));
  for (let i = 0; i < 3000; i++) {
    const y = Array.from({ length: 1 + Math.floor(random() * 8) }, () => (i % 5 ? random() * 10 ** Math.floor(random() * 5) : Math.floor(random() * 4)));
    const [shares, sum] = sharesOf(y), said = JSON.stringify({ y, shares, sum }), all = y.reduce((a, b) => a + b, 0);
    if (!all) { assert.deepEqual([...new Set(shares)].join(), "", said); continue; }
    y.forEach((v, a) => {
      assert.ok(v === 0 ? shares[a] === "0%" : shares[a] !== "0%", "something is not nothing: " + said);
      assert.ok(v === all || shares[a] !== "100%", "nor everything: " + said);
      assert.ok(Math.abs(whole(shares[a]) - (100 * v) / all) <= 1, "it is a rounded share: " + said);
      y.forEach((o, b) => { if (v === o) assert.equal(shares[a], shares[b], "two equal parts: " + said);
        if (v > o) assert.ok(whole(shares[a]) >= whole(shares[b]), "the larger is not the smaller: " + said); });
    });
    assert.equal(shares.map(whole).reduce((a, b) => a + b, 0), sum, said);
    if (new Set(y).size === y.length) assert.equal(sum, 100, "with no two equal there is no reason not to: " + said);
  }
  assert.deepEqual(plain(sharesOf([1, 1, 1])), [["33%", "33%", "33%"], 99]);
  assert.deepEqual(plain(sharesOf([3, null, 2])), [["60%", "", "40%"], 100]);
});

test("words around a ring have the room they need", () => {
  for (let i = 0; i < 2000; i++) {
    const [half, up] = [100 + random() * 200, 80 + random() * 100];
    const words = Array.from({ length: 1 + Math.floor(random() * 6) }, () => [random(), "x".repeat(1 + Math.floor(random() * 8))]);
    const r = roomAround(words, half, up, up);
    for (const [turn, text] of words) {
      const [away, over] = [Math.abs(Math.sin(2 * Math.PI * turn)), Math.abs(Math.cos(2 * Math.PI * turn))];
      if (away >= 0.2) assert.ok((r + 9) * away + wide(text) <= half, JSON.stringify({ half, r, turn, text }));
      assert.ok((r + 9) * over + 8 <= up + 1e-9, JSON.stringify({ up, r, turn }));
    }
  }
});

// ── heatmap and calendar ──

const midnight = (date) => Date.parse(date) / 1000;
// A chart of days from `first`, so many of them, with nothing missing.
const daysFrom = (first, count, opt = {}) => ({ opt, rows: count,
  axis: { type: "days", at: Array.from({ length: count }, (_, i) => midnight(first) + i * DAY) } });
// A chart of cells, one list of numbers for each row of them.
const cells = (series, opt = {}) => ({ opt, axis: { type: "names", at: null }, rows: series[0].length,
  view: { series: series.map((y) => ({ y })) } });

test("a week starts on a Monday, on either side of 1970", () => {
  for (const [monday, sunday] of [["2026-08-03", "2026-08-09"], ["1969-12-29", "1970-01-04"], ["2024-02-26", "2024-03-03"]]) {
    assert.equal(weekOf(midnight(monday)), weekOf(midnight(sunday)), monday);
    assert.equal(weekOf(midnight(monday) - DAY), weekOf(midnight(monday)) - 1, "the day before " + monday);
  }
});

test("a month begins where the calendar says it does", () => {
  for (const day of ["1969-12-01", "1970-01-01", "2024-02-01", "2026-12-01"]) {
    assert.equal(monthAt(monthOf(midnight(day))), midnight(day));
    assert.equal(monthOf(midnight(day) - DAY), monthOf(midnight(day)) - 1, "the day before " + day);
  }
});

test("a year of days is one strip where there is room, and every day is in one strip when there is not", () => {
  assert.equal(calendarIn(daysFrom("2025-08-18", 365), 1200, Infinity).strips.length, 1);
  // Two years from January, though the rows begin and end in the middle of one.
  const years = calendarIn(daysFrom("2024-09-10", 600), 1200, Infinity).strips;
  assert.deepEqual(plain(years).map(([from]) => from), [midnight("2024-01-01"), midnight("2025-01-01"), midnight("2026-01-01")]);
  for (const [first, count] of [["2025-08-18", 365], ["2024-02-29", 731], ["2026-08-03", 1], ["2023-12-31", 2]]) {
    for (const width of [40, 160, 200, 340, 560, 1200]) {
      const { strips, l, a, b } = calendarIn(daysFrom(first, count), width, Infinity);
      const said = `${count} days from ${first} in ${width} pixels`;
      assert.ok(strips[0][0] <= midnight(first), said);
      assert.ok(strips[strips.length - 1][1] >= midnight(first) + (count - 1) * DAY, said);
      strips.slice(1).forEach(([from], i) => assert.equal(from, strips[i][1] + DAY, said + ": no day is in none or in two"));
      for (const [from, to] of strips) {
        assert.ok(l + (weekOf(to) - weekOf(from) + 1) * a <= width + 1e-6, said + ": a strip is no wider than its card");
      }
      assert.ok(width < 160 || b >= 9, said + ": a day is large enough to point at, and not " + b);
    }
  }
});

test("a calendar keeps to the height it was given", () => {
  for (const height of [60, 120, 190, 300]) {
    const { strips, over, b } = calendarIn(daysFrom("2024-09-10", 731), 600, height);
    assert.ok(strips.length * (over + 7 * b + 10) - 10 <= height + 0.8, `${strips.length} strips of ${b} in ${height}`);
  }
});

test("a larger number is never in a paler colour", () => {
  const step = (c, v) => c.key.findIndex(([colour]) => colour === c.at(v));
  for (const color of [undefined, "blue", ["yellow", "red"], ["aqua", "blue", "violet"], ["blue", "orange", "aqua", "#123456"]]) {
    const c = ramp(cells([[-20, 0, 3.5], [40, 80, 80]], { color }));
    let before = 0;
    for (let v = -20; v <= 80; v += 0.5) {
      assert.ok(step(c, v) >= before, color + " at " + v);
      before = step(c, v);
    }
    assert.deepEqual([step(c, -20), step(c, 80)], [0, 4], "both ends of it are used");
    assert.deepEqual(plain(c.key.map(([, words]) => words)), ["-20", "", "", "", "80"]);
  }
});

test("`min` and `max` stretch the colours, and a number past them is still the strongest", () => {
  const c = ramp(cells([[5, 10]], { min: 0, max: 100 }));
  assert.equal(c.at(5), c.key[0][0]);
  assert.equal(c.at(10), c.key[0][0]);
  assert.equal(ramp(cells([[5, 300]], { max: 100 })).key[4][1], "300");
});

test("numbers that are all alike have one colour, and it is the palest when they are zero", () => {
  const pale = ramp(cells([[0, 10]])).key[0][0], strong = ramp(cells([[0, 10]])).key[4][0];
  const [seven, zero] = [ramp(cells([[7, 7]])), ramp(cells([[0, 0]]))];
  assert.deepEqual(plain(seven.key.map(([, words]) => words)), ["7"]);
  assert.ok(![pale, strong].includes(seven.at(7)), "neither low nor high");
  assert.equal(zero.at(0), pale);
});

test("the key says what an empty place is, when there is one", () => {
  const says = (c) => ramp(c).key.some(([colour, words]) => colour === null && words === "no value");
  assert.ok(!says(cells([[1, 2], [3, 4]])));
  assert.ok(says(cells([[1, 2], [3, null]])));
  // In a calendar it is a day with no row.
  const days = { ...cells([[1, 2]]), axis: { type: "days", at: [0, DAY] } };
  assert.ok(!says(days));
  assert.ok(says({ ...days, axis: { type: "days", at: [0, 2 * DAY] } }));
});

test("the names along a heatmap are dates only when all of them are", () => {
  const read = (...names) => plain(datesOf({ view: { x: { names } } }));
  assert.deepEqual(read("2026-08-03", "2026-08-04"), { type: "days", at: [midnight("2026-08-03"), midnight("2026-08-04")] });
  assert.equal(read("2026-08", "2026-09").type, "months");
  assert.equal(read("2026-08-03T10:00:00Z", "2026-08-04").type, "seconds");
  for (const names of [["2026-08-03", "Other"], ["4711-13", "4711-14"], ["2026-08-03-b"], ["1", "2"], ["Mon", "Tue"]]) {
    assert.equal(read(...names), null, names.join());
  }
});

test("a cell stays within a pixel of its place, however small that is", () => {
  for (const [a, b] of [[40, 24], [3, 24], [0.4, 9], [900, 0.2]]) {
    for (const line of [0, 1]) {
      const d = cell(10, 20, a, b, line), [, x, y, across] = /^M(\S+) (\S+)h(\S+)q/.exec(d).map(Number);
      assert.ok(!/NaN|h-.*h-/.test(d), d);
      assert.ok(x >= 9 && x + across <= 11 + a && y >= 19, d);
    }
  }
});

// ── the brush ──

// A chart with a brush on these rows, as far as the brush knows one.
function brushed(at, keep) {
  const names = typeof at[0] === "string";
  const c = { opt: { kind: "line", brush: true }, keep, strip: {}, el: { clientWidth: 600 }, spec: { id: "p" }, rows: at.length,
              axis: { type: names ? "names" : "numbers", at: names ? null : at },
              view: { x: names ? { names: at } : { numbers: at }, series: [{ y: at.map((_, i) => i) }] } };
  [c.first, c.last] = windowOf(c) || [0, at.length - 1];
  return c;
}
const shown = (c) => (windowOf(c) || [0, c.rows - 1]).map((row) => (c.axis.at || c.view.x.names)[row]);

test("a window stays on its values when rows come and go around it", () => {
  const keep = { window: null };
  choose(brushed([10, 20, 30, 40, 50, 60], keep), 1, 3);
  assert.deepEqual(plain(shown(brushed([10, 20, 30, 40, 50, 60, 70], keep))), [20, 40]);
  assert.deepEqual(plain(shown(brushed([20, 25, 30, 40, 50], keep))), [20, 40]);
  assert.deepEqual(plain(shown(brushed([5, 22, 38, 50], keep))), [22, 38], "or on what is inside them");
  const named = { window: null };
  choose(brushed(["a", "b", "c", "d"], named), 1, 2);
  assert.deepEqual(plain(shown(brushed(["z", "a", "b", "x", "c", "d"], named))), ["b", "c"]);
});

test("a window up to the newest row goes along with it, and stays as long", () => {
  for (const by of [10, 0.1, 86400 / 7]) {
    const at = (from, to) => Array.from({ length: to - from }, (_, i) => (from + i) * by);
    const keep = { window: null };
    choose(brushed(at(0, 50), keep), 40, 49);
    for (let more = 0; more < 40; more += 7) {
      const c = brushed(at(more, 50 + more), keep);
      assert.deepEqual([c.first, c.last], [40, 49], `${more} more rows, ${by} apart`);
    }
  }
  const named = { window: null };
  choose(brushed(["a", "b", "c", "d"], named), 2, 3);
  assert.deepEqual(plain(shown(brushed(["b", "c", "d", "e", "f"], named))), ["e", "f"]);
});

test("a window that a filter has emptied is every row, and is there again after it", () => {
  const keep = { window: null };
  choose(brushed([10, 20, 30, 40], keep), 1, 2);
  assert.equal(windowOf(brushed([100, 200, 300], keep)), null);
  assert.equal(windowOf(brushed([20, 100, 200], keep)), null, "one row is no chart to look at");
  assert.deepEqual(plain(shown(brushed([10, 20, 30, 40], keep))), [20, 30]);
});

test("a window on every row is no window, and there is none where there is no strip to undo it with", () => {
  const keep = { window: null }, rows = [10, 20, 30, 40];
  choose(brushed(rows, keep), 1, 2);
  const narrow = brushed(rows, keep);
  narrow.el.clientWidth = 200;
  assert.equal(windowOf(narrow), null);
  assert.ok(narrow.strip.hidden);
  choose(brushed(rows, keep), 0, 3);
  assert.equal(keep.window, null);
});

test("the row a pointer is at is the nearest one, however far apart they are", () => {
  const places = [0, 10, 100, 104], c = { rows: 4, inSmall: { x: (row) => places[row] } };
  assert.deepEqual([-5, 4, 6, 54, 56, 101, 103, 500].map((x) => rowNear(c, x)), [0, 0, 1, 1, 2, 2, 3, 3]);
});

// ── radar, funnel, treemap and sankey ──

test("the tiles of a treemap fill its box, have their numbers for areas, and are never over each other", () => {
  for (let run = 0; run < 300; run++) {
    const items = Array.from({ length: 1 + Math.floor(random() * 40) }, (_, at) => ({ at, v: Math.pow(random(), 4) * 1e6 + 0.001 }));
    if (run % 2) items.sort((a, b) => b.v - a.v);
    const [w, h] = [40 + random() * 1000, 40 + random() * 400], sum = items.reduce((all, i) => all + i.v, 0);
    const tiles = squares(items, 7, 11, w, h), said = JSON.stringify({ w, h, items });
    assert.deepEqual(plain(tiles.map((t) => t.at)), items.map((i) => i.at), "in their order");
    for (const t of tiles) {
      assert.ok(Math.abs(t.w * t.h - (t.v / sum) * w * h) < 1e-6 * w * h, "an area is its number: " + said);
      assert.ok(t.x > 7 - 1e-6 && t.y > 11 - 1e-6 && t.x + t.w < 7 + w + 1e-6 && t.y + t.h < 11 + h + 1e-6, "inside: " + said);
    }
    for (const [i, a] of tiles.entries()) {
      for (const b of tiles.slice(i + 1)) {
        const over = Math.min(a.x + a.w - b.x, b.x + b.w - a.x, a.y + a.h - b.y, b.y + b.h - a.y);
        assert.ok(over < 1e-6, "apart: " + said);
      }
    }
  }
});

test("and are nearer to squares than to strips", () => {
  // Largest first, as the page gives them: twenty tiles of this side by side would be thirty times
  // as high as they are wide.
  const tiles = squares(Array.from({ length: 20 }, (_, i) => ({ v: 20 - i })), 0, 0, 600, 240);
  const long = (tiles) => tiles.map((t) => Math.max(t.w / t.h, t.h / t.w));
  assert.ok(Math.max(...long(tiles)) < 3, long(tiles).map((n) => n.toFixed(1)).join(" "));
  // The rest is last and can be the largest of all, and then the one before it is no sliver.
  for (const [w, h] of [[570, 240], [240, 570], [300, 300]]) {
    for (const rest of [2000, 8715, 40000]) {
      const all = long(squares([...Array.from({ length: 50 }, (_, i) => ({ v: 1000 - 11 * i })), { v: rest }], 0, 0, w, h));
      assert.ok(Math.max(...all.slice(0, -1)) < 5 && all.at(-1) < 6, `${w} by ${h}, ${rest}: ` + all.map((n) => n.toFixed(1)).join(" "));
    }
  }
  // One tile is all of the box, whatever its shape, and none is nothing.
  assert.equal(squares([], 0, 0, 600, 240).length, 0);
  assert.deepEqual(plain(squares([{ v: 3 }], 0, 0, 600, 20)), [{ v: 3, x: 0, y: 0, w: 600, h: 20 }]);
});

test("tiles are largest first and the rest last, or where the author put them", () => {
  const of = (y, more = {}, opt = {}) => {
    const c = { opt, view: { x: { names: y.map((_, i) => "n" + i) }, series: [{ name: "v", y }], ...more } };
    tilesOf(c);
    return plain(c.tiles.map((t) => t.at));
  };
  assert.deepEqual(of([2, 5, null, 0, 3]), [1, 4, 0], "nothing is no tile");
  assert.deepEqual(of([2, 5, 3, 9], { other_row: true }), [1, 2, 0, 3]);
  assert.deepEqual(of([2, 5, 3], {}, { order: ["n0"] }), [0, 1, 2]);
  const c = { opt: { by: "g" }, view: { x: { names: ["a", "b", "c"] }, series: [{ name: "small", y: [1, null, 2] }, { name: "big", y: [null, 9, 1] }] } };
  assert.equal(tilesOf(c), 4);
  assert.deepEqual(plain(c.tiles.map((t) => [t.group, t.at])), [[1, 1], [1, 2], [0, 2], [0, 0]], "a group after a group");
  assert.equal(c.sum, 13);
});

// A sankey of up to five stages, where flows may pass some of them by.
function someFlows() {
  const stages = Array.from({ length: 2 + Math.floor(random() * 4) }, () => 1 + Math.floor(random() * 6));
  const start = stages.map((_, s) => stages.slice(0, s).reduce((sum, n) => sum + n, 0)), links = [];
  stages.slice(1).forEach((many, s) => {
    for (let i = 0; i < many; i++) links.push([start[s] + Math.floor(random() * stages[s]), start[s + 1] + i, 1 + Math.floor(random() * 500)]);
  });
  stages.forEach((many, s) => {
    for (let i = 0; i < many; i++) {
      const to = start[s] + many + Math.floor(random() * 12), all = start.at(-1) + stages.at(-1);
      if (to < all && !links.some((l) => l[0] === start[s] + i && l[1] === to)) links.push([start[s] + i, to, 1 + random() * 90]);
    }
  });
  return { stages, links };
}

test("one scale holds for all of a sankey, and what goes through a name is as high as its bar", () => {
  for (let run = 0; run < 300; run++) {
    const flow = someFlows(), { nodes, ways } = flowPlaces(flow, 20, 900, 240, 10), said = JSON.stringify(flow);
    const near = (a, b, what) => assert.ok(Math.abs(a - b) < 1e-6, what + ", " + a + " and " + b + ": " + said);
    const unit = ways[0].h / flow.links[0][2];
    flow.links.forEach((link, i) => near(ways[i].h, link[2] * unit, "a flow is as high as its number"));
    nodes.forEach((node, i) => {
      const at = (end) => flow.links.map((link, k) => (link[end] === i ? ways[k] : null)).filter(Boolean);
      const [out, into] = [at(0).map((w) => [w.stops[0].leave, w.h]), at(1).map((w) => [w.stops.at(-1).arrive, w.h])];
      near(node.h, Math.max(node.into, node.out) * unit, "a bar is as high as the more of its two sides");
      assert.ok(node.y > -1e-6 && node.y + node.h < 240 + 1e-6, "inside: " + said);
      for (const side of [out, into]) {
        // From the top of the bar down, each where the one over it ends.
        let y = node.y;
        for (const [from, high] of side.sort((a, b) => a[0] - b[0])) { near(from, y, "flows stand on each other"); y += high; }
      }
    });
    // The names of a stage, and the flows that only pass it, are apart.
    flow.stages.forEach((_, s) => {
      const bars = nodes.filter((node) => node.s === s).map((node) => [node.y, node.h]);
      flow.links.forEach(([from, to], i) => { if (nodes[from].s < s && nodes[to].s > s) bars.push([ways[i].stops[s - nodes[from].s].leave, ways[i].h]); });
      bars.sort((a, b) => a[0] - b[0]).forEach(([y, high], i) => { if (i) assert.ok(y > bars[i - 1][0] + bars[i - 1][1], "apart: " + said); });
    });
  }
});

test("flows that leave a name do not cross on their way out of it", () => {
  const { ways } = flowPlaces({ stages: [1, 3], links: [[0, 3, 5], [0, 1, 5], [0, 2, 5]] }, 0, 100, 240, 10);
  const leaves = ways.map((way) => way.stops[0].leave);
  assert.ok(leaves[1] < leaves[2] && leaves[2] < leaves[0], leaves.join(" "));
});

test("a ribbon is as high as its number from end to end", () => {
  const d = ribbon({ h: 12, stops: [{ x: 0, arrive: 5, leave: 5 }, { x: 100, arrive: 60, leave: 60 }, { x: 200, arrive: 20, leave: 20 }] }, 10);
  const at = [...d.matchAll(/(-?[\d.]+) (-?[\d.]+)/g)].map((m) => [Number(m[1]), Number(m[2])]);
  assert.equal(at.length % 2, 0);
  const over = at.slice(0, at.length / 2), under = at.slice(at.length / 2).reverse();
  over.forEach(([x, y], i) => assert.deepEqual(under[i], [x, y + 12]));
  assert.deepEqual([over[0], over.at(-1)], [[10, 5], [200, 20]]);
  // One too thin to be seen is still a line that can be followed.
  assert.ok(ribbon({ h: 0.001, stops: [{ x: 0, leave: 5 }, { x: 100, arrive: 5 }] }, 10).includes("L100 6C"));
});

test("the arrows go from name to name, with the flows that leave each after it", () => {
  const through = [[0, 100, 0], [0, 50, 0], [150, 130, 20], [90, 0, 0], [40, 0, 0]];
  const c = { opt: {}, view: { flow: { stages: [2, 1, 2], links: [[0, 2, 100], [1, 2, 50], [2, 3, 90], [2, 4, 40]], through } } };
  assert.equal(flowItems(c), 9);
  assert.deepEqual(plain(c.items.map(({ node, link }) => [node, link ?? "name"])),
    [[0, "name"], [0, 0], [1, "name"], [1, 1], [2, "name"], [2, 2], [2, 3], [3, "name"], [4, "name"]]);
  assert.deepEqual(plain(c.nodes[2]), { s: 1, into: 150, out: 130, lost: 20, v: 150 });
  // "805K in, 805K out" would be no answer to anybody.
  Object.assign(c, { opt: { format: "compact" } }).view.flow.through[2] = [805400, 805100, 300];
  flowItems(c);
  assert.equal(c.nodes[2].lost, 0);
});
