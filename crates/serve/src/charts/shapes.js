
// ── charts: radar, funnel, treemap and sankey ─────────────────────────────────────────
//
// The four with no axis to stand on. Each lays its shapes out for itself, and a reader reads them
// one at a time: a spoke, a step, a tile, a flow.

const nameAt = (c, row) => lookOf(c, c.view.x.names[row]).label;

// ── radar ──

// A spoke for each name and a web for each series, all on one scale from zero.
function drawRadar(c, g) {
  const { view: { series, x: { names } }, opt, rows: n, w, h } = c, worded = opt.axes !== false && w >= 150 && h >= 110;
  const t = ticks(0, Math.max(most(series.flatMap((s) => s.y).filter(num)), opt.max || 0) || 1, 4);
  const turn = names.map((_, i) => (2 * Math.PI * i) / n);
  const words = names.map((s) => (worded ? clip(s, Math.max(44, w * 0.27)) : ""));
  // As large as leaves every name its room: beside the web they are as wide as they are, and over
  // and under it one line high.
  const line = worded ? 20 : 3, away = worded ? 9 : 0, foot = 1 - least(turn, Math.cos);
  const r = Math.max(12, Math.min((h - 2 * line) / foot, least(turn.map((a, i) => {
    const aside = Math.abs(Math.sin(a));
    return aside < 0.1 ? Infinity : (w / 2 - wide(words[i]) - 2) / aside - away;
  }))));
  const [cx, cy] = c.middle = [w / 2, (h - r * foot) / 2 + r];
  const at = (i, far) => [cx + far * Math.sin(turn[i]), cy - far * Math.cos(turn[i])];
  const up = (v) => (r * v) / t.hi, web = (points) => "M" + points.map((q) => q.map(px).join(" ")).join("L");
  const net = (name, d) => c.back.append(sv("path", { class: name, d }));

  if (opt.grid !== false) {
    for (const v of t.at) if (v) net(v === t.hi ? "rim" : "net", web(turn.map((_, i) => at(i, up(v)))) + "Z");
    turn.forEach((_, i) => net("net", web([[cx, cy], at(i, r)])));
  }
  if (worded) {
    // Where two would be over each other the second is left out.
    words.forEach((text, i) => {
      const [x, y] = at(i, r + away), side = Math.sin(turn[i]);
      write(c, text, x, y + 4 - 4 * Math.cos(turn[i]), Math.abs(side) < 0.1 ? "middle" : side > 0 ? "start" : "end", "spoke");
    });
    // The scale is written up the first spoke, as many of its numbers as stand clear of each other.
    const every = Math.ceil(12 / up(t.at[1]));
    t.at.forEach((v, i) => i && i % every === 0 && wordIn(c.front, cx + 4, cy - up(v) + 3.5, "start", tickText(v, t, opt), "scale"));
  }

  series.forEach((s, k) => {
    const look = c.looks[k], paint = paintOf(c, look, "solid", [cx - r, cx + r]);
    const points = s.y.map((v, i) => (num(v) ? at(i, up(v)) : null));
    // An edge only between two spokes that both have a number: one drawn past a gap, or to the
    // middle, would be a number that nobody measured.
    const edges = points.map((q, i) => [q, points[(i + 1) % n]]).filter(([a, b]) => a && b);
    const all = edges.length === n && web(points) + "Z";
    g.append(mark(c, sv("g", {},
      // Four webs over each other are read by their edges: filled, they are one brown shape.
      sv("path", { class: "web", fill: paint, opacity: series.length > 3 ? 0.05 : 0.18,
                   d: all || edges.map((e) => web([[cx, cy], ...e]) + "Z").join("") }),
      sv("path", { class: "line", stroke: paint, "stroke-dasharray": look.dashed ? "6 5" : null,
                   d: all || edges.map(web).join("") }),
      ...points.filter(Boolean).map(([x, y]) =>
        sv("circle", { class: "point", cx: px(x), cy: px(y), r: r < 40 ? 2 : 3.5, fill: look.solid }))), null, k));
    points.forEach((q, i) => q && mark(c, null, i, k, ...q));
  });

  // Read by spoke, wherever along it the pointer is: a spoke is one place with a number of each.
  c.nearest = (x, y) => (Math.round((Math.atan2(x - cx, cy - y) / (2 * Math.PI)) * n) + n) % n;
  c.guide = (i) => [...at(i, r), cx, cy];
}

// ── funnel ──

// A bar for each step, in the middle and as wide as its number, with what goes on from each to the
// next between them. The bars hold the numbers; the slopes only join them, and are faint.
function drawFunnel(c, g) {
  const { view: { series: [{ y }], x: { names } }, opt, rows, w, h } = c, each = h / rows;
  const said = opt.labels !== false && w >= 240, top = most(y.filter(num)) || 1;
  const left = w < 150 ? 0 : Math.min(w * 0.3, most(names, wide) + 14);
  const long = y.map((v) => say(v, opt)), words = most(long, wide) > w * 0.28 ? y.map((v) => inShort(v, opt)) : long;
  // A share only where there is something to be a share of, and the height for a second line.
  const shares = y.map((v, row) => (row && num(v) && y[0] > 0 && each >= 28
    ? shareOf(v, y[0]) + (w < 420 ? "" : " of the first") : ""));
  const right = w - (said ? most(words.concat(shares), wide) * 1.08 : -14), room = Math.max(20, right - 14 - left);
  const middle = left + room / 2, tall = Math.min(56, each * (said ? 0.62 : 0.76));
  const half = (v) => Math.max(v > 0 ? 2 : 0.5, (room * v) / top) / 2;
  // From one colour to the next down the steps, or paler step by step when there is one.
  const { colours } = c.looks[0], colourOf = (row) => {
    const down = row / Math.max(1, rows - 1), on = down * (colours.length - 1), from = Math.max(0, Math.ceil(on) - 1);
    return colours[1] ? mixed(ink(colours[from + 1]), 100 * (on - from), ink(colours[from]))
      : mixed(ink(colours[0]), 100 - 45 * down);
  };
  y.forEach((v, row) => {
    const at = each * row + (each - tall) / 2, m = at + tall / 2, next = y[row + 1], fill = colourOf(row);
    if (row % Math.ceil(14 / each) === 0) {
      if (left) wordIn(c.back, left - 14, m + 4, "end", clip(names[row], left - 14));
      if (said) wordIn(c.front, right, m + (shares[row] ? -2 : 4), "start", words[row]);
      if (said && shares[row]) wordIn(c.front, right, m + 12, "start", shares[row], "quiet");
    }
    if (!num(v)) return;
    const a = half(v), b = half(next);
    if (num(next)) {
      g.append(sv("path", { class: "slope", fill,
        d: `M${px(middle - a)} ${px(at + tall - 5)}h${px(2 * a)}L${px(middle + b)} ${px(at + each + 5)}h${px(-2 * b)}Z` }));
      if (said && v > 0 && each >= 34) {
        wordIn(c.front, middle, at + (tall + each) / 2 + 4, "middle", "↓ " + shareOf(next, v), "flat quiet");
      }
    }
    g.append(mark(c, sv("rect", { class: "step", x: px(middle - a), y: px(at), width: px(2 * a), height: px(tall),
                                  rx: px(Math.min(ROUND, a)), fill }), row, null, middle, at));
  });
  // A step is all of its row: the last ones are thin, and still to be pointed at.
  c.lying = true;
  c.nearest = (_, down) => Math.max(0, Math.min(rows - 1, Math.floor(down / each)));
  c.guide = (row) => [middle, each * (row + 0.5), middle, each * (row + 0.5)];
}

function sayStep(c, { row }) {
  const { series: [{ y }], x: { names } } = c.view;
  // Of the first step and of the one before, which for the second are one.
  const shares = [0, row - 1].slice(0, row).map((step) => ({ name: "of " + names[step], value: shareOf(y[row], y[step]) }));
  return { head: names[row], rows: [{ look: c.looks[0], name: c.names[0], value: say(y[row], c.opt) }, ...shares] };
}

function tableOfSteps(c) {
  const { series: [{ y }], x: { names } } = c.view;
  return { head: [nameOfX(c), c.names[0], "of the first", "of the step before"],
           rows: y.map((v, row) => [names[row], say(v, c.opt), shareOf(v, y[0]), shareOf(v, y[row - 1])]) };
}

// ── treemap ──

// `items`, each with a size `v`, as rectangles that fill a box and have those areas: rows of tiles
// as near to square as they come, after Bruls, Huizing and van Wijk (2000). In the order given.
function squares(items, x, y, w, h) {
  const out = [], unit = (w * h) / items.reduce((sum, i) => sum + i.v, 0);
  // The rest is last whatever its size, and a large one would leave a sliver for the tile before it.
  // So it is cut off the far end first, unless it would be a sliver itself.
  const [before, last] = items.slice(-2), short = Math.min(w, h), deep = last ? (last.v * unit) / short : 0;
  if (last && last.v > before.v && 3 * deep > short) {
    const [dw, dh] = w >= h ? [deep, 0] : [0, deep];
    return [...squares(items.slice(0, -1), x, y, w - dw, h - dh),
            { ...last, x: x + (dw && w - dw), y: y + (dh && h - dh), w: dw || w, h: dh || h }];
  }
  for (let from = 0, to; from < items.length; from = to) {
    const side = Math.min(w, h);
    // One more in the row for as long as its worst tile gets no longer and thinner.
    let sum = 0, small = Infinity, large = 0, worst = Infinity;
    for (to = from; to < items.length; to++) {
      const v = items[to].v * unit, all = sum + v, lo = Math.min(small, v), hi = Math.max(large, v);
      const next = Math.max((side * side * hi) / (all * all), (all * all) / (side * side * lo));
      if (next > worst) break;
      [sum, small, large, worst] = [all, lo, hi, next];
    }
    // The last row is all that is left, which for the smallest of tiles is less than what a machine
    // loses in taking the others off.
    const thick = to < items.length ? sum / side : Math.max(w, h);
    let at = 0;
    for (const i of items.slice(from, to)) {
      const long = (side * i.v * unit) / sum;
      out.push(w >= h ? { ...i, x, y: y + at, w: thick, h: long } : { ...i, x: x + at, y, w: long, h: thick });
      at += long;
    }
    if (w >= h) { x += thick; w = Math.max(0, w - thick); } else { y += thick; h = Math.max(0, h - thick); }
  }
  return out;
}

// The tiles, largest first and the rest added up last, a group after a group. Where the author gave
// an order they keep it, and their places with it, whatever their sizes do.
function tilesOf(c) {
  const { series, x: { names }, other_row, other_series } = c.view;
  const sorted = (list, rest) => list.filter((i) => i.v > 0)
    .sort((a, b) => (rest && (a.at === list.length - 1) - (b.at === list.length - 1)) || (c.opt.order ? 0 : b.v - a.v));
  c.groups = sorted(series.map(({ y }, at) => ({ at, v: y.reduce((sum, v) => sum + v, 0),
    tiles: sorted(y.map((v, row) => ({ at: row, v, group: at })), other_row) })), other_series);
  c.tiles = c.groups.flatMap((group) => group.tiles);
  c.sum = c.groups.reduce((sum, group) => sum + group.v, 0);
  return c.tiles.length || Math.min(1, names.length);
}

const isRest = (c, at) => c.view.other_row && at === c.view.x.names.length - 1;
// What a tile is called. What was added up of a group is some of the names that were, so the number
// of all of them is not said of it.
const tileName = (c, at) => (c.opt.by && isRest(c, at) ? "Other" : nameAt(c, at));

function drawTreemap(c, g) {
  const { opt, tiles, w, h } = c, rim = opt.by ? 3 : 1.5, top = most(tiles, (t) => t.v);
  c.xText = (row) => JSON.stringify(tiles[row] && [c.view.x.names[tiles[row].at], c.view.series[tiles[row].group].name]);
  if (!tiles.length) {
    wordIn(c.front, w / 2, h / 2 + 4, "middle", "0");
    g.append(mark(c, sv("rect", { class: "empty", x: 1, y: 1, width: px(w - 2), height: px(h - 2), rx: ROUND }), 0, null, w / 2, h / 2));
  }
  let row = 0;
  // Out to the edge of the drawing, and with more room between two groups than two tiles of one.
  for (const group of squares(c.groups, -rim, -rim, w + 2 * rim, h + 2 * rim)) {
    for (const t of squares(group.tiles, group.x, group.y, group.w, group.h)) {
      const l = Math.max(t.x + 1.5, group.x + rim), a = Math.max(t.y + 1.5, group.y + rim);
      const wd = Math.max(1, Math.min(t.x + t.w - 1.5, group.x + group.w - rim) - l);
      const tall = Math.max(1, Math.min(t.y + t.h - 1.5, group.y + group.h - rim) - a);
      const colour = !opt.by && listOf(givenLook(c, c.view.x.names[t.at]).color)[0] ||
        (!opt.by && isRest(c, t.at) ? "grey" : c.looks[t.group].colours[0]), solid = ink(colour);
      // Pale where its words are, and stronger the larger it is.
      g.append(mark(c, sv("rect", { class: "tile", x: px(Math.min(l, w - 1)), y: px(Math.min(a, h - 1)),
        width: px(wd), height: px(tall), rx: px(Math.min(ROUND, wd / 4, tall / 4)), stroke: solid,
        fill: paintOf(c, { colours: [colour], solid }, "gradient", "down"), opacity: px(0.4 + (0.35 * t.v) / top) }),
        row++, t.group, l + wd / 2, a + tall / 2));
      const name = tileName(c, t.at), text = clip(name, wd - 14);
      // Two letters and "…" are nobody's name.
      if (w < 240 || tall < 24 || !text || (text !== name && text.length < 4)) continue;
      wordIn(c.front, l + 8, a + 16, "start", text, "flat");
      const number = opt.labels !== false && tall >= 38 && [say(t.v, opt), inShort(t.v, opt)].find((s) => wide(s) <= wd - 14);
      if (number) wordIn(c.front, l + 8, a + 31, "start", number, "flat quiet");
    }
  }
}

function sayTile(c, { row }) {
  const { at, group, v } = c.tiles[row] || { group: 0, v: 0 }, look = c.looks[group];
  return { head: at === undefined ? "" : [tileName(c, at), c.opt.by && look.label], rows: [
    { look, name: listOf(c.opt.y)[0], value: say(v, c.opt), series: group },
    { name: "of all", value: shareOf(v, c.sum), series: group }] };
}

// A line for each name, and for each group it is in: no tile is too small to be in the table, and
// neither is one that is nothing.
function tableOfTiles(c) {
  const { view, opt } = c, by = listOf(opt.by);
  return { head: [nameOfX(c), ...by, listOf(opt.y)[0], "of all"],
           rows: view.x.names.flatMap((_, at) => view.series.flatMap(({ y }, k) => (by.length && !num(y[at]) ? []
             : [[tileName(c, at), ...by.map(() => c.names[k]), say(y[at], opt), shareOf(y[at], c.sum)]]))) };
}

// ── sankey ──

// Where everything goes, between `l` and `r` and `h` high, with bars `bar` wide: a place for every
// name, and every flow's way from one to another. One scale for all of it, so a bar is as high as
// what goes through it. Flows leave and arrive in the order of their other ends, so that none
// cross at a name; and one that passes a stage by has a lane of its own there, among the names.
function flowPlaces({ stages, links }, l, r, h, bar) {
  const nodes = stages.flatMap((many, s) => Array.from({ length: many }, (_, i) => (
    { s, down: (i + 0.5) / many, into: 0, out: 0 })));
  for (const [from, to, v] of links) {
    nodes[from].out += v;
    nodes[to].into += v;
  }
  for (const node of nodes) node.v = Math.max(node.into, node.out);
  const items = stages.map((_, s) => nodes.filter((node) => node.s === s));
  const ways = links.map(([from, to, v]) => {
    const a = nodes[from], b = nodes[to], way = [a];
    for (let s = a.s + 1; s < b.s; s++) {
      way.push({ s, v, down: a.down + ((b.down - a.down) * (s - a.s)) / (b.s - a.s) });
      items[s].push(way.at(-1));
    }
    return way.concat(b);
  });

  const gap = Math.min(14, (0.4 * h) / most(items, (list) => list.length));
  const total = (list) => list.reduce((sum, i) => sum + i.v, 0);
  const unit = least(items, (list) => (h - gap * (list.length - 1)) / total(list));
  items.forEach((list, s) => {
    let y = (h - unit * total(list) - gap * (list.length - 1)) / 2;
    for (const item of list.sort((a, b) => a.down - b.down)) {
      Object.assign(item, { x: l + (s * (r - l - bar)) / (stages.length - 1), y, h: item.v * unit, arrive: y, leave: y });
      y += item.h + gap;
    }
  });
  const stops = ways.map((way) => way.map(({ x, y }) => ({ x, arrive: y, leave: y })));
  for (const [key, here, next] of [["leave", 0, 1], ["arrive", -1, -2]]) {
    ways.map((way, i) => [way.at(here), way.at(next), i]).sort((a, b) => a[1].y - b[1].y).forEach(([name,, i]) => {
      stops[i].at(here)[key] = name[key];
      name[key] += links[i][2] * unit;
    });
  }
  return { nodes, ways: links.map((link, i) => ({ h: link[2] * unit, stops: stops[i] })) };
}

// The outline of a flow: over it from its start to its end, and back again under it. As high as its
// number all the way, however steep it is.
function ribbon({ h, stops }, bar) {
  const curve = (x, y, to, end) => {
    const m = px((x + to) / 2);
    return `${px(x)} ${px(y)}C${m} ${px(y)} ${m} ${px(end)} ${px(to)} ${px(end)}`;
  };
  let over = "", under = "Z";
  stops.slice(1).forEach((to, i) => {
    const { x, leave } = stops[i], thick = Math.max(1, h);
    over += (i ? "L" : "M") + curve(x + bar, leave, to.x, to.arrive);
    under = "L" + curve(to.x, to.arrive + thick, x + bar, leave + thick) + under;
  });
  return over + under;
}

// What the arrow keys walk over: every name, and after each the flows that leave it.
function flowItems(c) {
  const { flow } = c.view;
  // What goes through a name is said as the server added it up, before it rounded every flow. Where
  // in and out are written the same, a reader is not told that they differ.
  c.nodes = flow.stages.flatMap((many, s) => Array(many).fill(s)).map((s, i) => {
    const [into, out, lost] = flow.through[i];
    return { s, into, out, lost: say(into, c.opt) === say(out, c.opt) ? 0 : lost, v: Math.max(into, out) };
  });
  c.items = c.nodes.flatMap((_, node) => [{ node }, ...flow.links.flatMap(([from], link) => (from === node ? [{ node, link }] : []))]);
  return c.items.length;
}

function drawSankey(c, g) {
  const { view: { flow: { stages, links }, x: { names } }, opt, nodes, items, w, h } = c;
  const xs = listOf(opt.x), last = stages.length - 1, bar = w < 240 ? 6 : 10;
  c.xText = (row) => {
    const { node, link } = items[row];
    return JSON.stringify([nodes[node].s, names[node], link >= 0 && names[links[link][1]]]);
  };

  // A name is one colour wherever it is, and the one it has in other charts of its column. One that
  // is new takes a colour that no other name here has, of whichever column, so that none of them
  // moves. Past eight they start over: the words tell them apart.
  const own = [...new Set(names)], eight = wheel();
  const column = (name) => xs[Math.min(nodes[names.indexOf(name)].s, xs.length - 1)];
  const used = new Set(own.map((name) => (slots.get(column(name)) || new Map()).get(name)));
  const slot = (name) => slotOf(column(name), name, eight.findIndex((_, s) => !used.has(s)));
  own.forEach((name) => used.add(slot(name)));
  const colours = own.length > eight.length ? own.map((name) => eight[slot(name) % eight.length]) : coloursFor(c, own, slot);
  c.hues = names.map((name) => lookOf(c, name, colours[own.indexOf(name)]));

  // The words go beside the drawing where it has the room, and else over it.
  const words = nodes.map(({ into, out, v, lost }, i) =>
    [nameAt(c, i), opt.labels === false ? "" : lost ? `${say(into, opt)} in, ${say(out, opt)} out` : say(v, opt)]);
  const beside = (s) => (w < 480 ? 0
    : Math.min(w * 0.24, 8 + most(words.filter((_, i) => nodes[i].s === s), (pair) => wide(pair.join(" ")))));
  const l = beside(0), r = w - beside(last), p = flowPlaces(c.view.flow, l, r, h, bar), apart = (r - l - bar) / last - bar;

  const ribbons = p.ways.map((way) => ribbon(way, bar)), over = [];
  items.forEach(({ node, link }, row) => {
    const { x, y, h: tall } = p.nodes[node], { into, out, v, lost } = nodes[node], { solid } = c.hues[node];
    if (link !== undefined) {
      const { h: thick, stops: [a, b] } = p.ways[link], two = { colours: links[link].slice(0, 2).map((i) => c.hues[i].colours[0]) };
      g.append(mark(c, sv("path", { class: "ribbon", d: ribbons[link], fill: paintOf(c, two, "solid", "right") }), row, null,
        (a.x + bar + b.x) / 2, (a.leave + b.arrive + thick) / 2));
      return;
    }
    const part = (name, y, tall, fill) =>
      sv("rect", { class: name, x: px(x), y: px(y), width: bar, height: px(tall), rx: px(Math.min(ROUND, tall / 2)), fill });
    // All that goes through a name, to be seen when the name is read.
    const theirs = ribbons.filter((_, i) => links[i][0] === node || links[i][1] === node).join("");
    g.append(mark(c, sv("path", { class: "trail", d: theirs, fill: solid }), row, null, x + bar / 2, y));
    over.push(mark(c, part("stop", y, Math.max(1, tall), solid), row, null, x + bar / 2, y));
    // What stops here, or starts here, is at the foot of the bar, where no flow is on that side.
    const on = (tall * Math.min(into, out)) / v;
    if (lost) {
      for (const fill of ["var(--panel)", paintOf(c, c.hues[node], "hatched")]) over.push(part("short", y + on, tall - on, fill));
    }
  });
  g.append(...over);
  if (w < 150) return;
  // The largest first: where two would be over each other, it is the name of the smaller that goes.
  p.nodes.map((node, i) => [node, ...words[i]]).sort((a, b) => b[0].v - a[0].v).forEach(([{ x, y, h: tall, s }, name, number]) => {
    // Over the drawing, the names of the last two stages stand in one gap, and each has half of it.
    const aside = l && (!s || s === last), end = l ? !s : s === last;
    const room = aside ? (s ? w - r : l) - 8 : !l && s >= last - 1 ? apart / 2 - 10 : apart - 14;
    // Among the flows a number needs more room than its own to be read.
    const fits = number && wide(name + " " + number) <= room && (aside || last < 2 || apart > 150);
    const text = fits ? name + " " + number : clip(name, room);
    if (write(c, text, end ? x - 7 : x + bar + 7, y + tall / 2 + 4, end ? "end" : "start") && fits) {
      c.front.lastChild.replaceChildren(name + " ", sv("tspan", { class: "quiet" }, number));
    }
  });
}

function sayFlow(c, { row }) {
  const { node, link } = c.items[row], { into, out, v, lost } = c.nodes[node], look = c.hues[node];
  const line = (name, n, look) => ({ name, look, value: say(n, c.opt) }), from = nameAt(c, node), y = listOf(c.opt.y)[0];
  if (link === undefined) {
    return { head: from, rows: !lost ? [line(y, v, look)]
      : [line("in", into, look), line("out", out, look), line(lost > 0 ? "stops here" : "starts here", Math.abs(lost))] };
  }
  const [, end, much] = c.view.flow.links[link], to = nameAt(c, end);
  return { head: from + " to " + to, rows: [
    line(y, much, { colours: [look, c.hues[end]].map((l) => l.colours[0]) }),
    { name: "of " + from, value: shareOf(much, v) },
    { name: "of " + to, value: shareOf(much, c.nodes[end].v) }] };
}

function tableOfFlows(c) {
  const xs = listOf(c.opt.x);
  return { head: [...(xs[2] ? ["from", "to"] : xs), ...listOf(c.opt.y)],
           rows: c.view.flow.links.map(([from, to, v]) => [nameAt(c, from), nameAt(c, to), say(v, c.opt)]) };
}

// ── two of them in a sentence ──

const sumTiles = (c) => told(c, () => {
  const [first] = c.tiles;
  return !first ? ["Nothing in it"] : [countOf(c.tiles.length, "tile") + ", about " + inShort(c.sum, c.opt) + " in all",
    "The first is " + [tileName(c, first.at), say(first.v, c.opt), shareOf(first.v, c.sum) + " of it"].join(", ")];
});

const sumFlows = (c) => told(c, () => {
  const { links } = c.view.flow, best = links.find((link) => link[2] === most(links, (o) => o[2]));
  return !best ? ["No flows"] : [countOf(links.length, "flow") + " between " + countOf(c.nodes.length, "name"),
    "The largest is " + nameAt(c, best[0]) + " to " + nameAt(c, best[1]) + ", " + say(best[2], c.opt)]
    .concat(c.nodes.map(({ into, out, lost }, i) => lost &&
      "At " + nameAt(c, i) + " " + say(into, c.opt) + " goes in and " + say(out, c.opt) + " comes out"));
});

CHARTS.radar = { title: "Radar chart", draw: drawRadar, hues: "series", columns: 4, height: 240 };
CHARTS.funnel = { title: "Funnel", draw: drawFunnel, hues: "one", columns: 6, height: (c) => 42 * c.rows,
  rows: (c) => c.view.x.names.length, say: sayStep, table: tableOfSteps };
CHARTS.treemap = { title: "Treemap", draw: drawTreemap, hues: (c) => (c.opt.by ? "series" : "one"), columns: 6, height: 240,
  rows: tilesOf, say: sayTile, table: tableOfTiles, summary: sumTiles };
CHARTS.sankey = { title: "Sankey diagram", draw: drawSankey, hues: "one", columns: 12,
  height: (c) => Math.max(240, 18 * most(c.view.flow.stages)), rows: flowItems, say: sayFlow, table: tableOfFlows, summary: sumFlows };
