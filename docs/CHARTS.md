# Charts

If you have selected two columns in a spreadsheet and pressed *Insert chart*, you know how this
works. A cell makes a small table. A `chart` pane says which column to lay out along (`x`), which
column holds the numbers (`y`), and what kind of picture to draw. Change the one word `kind` and the
same table becomes a different picture. For most kinds nothing else has to change; a few read their
table another way, as a `gauge` does, which shows one value and has neither `x` nor `y`. [What each
kind takes](#what-each-kind-takes) is one table.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/charts-dark.png">
  <img src="images/charts.png" alt="Twenty small charts: line, area, stacked area, column, stacked column, combo, calendar, bar, radar, histogram, scatter, heatmap, pie, donut, radial, gauge, treemap, waterfall, funnel and sankey.">
</picture>

A chart needs no more than that to look finished, and one more word at a time changes how it looks.
The twenty in the picture are one app, over data that is in the repository, to look at and to copy
from:

```bash
dagpane run examples/apps/24-chart-gallery.toml
```

### Which one

| to show | write |
|---|---|
| how a number moves along time | [`line`](#line), or an [`area`](#area) when how much there is matters too |
| what a total is made of, as time goes on | a stacked [`area` or `column`](#stacks) |
| a few periods, or a few things, side by side | [`column`](#column); [`bar`](#bar) for long names or many of them |
| an amount, and a target or a balance beside it | [`combo`](#combo) |
| how one whole is divided | [`pie` or `donut`](#pie-and-donut); [`treemap`](#treemap) for many parts |
| how near a few things are to the same goal | [`radial`](#radial) |
| one number on its scale | [`gauge`](#gauge) |
| how a number is spread | [`histogram`](#histogram) |
| how one total became another | [`waterfall`](#waterfall) |
| whether two numbers go together | [`scatter`](#scatter) |
| when and where something is high | [`heatmap`](#heatmap); [`calendar`](#calendar) for the days of a year |
| the shape of a few things that are scored alike | [`radar`](#radar) |
| how many go on from one step to the next | [`funnel`](#funnel) |
| where things come from and where they go | [`sankey`](#sankey) |

For a picture that has no word here there is the `custom` pane: the same table, handed to a JavaScript
function of yours ([CUSTOMISING §5b](CUSTOMISING.md#5b-a-drawing-the-runtime-does-not-have)).

### In this guide

- [The shortest chart](#the-shortest-chart)
- [One series or several](#one-series-or-several)
- [What a reader can do with it](#what-a-reader-can-do-with-it)
- [The charts](#the-charts), one by one, each with what it misleads about
- [How a chart looks](#how-a-chart-looks): one word each, and colours
- [Movement and zooming](#movement-and-zooming)
- [Every key](#every-key), and [what each kind takes](#what-each-kind-takes)
- [Limits](#limits), [awkward data](#awkward-data) and [when a chart is refused](#when-a-chart-is-refused)

---

## The shortest chart

This is a whole dashboard, over a file of orders with a `region` and an `amount` in each row:

```toml
[app]
title = "Sales"

[[source]]
name = "sales"
csv = "sales.csv"

# what a pivot table would do: one row for each region, with its amounts added up
[[cell]]
name = "by_region"
from = "sales"
[[cell.step]]
group_by = { by = ["region"], agg = [{ column = "amount", agg = "sum", as = "revenue" }] }

[[pane]]
cell = "by_region"
title = "Revenue by region"
chart = { kind = "bar", x = "region", y = "revenue" }
```

`dagpane run app.toml --watch` shows it, and shows each change as you save. The last line is the
chart. Another word for `kind` is another picture of the same table:

```toml
chart = { kind = "bar",     x = "region", y = "revenue" }   # one bar for each region, lying down
chart = { kind = "column",  x = "region", y = "revenue" }   # the same, standing up
chart = { kind = "donut",   x = "region", y = "revenue" }   # its share of the whole
chart = { kind = "treemap", x = "region", y = "revenue" }   # the same, when there are many
```

`x` is always what is compared and `y` is always the number, whichever way the bars point.

**A chart draws one number for each place along `x`.** If the table has two rows for `north`, the
pane says so and draws nothing, because it cannot know whether you meant their total, their average
or the later of the two. The `group_by` above is how you say which.

### When one line is not enough

`chart = { … }` has to stay on one line. When it grows, write it as a table of its own, after the
pane's other keys: everything below `[pane.chart]` belongs to the chart.

```toml
[[pane]]
cell = "revenue_by_region"              # one row for each day and region
title = "Revenue by region"
layout = { height = 320 }

[pane.chart]
kind = "line"
x = "day"
y = "revenue"
by = "region"
order = ["north", "south", "east", "west"]
prefix = "$"
y_title = "Revenue a day"
marks = [
  { y = 5000, label = "Goal" },
  { x = "2026-08-12", label = "Price change" },
  { x = ["2026-08-20", "2026-08-22"], label = "Outage" },
]
series.north = "blue"
series.west = { color = "grey", label = "West (closed)" }
```

Write it in one form or the other: you cannot start with `chart = { … }` and add
`[pane.chart]` under it.

---

## One series or several

A chart with one line has one series. There are two ways to have more, for the two shapes a table
comes in.

**A long table** has one column of numbers and a column that says whose they are. This is what
`group_by` makes. `by` names that column, and each value in it becomes a series:

| day | region | revenue |
|---|---|---|
| 2026-08-01 | north | 1200 |
| 2026-08-01 | south | 940 |
| 2026-08-02 | north | 1310 |

```toml
chart = { kind = "line", x = "day", y = "revenue", by = "region" }
```

**A wide table** has a column for each series, as an export of measurements often does. `y` lists
the columns:

| time | cpu | memory |
|---|---|---|
| 2026-08-01T10:00:00Z | 41 | 63 |
| 2026-08-01T10:01:00Z | 44 | 63 |

```toml
chart = { kind = "line", x = "time", y = ["cpu", "memory"], suffix = "%" }
```

Use one or the other. A chart with both `by` and a list in `y` is refused.

All the series share one scale. There is no second axis for a column in another unit: where two
scales cross depends on the scales and on nothing in the data. Use two panes.

---

## What a reader can do with it

None of this but the clicking needs a key in the manifest.

- **Point at it.** The nearest place along `x` is marked, and a small box names it, with any
  [mark](#marks) there, and lists every series with its number.
- **Press a name in the legend.** The other series fade and that one stays. Nothing disappears and
  the scale does not move. Press it again to undo it.
- **Use the keyboard.** Tab reaches the chart, left and right walk along it, up and down change the
  series, Home and End go to the ends and Escape lets go. Each step is read out by a screen reader.
- **Press Table.** Every chart has this button, and it shows the same numbers as a table. It cannot
  be turned off, because some readers cannot use the picture.
- **Press CSV**, which appears when the chart is pointed at, to save those numbers. `[app] download = false`
  takes it away.
- **Click it**, where the pane says `on_click = "regions"`: the bar, slice or point becomes the filter, and
  the rest of the page follows ([Customising §5](CUSTOMISING.md#5-what-the-page-shows)).
- **Print it.** On paper a chart is as wide as the paper, and black on white for a page that was dark.

The reader's place in the chart, the series they picked and the table stay as they are when new
rows arrive. As with every pane, a chart whose numbers did not change is not sent again.

Numbers are rounded before they are sent, to the digits the chart writes or to a thousandth of its
height, whichever is finer. A bar has to end in the right place even where its label is short, so a
page can hold a digit or two more than it writes: with `decimals = 0` and `max = 100`, 45.32 is written
`45`, and the page was sent 45.3. That goes for a page embedded on another site as
well. **`decimals` and `format` are for reading, and not for keeping a number from anybody.** Round it
in the cell for that.

The names you write yourself, in `order`, `totals`, `series` and `marks`, are sent as they are to
everyone who opens the page. That includes an embedded page that is locked to one customer: write no
other customer's name there.

---

## The charts

Each has the shortest form, and most have a longer one that uses the words worth knowing for that
kind. Every kind is easy to misread in some way, and the last paragraph of each says how: read it before
you choose.

### Line

For how a number moves along time, or along any other scale.

```toml
chart = { kind = "line", x = "day", y = "revenue" }
```

When `x` holds numbers or dates it is a scale: points are spaced by how far apart they are and run
upward, whatever order the rows come in. A date is `2026-08-01`, `2026-08` or
`2026-08-01T10:00:00Z`. Anything else is a name, spaced evenly in the order of the cell, and that
includes a week written `2026-W31`.

**What it misleads about.** The axis need not start at zero, so a small change can fill the card; set
`min = 0` when the size of the number matters and not only its movement. A line also fills in what
nobody measured: if a day has no row, its neighbours are joined, because the chart cannot know that a
day was missing. And a line between names, such as regions, suggests that there is something between
them. Use a `column`.

### Area

For one number along time, when how much there is matters as much as whether it rises.

```toml
chart = { kind = "area", x = "day", y = "signups" }
```

It fades towards the axis by itself. Dressed up:

```toml
chart = { kind = "area", x = "day", y = "signups", curve = "smooth", color = ["blue", "violet"], dots = "last", provisional = true }
```

**What it misleads about.** The axis starts at zero, so a small change in a large number is hard to
see: that is what a `line` is for. Two areas that are not stacked lie one behind the other, and the
lower one can be taken for a part of the higher. With three or more, stack them if they add up to
something, and use a `line` if they do not.

### Column

For comparing a few periods or things, in the order they come.

```toml
chart = { kind = "column", x = "month", y = "orders" }
chart = { kind = "column", x = "month", y = "orders", by = "channel" }   # side by side
```

**What it misleads about.** A column always starts at zero, because its length is the number. So two
large numbers that differ by a little look the same: draw the difference, or a `line`. A month that is
not over yet looks like a fall. And with more than three or four series side by side, nobody can
follow one of them across the chart.

### Bar

For comparing things with names, above all long names or many of them.

```toml
chart = { kind = "bar", x = "team", y = "cost" }
chart = { kind = "bar", x = "team", y = "cost", top = 10, labels = true }   # the ten largest and the rest
```

A `bar` treats `x` as names even when it holds numbers or dates.

**What it misleads about.** Bars come in the order of the cell's rows, so an unsorted cell hides who
is first: give the cell `sort = { column = "cost", descending = true }`. With `top`, "Other (12)" is
twelve things added up, and it can be longer than any bar above it without being the largest of
anything.

### Stacks

For a whole and what it is made of. `stack = true` piles the series of an `area`, a `column` or a `bar`
on top of each other, and `stack = "percent"` makes each pile 100% high.

```toml
chart = { kind = "area",   x = "day",  y = "spend",   by = "channel", stack = true }
chart = { kind = "column", x = "week", y = "revenue", by = "region",  stack = "percent" }
chart = { kind = "bar",    x = "team", y = "points",  by = "kind",    stack = true, labels = true }
```

A series that needs a look of its own has it here too:

```toml
[pane.chart]
kind = "column"
x = "week"
y = "revenue"
by = "region"
stack = true
order = ["north", "south", "east", "west"]
prefix = "$"
highlight = "last"
series.north = "violet"
series.west = { color = "grey", label = "West (closed)", fill = "hatched" }
```

The box, the table and a screen reader say each part and what they come to, and in a chart of shares
each amount beside its share. **The parts add up to the total as they are written.** Three thirds of 100
are written 33.34, 33.33 and 33.33: the part that rounding took the most from has one more in its last
digit. Shares add up to 100% in the same way. A share too small for that is `<1%`, and never 0%.

| the data has | the stack does |
|---|---|
| a number below zero | piles it below zero, away from the others. The total is still all of them added up, so it is not where the pile ends, and is in the box and the table and not on the chart. A stacked `area` and a stack of shares have no place for one, and are refused |
| a missing number | leaves that part out of the pile, and says that the total is of the others. An `area` has a gap there |
| a series with no row at a place | goes on without it: it is as thin as nothing there, and is no gap |
| a row that adds up to nothing | draws no shares for it and says so: `` `2026-08-03` adds up to 0, so it has no shares. `` |

**What it misleads about.** Only the lowest part and the total stand on a level line. The others go up
and down with what is under them, so whether one of them grew is hard to see: put the one that matters
first, with `order`. A stack of shares hides how much there was, and a quiet day looks like a busy one.
And do not stack what does not add up, such as averages, or people who are counted in two of the
parts.

### Combo

For an amount in each period, and another number beside it: a target, a balance, last year. `y` is
drawn as columns and `line` as a line over them.

```toml
chart = { kind = "combo", x = "week", y = "won", line = "lost" }
```

```toml
[pane.chart]
kind = "combo"
x = "week"
y = ["won", "moved"]
line = "goal"
stack = true
curve = "smooth"
dots = true
series.moved.fill = "hatched"
series.goal = { color = "grey", label = "The goal", dashed = true }
```

`stack` piles up the columns only: the line is no part of them or of their total. It has no `by`,
because the names in `y` and `line` say which series is drawn as what. For the same reason `fill` is for
its columns and `dashed` for its lines.

**What it misleads about.** Both are on one scale, so a line of percentages under columns of dollars
lies flat on the axis: use two panes. With `stack = "percent"` the line is read on the same 0 to 100%,
so it has to be a percentage. And where the line crosses the top of a column means something only when
the two are the same thing, counted in the same way.

### Pie and donut

For how a whole is divided, when there are few parts and one or two of them are what you want to say. A
`donut` is a pie with the total in the middle, or the part that is being read.

```toml
chart = { kind = "pie", x = "plan", y = "revenue" }
chart = { kind = "donut", x = "plan", y = "revenue" }
```

```toml
[pane.chart]
kind = "donut"
x = "plan"
y = "revenue"
top = 4                                     # the four largest, and the rest as "Other (n)"
y_title = "a month"                         # under the number in the middle; "total" if left out
prefix = "$"
format = "compact"
labels = true                               # each number beside its slice
legend = "bottom"
series.Free = { color = "grey", label = "Free plan" }
```

The slices go round from the top in the order of the rows. When there are more than six, the five
largest stay and the rest are added up in a grey "Other (n)" that comes last. `top` changes the five, up
to 8. Each name in the legend has its share beside it.

**Shares add up to 100**, by giving what rounding lost to the parts that lost most. The exception is two
equal numbers that would get two different shares. Then each is rounded by itself, and the chart says
what that comes to: "Shares are rounded, and add up to 99%." A part that is not nothing is never written
as 0%, but as "<1%".

A number below zero is refused, since there is no slice for it. If every number is zero you see an empty
outline.

**What it misleads about.** People compare angles badly: 22% and 25% look the same. If the question is which
part is larger, use a `bar`. Two pies side by side do not show which whole is larger, because both are the
same size. And a pie says that its parts are all there is: do not give it percentages that overlap.

### Radial

For a few things that each have the same goal, such as the share of a target that every team has reached.

```toml
chart = { kind = "radial", x = "team", y = "done", max = 100, suffix = "%" }
```

```toml
[pane.chart]
kind = "radial"
x = "team"
y = "done"
max = 100
suffix = "%"
order = ["Payments", "Growth"]
labels = true
series.Growth = "violet"
```

`max` is the number that a full ring stands for, and you have to say it. A ring scaled to the largest
value among them would always look complete. With one row, its number is in the middle.

A value past `max` is a full ring with its true number, and a sentence says which: "Past a full ring,
which is 100%: Retail."

**What it misleads about.** An outer ring is longer than an inner one with the same value. It is how far
round they go that counts, and past four or five rings nobody can tell. A `bar` with a mark at the goal
says the same more plainly.

### Gauge

For one number that has a scale. The cell has to end in `scalar`, and there is no `x` and no `y`.

```toml
chart = { kind = "gauge", max = 100, suffix = "%" }
```

```toml
[pane.chart]
kind = "gauge"
max = 1000
y_title = "points"                          # under the number
marks = [
  { y = [0, 500], label = "Poor", color = "bad" },
  { y = [500, 800], label = "Fair", color = "yellow" },
  { y = [800, 1000], label = "Good", color = "good" },
  { y = 900, label = "Target" },
]
```

A mark with two numbers is a zone. The gauge takes the colour of the zone it is in and writes the zone's
name under the number, so give every zone a `label`. A mark with one number is a target. `min` moves the
start of the scale from zero. A mark that is wholly off the scale is refused. In a narrow pane a name with
no room beside the arc is left to the box and the table.

A number past either end is drawn at that end. The true number stays in the middle, and a sentence says
so: "130% is past the end of the scale."

**What it misleads about.** A gauge has no past: it cannot say whether 742 is on the way up or down. A
`metric` says how its number has changed since the reader last looked, in less room, and a `line` shows
all of it. And the zones are your opinion, drawn as if they were a fact.

### Histogram

For how a number is spread: how long requests take, how large orders are. It counts the rows of the
cell in ranges of `x`, so give it the rows themselves and do not group them first. It has no `y`.

```toml
chart = { kind = "histogram", x = "duration" }
```

```toml
[pane.chart]
kind = "histogram"
x = "duration"
bins = 30                                   # about this many ranges, 1 to 60
suffix = " ms"                              # goes with the scale; the counts are plain
y_title = "requests"
color = "violet"
labels = true
marks = [{ x = 500, label = "Promised" }]
```

The edges are numbers a person would choose, 0, 50, 100 and not 0, 47.3, 94.6, which is why `bins`
is *about* how many. A range has its first number and not its last: 50 is counted in "50 to 100".
Whole numbers never get a range of less than one. `fill` dresses the bars, as it does those of a
`column`.

**What it misleads about.** The shape depends on the ranges: too few hide a second hump, too many make
humps of nothing. Try two or three values of `bins` before you say what you see. The last range on
the right is easy to miss, and it is often the one that matters: the slowest requests are few.

### Waterfall

For how one total became another: what came in, what went out, and what was left.

```toml
chart = { kind = "waterfall", x = "step", y = "amount" }
```

Each row is a change, and a "Total" is added at the end. When some rows are totals already, name them:

```toml
[pane.chart]
kind = "waterfall"
x = "step"
y = "amount"
totals = ["Opening", "Closing"]
prefix = "$"
series.rise = "good"
series.fall = { color = "bad", label = "lost" }
series.total = "grey"
```

A rise is blue, a fall orange and a total grey, unless you say otherwise under those three names. Each
number is written on its bar with its sign, so that the colour is not the only thing that says which
way it went; `labels = false` leaves them out.

**The totals have to be right.** If the changes before "Closing" do not come to the number in its row,
the pane says so and draws nothing: `` `Closing` is 400, and the changes before it come to 450: this
waterfall does not add up ``. A change with no number is refused as well, because every total after it
would be wrong. A total with no number is worked out.

**What it misleads about.** The order of the steps is yours, and it decides which looks like the turning
point. And because the totals stand on zero, small changes between two large totals are thin: a `column`
of the changes alone shows them better.

### Scatter

For whether two numbers go together, with one point for each row. With a `size` it is a bubble chart.

```toml
chart = { kind = "scatter", x = "spend", y = "signups" }
```

```toml
[pane.chart]
kind = "scatter"
x = "spend"
y = "signups"
by = "channel"                              # a colour and a shape for each
size = "impressions"                        # the area of a point
name = "campaign"                           # who it is, in the box
x_title = "Spend"
y_title = "Sign-ups"
marks = [{ y = 5000, label = "Goal" }]
```

`x` holds numbers or dates. `name` draws nothing and is worth having: without it a reader can see that
a point is far from the others and not which one it is.

With `size`, the *area* of a point is the number and not its width, all points are circles with the
shape of their group in the middle, and the chart says what the largest stands for. A size below zero
is refused.

**What it misleads about.** Two numbers that rise together need not have anything to do with each other.
Points that lie on one another look like one, so a crowd looks smaller than it is. Neither axis has to
start at zero. And nobody reads an area well: use `size` for "large or small", and the box for how much.

### Heatmap

For finding when and where something is high, among more names than lines could show: orders by hour
and weekday, errors by day and service. `x` is the columns and `by` is the rows. The number is a
colour, from pale for a low one to full for a high one, and a key over the drawing has the lowest
number at one end and the highest at the other.

```toml
chart = { kind = "heatmap", x = "day", by = "pipeline", y = "late" }
```

There is one number for each pair, so the cell has to be grouped by both:
`group_by = { by = ["day", "pipeline"], … }`. Customised:

```toml
[pane.chart]
kind = "heatmap"
x = "day"
by = "pipeline"
y = "late"
order = ["orders_ingest", "orders_enrich"]   # these rows first, and the others after them
color = ["yellow", "red"]                    # from low to high
min = 0                                      # the palest colour is no hours late
max = 12                                     # the full one is at least twelve hours late
labels = true                                # the number in each cell, where there is room for it
decimals = 1
suffix = "h"
```

`order` says which names come first, among the rows and among the columns. The others follow in the
order of the cell, and columns that are numbers or dates run upward. A pair with no row is an outline
and not the palest colour, and the key says "no value" when there is one.

**What it misleads about.** An eye compares colours badly: it sees where the high cells are, and not
that one is twice another. There are five colours, so numbers that differ by less than a fifth of the
way from the lowest to the highest can look the same, and two that hardly differ can look unlike.
Write `labels = true` when the numbers matter, or draw bars. One very high number takes the full
colour for itself and leaves the rest pale; nothing hides it, so look at the key. And the colours run
from the lowest number and not from zero: set `min = 0` when pale should mean little. Nothing marks
where zero is between losses and gains.

### Calendar

For a year of days, one cell for each: which weeks were bad, and whether it is always on a Monday.
The colours are those of a heatmap.

```toml
chart = { kind = "calendar", x = "day", y = "errors" }
chart = { kind = "calendar", x = "day", y = "errors", color = "red", min = 0, max = 50 }
```

A column is a week, and it starts on a Monday. A line runs between the months. More than a year is
drawn as one strip for each, from January to December and one under the other, so that the same season
is in the same place; on a phone a strip is a few months. `x` needs a date in every row. A time is put
on its day in UTC, so two times on one day are two numbers for one cell and are refused: group by a
column that holds the day alone. A day with no row is an outline.

**What it misleads about.** The same as a heatmap. It also makes every weekend look like news: when
less happens on a Saturday, two pale rows run along the foot of it all year. And an outline does not
say why there is no number. If a day with no errors has no row, the chart cannot know that it was a
good day; have the cell say 0.

### Radar

For the shape of a few things that are scored alike: how two teams, two plans or two laptops compare
on the same five or six questions. A name in `x` is a spoke, and a series is a web over them.

```toml
chart = { kind = "radar", x = "skill", y = "score", by = "team" }
```

```toml
[pane.chart]
kind = "radar"
x = "skill"
y = "score"
by = "team"
order = ["speed", "quality", "uptime"]      # which spokes are next to each other
max = 5                                     # the rim is the best score there is, and not the best one here
legend = "bottom"
series.payments = ["violet", "magenta"]
series.growth = { color = "aqua", label = "Growth team" }
```

There is one scale for every spoke. It starts at zero in the middle and is written up the first one. A
radar needs three spokes: of one or two it says so, and a `bar` compares those. Where a series has no
number for a spoke, its web is open there: no edge is drawn past the gap or to the middle, because each
would be a number that nobody measured.

**What it misleads about.** The size of a web means nothing: twice the score is four times the area, and
another order of the spokes is another shape of the same numbers. All the numbers have to be in one unit,
since a spoke in dollars beside one in percent is only one of them drawn small. Two webs can be compared,
three with care, and past that a `bar` with `by` is easier to read.

### Funnel

For how many go on from one step to the next, and where most of them are lost.

```toml
chart = { kind = "funnel", x = "step", y = "people" }
```

```toml
[pane.chart]
kind = "funnel"
x = "step"
y = "people"
order = ["visit", "signup", "activate", "subscribe"]
color = ["violet", "orange"]                # from the first step to the last
format = "compact"
```

The steps are drawn in the order of the cell's rows and never by size, so sort the cell or write an
`order`. Beside each step are its number and its share of the first. Between two steps is the share of
the one that went on to the other: `↓ 59%`. A step can be larger than the one before it. It is drawn
wider and says more than 100%, which is worth looking into. `labels = false` leaves the names and takes
the numbers away.

**What it misleads about.** A funnel looks like the same people going down it. It is only that if the
cell counts them so: a day's visits and the same day's payments are two groups of people. A bar's
width is its number, and its area is not, so read the shares. And the largest drop is not always the
one to mend, because most of those who leave at the first step were never going to stay.

### Treemap

For what a whole is made of when there are too many parts for a `bar`: spend by campaign, cost by
table. The area of each tile is its number.

```toml
chart = { kind = "treemap", x = "campaign", y = "spend" }
```

`by` puts the tiles in groups, each in a colour of its own. There is one level of them.

```toml
[pane.chart]
kind = "treemap"
x = "campaign"
y = "spend"
by = "channel"
top = 20                                    # the twenty largest, and the rest of each group as "Other"
prefix = "$"
format = "compact"
legend = "right"
series.search = "violet"
series.partner = { color = "grey", label = "Partners" }
```

The largest is at the top left. A tile too narrow for its name has the beginning of it, and a small one
has none. The box and the table have every one. With an `order` the tiles come in that order whatever their sizes, so that each stays
near its place while the numbers change. Without a `by`, `series.<name>` colours one tile.

**What it misleads about.** Nobody reads an area well: a tile twice as large does not look it, and two of
different shapes are hard to compare at all. It shows which few are most of it, and for anything finer a
`bar` is better. A tile is also not there at all when its number is zero, which looks the same as a name
that the table never had.

### Sankey

For where things go: visitors from page to page, money from source to use, customers from one plan to
another. The cell has a row for each flow, with where it comes from, where it goes and how much it is.

| from | to | visitors |
|---|---|---|
| search | home | 4200 |
| home | pricing | 2900 |
| home | left | 2600 |
| … | | |

```toml
chart = { kind = "sankey", x = ["from", "to"], y = "visitors" }
```

The stages are found by following the names. `home` is reached in one row and left in another, so it
stands between `search` and `pricing`. A table with a column for each stage works as well, and there each
column is a stage:

```toml
[pane.chart]
kind = "sankey"
x = ["region", "plan", "segment"]           # in the order things flow
y = "revenue"
order = ["enterprise", "team"]              # these at the top of their stage
prefix = "$"
format = "compact"
series.enterprise = "violet"
series.starter = { color = "grey", label = "Starter (closed)" }
```

- **Point at a flow** to follow it: the others fade, and the box says how much of each end it is. Point at
  a name to see all that goes through it. The arrow keys go from name to name, with the flows that leave
  each one after it.
- **What goes in need not come out.** If 6,900 reach `home` and 6,600 leave it, the foot of its bar is
  hatched by the 300, and the box says that they stop there. Nothing is made up to make the two sides
  equal. A name with flows on one side only is a beginning or an end, and is not hatched.
- **A row that ends early** is a flow as far as it goes: with nothing in `segment`, it stops at its plan.
- **The names are put where few flows cross**, by which flows there are and not by how large they are.
  So new numbers move nothing. An `order` is kept as you wrote it, whatever crosses.

**Nothing may go in a circle.** If `pricing` leads back to `home` there is no first stage, and the pane
names the circle and draws nothing. Often the two columns are a before and an after, as in plans in
January and plans in June, with the same names in both. When some row goes from a name to itself, the
chart takes them for that and draws each name on both sides. When none does, give the second column names
of its own, with a step in the cell:

```toml
[[cell.step]]
derive = { name = "later", expr = "concat(after, ' after')" }
```

**What it misleads about.** A flow through three stages is drawn as two, and the picture cannot say which
of those who came from `search` are the ones who signed up: it knows how many came in and how many went
out. Wide flows catch the eye and crossings hide the thin ones, so point at the one you care about. And
where a name stands from top to bottom means nothing.

---

## How a chart looks

A chart with none of these words is finished as it is.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/chart-words-dark.png">
  <img src="images/chart-words.png" alt="Nine small charts, each with the word that was added to it as its title: a smooth curve, a stack of shares, a line from blue to magenta, columns that fade, hatched bars, the largest column standing out, a dashed end to a line, five bars and the rest in grey, and columns over a strip to zoom with.">
</picture>

### One word changes the look

| | |
|---|---|
| `curve = "smooth"` | a curve through every point. It never goes above or below the two points it is between, so it has no peak that the data does not have |
| `curve = "step"` | flat at each number, with the change halfway to the next: for a price, a limit or a number of staff |
| `fill = "gradient"` | strong at the number and paler at the axis |
| `fill = "hatched"`, `"dotted"` | stripes or dots of the colour, with an edge. For a series that is of another sort, such as a forecast |
| `dots = true`, `"last"` | a dot on each number, where there is room for them, or on the newest |
| `glow = true` | a soft light behind the line, most of all for a dark page. It is not printed |
| `highlight = "max"`, `"last"` | one column or bar at full strength and the others paler. In a stack the largest is the one that comes to the most |
| `color = ["blue", "violet"]` | from one colour to the next, along a line or up a column |
| `series.goal.dashed = true` | a line of dashes, for a goal or for last year |

```toml
chart = { kind = "line",   x = "day",  y = "signups", curve = "smooth", dots = true, glow = true, color = ["blue", "violet"] }
chart = { kind = "column", x = "week", y = "won",     fill = "gradient", provisional = true }
chart = { kind = "column", x = "week", y = "won",     highlight = "max", labels = true }
chart = { kind = "bar",    x = "team", y = "cost",    fill = "dotted",   color = "magenta" }
```

**What they mislead about.** A smooth curve suggests that somebody measured between the points. A
gradient and a glow say nothing about the data, so a chart with both, in two colours and with dots, has
four things that a reader may look for a meaning in. One or two are enough.

### A last row that is not finished

A week that is half over looks like a fall. `provisional = true` says so: the way to the last point is
dashed, or the last column is hatched with a dashed edge, and the box, the table and the screen reader
say "Provisional" with it. It is about the last row that is drawn, whatever that is, so leave it out of
a chart whose last row is finished, and use a `filter` in the cell when the row should not be there at
all.

### Colours

Write a name, or a hex colour.

| | |
|---|---|
| For series, in this order | `blue`, `orange`, `aqua`, `yellow`, `magenta`, `green`, `violet`, `red` |
| With a meaning | `accent` (the page's own colour), `good`, `bad`, `grey` (for what matters less) |
| Exact | `#rgb` or `#rrggbb` |

A name is two colours, one that suits a light page and one for a dark page. A hex colour is the same
on both, so look at it in both.

**You rarely need to choose.** A chart with one series wears the page's accent, or the pane's. With
more, each takes the next colour in the order above and keeps it while the page is open: `north` is
the same colour in every chart split by `region`, and filtering one region out does not repaint the
others. Two people who opened the page on different filters can see different colours. To make a
colour the same for everybody, list the names in `order` or give the series a colour.

**The order is there for a reason.** Each colour can be told from the ones next to it, with ordinary
sight and with the common kinds of colour blindness. Two that are further apart in the list may not
be. `good` and `bad` are green and red, which many people cannot tell apart, so never let the colour
be the only thing that says which is which.

`orange`, `aqua`, `yellow` and `magenta` are pale on a white page. That is one more reason for the
legend and the Table button.

Text is never written in a series' colour.

### Colours for the whole app

`palette` is the colours that series take, in that order, in every chart of the app:

```toml
[app.theme]
palette = ["violet", "aqua", "orange"]
```

It has one to eight: names from the first row of [Colours](#colours), or hex, none of them twice. After
yours come the page's own that you did not name, so a hex blue may have the page's `blue` after it: write
as many colours as your charts have series. The page's order was chosen so that each colour can be told
from the next, by a colour-blind reader too. Nobody has checked yours: look at them on a light page and
on a dark one.

---

## Movement and zooming

### The entrance

The first time a reader sees a chart, it arrives, in seven tenths of a second: bars grow from zero, a
line is uncovered from the left, cells open one after another. It happens once for each pane while the
page is open. New numbers are drawn at once and nothing slides from the old ones to the new, because
on the way it would show numbers that never were. Nothing moves for a reader whose system asks for less
motion, on paper, or in a tab that was opened in the background.

```toml
chart = { kind = "column", x = "month", y = "orders", animate = false }
```

**What it misleads about.** For half a second the bars are shorter than their numbers. On a wall
screen that is reloaded often, or in a page that is recorded, write `animate = false`.

### Zooming

For a long line or many columns that you also want to read closely. A strip under the plot shows every
row in small, and the window on it says which of them are drawn above.

```toml
chart = { kind = "line", x = "day", y = "revenue", brush = true }
chart = { kind = "column", x = "day", y = "revenue", brush = true, labels = true }
```

- **With a mouse or a finger.** Drag over the strip to choose a stretch. Drag the window to move it, or
  one of its edges. Press twice for every row again.
- **With the keyboard.** Tab reaches each edge, and the arrow keys move it by one row. Home and End take
  it as far as it goes, and Escape shows every row again.

The window stays on the dates it was put on while rows come and go around it. One that reaches the
newest row goes along with it: put it on the last week, and it is still on the last week tomorrow. It
is the reader's own, and is lost when they reload the page. Under 240 pixels wide there is no strip,
and every row is drawn. The Table button shows every row, zoomed or not.

**What it misleads about.** The value axis is fitted to what is in the window, so a quiet week can look
as wild as a bad one: read the axis, or set `max`, and `min` on a `line`. Two readers can be looking at
two stretches of one chart, and a printed page has the one that was chosen. And it is a closer look at
the rows the chart was sent, not a question for more of them: a line that was thinned to 1,000 points
has no more than those when it is zoomed.

---

## Every key

`kind` is required, and nearly every kind needs `x` and `y`. What else a kind must have, and what it
may have, is [below](#what-each-kind-takes). Everything else may be left out.

| key | what to write | left out | |
|---|---|---|---|
| `kind` | one of the [eighteen words](#what-each-kind-takes) | | which picture |
| `x` | a column; on a `sankey` a list of two or more | | what the values are laid out along |
| `y` | a column, or a list of up to 8 | | the numbers |
| `line` | a column, or a list, on a `combo` | | the numbers it draws as lines, over the columns of `y` |
| `by` | a column | one series | makes a series of each of its values: the rows of a `heatmap`, the groups of a `treemap` or a `scatter` |
| `size` | a column, on a `scatter` | one size | the area of each point |
| `name` | a column, on a `scatter` | none | what to call each point |
| `stack` | `true`, `"percent"` | `false` | [pile the series up](#stacks), as they are or as shares of 100% |
| `order` | a list of names | the order of the cell's rows | which name comes first, on the axis and among the series. Names you do not list follow |
| `top` | 1 to 50, on a `bar` or a `treemap`; 1 to 8, on a `pie` or a `donut` | no folding on a `bar`; 39 on a `treemap`; 5 on a `pie` or a `donut` | keep the largest, and add up the rest as "Other (n)", in grey when there is one series |
| `bins` | 1 to 60, on a `histogram` | what suits the number of rows | about how many ranges to count in |
| `totals` | a list of names, on a `waterfall` | a "Total" at the end | the rows that are totals and not changes |
| `provisional` | `true`, `false` | `false` | the last row is [not finished](#a-last-row-that-is-not-finished) |
| `min` | a number, on a `line`, a `scatter`, a `gauge`, a `heatmap` or a `calendar` | from the data; 0 on a `gauge` | how low the axis must at least reach. It is where a `gauge` starts, and the bottom of the colours of a `heatmap` or a `calendar` |
| `max` | a number | from the data | how high the axis must at least reach: the rim of a `radar`, the top of the colours of a `heatmap` or a `calendar`. A `radial` and a `gauge` need it: it is what a full one stands for |
| `marks` | a list, [below](#marks) | none | goals, moments and stretches of time |
| `x_title`, `y_title` | text | none | what the axes are called. On a `donut` and a `gauge`, `y_title` is written under the number in the middle |
| `format` | `"grouped"`, `"plain"`, `"compact"` | `"grouped"` | `15,418,974`, `15418974` or `15.4M`, as on a `metric` |
| `decimals` | 0 to 10 | what the number needs | how many digits after the point |
| `prefix`, `suffix` | text | none | written before and after each number: `"$"`, `" ms"` |
| `color` | a [colour](#colours), or a list of two to four | the page's accent | the colour of a chart with one series. A list runs from one colour to the next: along a line, from the foot of a bar to its end, from the first step of a `funnel` to the last, and from the low numbers to the high ones of a `heatmap` or a `calendar` |
| `series.<name>` | the same, or `{ color = …, label = …, fill = …, dashed = true }` | the next colour | one series: its colour, what to call it, and its own look. On a chart of parts it is one name of `x`: a slice, a ring, a tile |
| `curve` | `"linear"`, `"smooth"`, `"step"` | `"linear"` | [how a line goes](#one-word-changes-the-look) from one point to the next |
| `fill` | `"solid"`, `"gradient"`, `"hatched"`, `"dotted"` | `"solid"`, and `"gradient"` in an `area` that is not stacked | what a shape is filled with |
| `dots` | `true`, `"last"` | `false` | a dot on each point of a line, or on the newest |
| `highlight` | `"max"`, `"last"` | none | the largest column or bar stands out, or the last, and the others are paler |
| `glow` | `true`, `false` | `false` | a soft light behind a line |
| `legend` | `true`, `false`, `"top"`, `"right"`, `"bottom"` | shown when it says something | `true` lets the page choose the side |
| `grid`, `axes` | `true`, `false` | `true` | the faint lines; the scale and its words |
| `labels` | `true`, `false` | `false`; `true` on a `waterfall`, a `funnel`, a `treemap` and a `sankey` | write each number on its mark, or beside it. One with no room is written short, as `1.2M`, and one with no room for that is in the box and the table alone |
| `brush` | `true`, `false` | `false` | a strip under a `line`, an `area`, a `column` or a `combo` to [zoom with](#movement-and-zooming) |
| `animate` | `true`, `false` | `true` | whether the chart [arrives](#movement-and-zooming) or is simply there |

A key that is misspelt, or that does nothing to the kind you chose, is refused by `dagpane check`
with the word it thinks you meant.

**`min` and `max` never hide data.** They say how far the axis must *at least* reach. If the data
goes further, so does the axis. A `radial` and a `gauge` have a scale that ends where you say. A number
past it is drawn at the end, with its true value and a sentence that says so.

**With no `decimals`**, whole numbers are written whole, others with two places, and numbers under 1
with three digits. Numbers along the axis are shortened by themselves.

**Size and place are the pane's, not the chart's.** `layout = { columns = 6, height = 320 }` works
as on any pane ([CUSTOMISING §5c](CUSTOMISING.md#5c-how-the-page-looks)). Left out, a chart that runs
along something is as wide as the page (`line`, `area`, `combo`, `heatmap`, `calendar`, `sankey`), a
round one is a third of it (`pie`, `donut`, `radial`, `gauge`, `radar`), and the others are half. The
height is what the kind needs: more bars make a taller chart.

### Marks

A mark is something to compare the data with. It has exactly one of `y`, a level, or `x`, a moment or
a name. A pair is a stretch from the first to the second.

```toml
marks = [
  { y = 5000, label = "Goal" },                                # a level
  { y = [200, 400], label = "Normal", color = "good" },        # a range of levels
  { x = "2026-08-12", label = "Price change" },                # a moment
  { x = ["2026-08-20", "2026-08-22"], label = "Outage" },      # a stretch of time
]
```

A level is always in view: a goal above all the data makes the axis reach it. Dates in a mark are
text, in quotes. On a `bar` a level stands upright, since the numbers run sideways. A pair runs
upward, except of two names, which may be written either way round. On columns and bars, the same place
twice is the whole width of it.

### What each kind takes

Eighteen words draw the twenty: an `area` and a `column` are two each, with `stack` and without. Every
kind also takes `format`, `decimals`, `prefix`, `suffix` and `animate`.

<!-- The table is held equal to `rules()` in crates/app/src/chart.rs by a test. -->
<!-- kinds:begin -->

| kind | must have | may have |
|---|---|---|
| `line` | `x` `y` | `by` `order` `provisional` `min` `max` `marks` `x_title` `y_title` `color` `series` `curve` `dots` `glow` `legend` `grid` `axes` `labels` `brush` |
| `area` | `x` `y` | `by` `stack` `order` `provisional` `max` `marks` `x_title` `y_title` `color` `series` `curve` `fill` `dots` `glow` `legend` `grid` `axes` `labels` `brush` |
| `column` | `x` `y` | `by` `stack` `order` `provisional` `max` `marks` `x_title` `y_title` `color` `series` `fill` `highlight` `legend` `grid` `axes` `labels` `brush` |
| `bar` | `x` `y` | `by` `stack` `top` `order` `max` `marks` `x_title` `y_title` `color` `series` `fill` `highlight` `legend` `grid` `axes` `labels` |
| `combo` | `x` `y` `line` | `stack` `order` `provisional` `max` `marks` `x_title` `y_title` `series` `curve` `fill` `dots` `legend` `grid` `axes` `labels` `brush` |
| `pie` | `x` `y` | `top` `order` `series` `legend` `labels` |
| `donut` | `x` `y` | `top` `order` `y_title` `series` `legend` `labels` |
| `radial` | `x` `y` `max` | `order` `series` `legend` `labels` |
| `gauge` | `max` | `min` `marks` `y_title` `color` |
| `scatter` | `x` `y` | `by` `size` `name` `order` `min` `max` `marks` `x_title` `y_title` `color` `series` `legend` `grid` `axes` |
| `histogram` | `x` | `bins` `max` `marks` `x_title` `y_title` `color` `fill` `grid` `axes` `labels` |
| `waterfall` | `x` `y` | `totals` `max` `marks` `x_title` `y_title` `series` `grid` `axes` `labels` |
| `heatmap` | `x` `by` `y` | `order` `min` `max` `color` `legend` `axes` `labels` |
| `calendar` | `x` `y` | `min` `max` `color` `legend` `axes` |
| `radar` | `x` `y` | `by` `order` `max` `color` `series` `legend` `grid` `axes` |
| `funnel` | `x` `y` | `order` `color` `labels` |
| `treemap` | `x` `y` | `by` `top` `order` `series` `legend` `labels` |
| `sankey` | `x` `y` | `order` `series` `labels` |

<!-- kinds:end -->

---

## Limits

A chart is for reading, and there is a point past which more marks say less. Whatever is not drawn is
said in a sentence under the chart.

| kind | `x` is | most rows | past that | zero | below zero |
|---|---|---|---|---|---|
| `line` | numbers or dates on a scale, or names | 1,000 | thinned on a scale, keeping the highest and the lowest of every step, so that no peak is lost; the first 1,000 of names | only if the data or `min` reaches it | drawn |
| `area` | numbers or dates on a scale, or names | 1,000 | as a `line`; a stack keeps the peaks of its total too | always shown | drawn; a stack is refused |
| `column` | numbers or dates on a scale, or names | 200 | the end of a scale, so the newest dates; the first of names | always shown | drawn; refused in shares |
| `bar` | names | 50 | the first, or the largest with `top` | always shown | drawn; refused in shares |
| `combo` | as a `column` | 200 | as a `column` | always shown | drawn; its columns are refused in shares |
| `pie`, `donut` | names | 5, or `top` | the smallest are added up as "Other (n)" | | refused |
| `radial` | names | 8 | the first | the start of each ring | refused |
| `gauge` | nothing: it draws one number | 1 | refused: end the cell with `scalar` | the start, unless `min` moves it | drawn at the start, unless `min` is lower |
| `scatter` | numbers or dates | 1,000 points | one in every so many, evenly through the rows of the cell | only if the data or `min` reaches it | drawn; a `size` is refused |
| `histogram` | numbers, which it counts | any number of rows, in 60 ranges | | always shown | counted |
| `waterfall` | names | 40 | refused, because the sums would be wrong | always shown | drawn |
| `heatmap` | names; numbers and dates run upward | 366, by 60 rows of cells | the end of a scale, so the newest dates; the first of names | a colour like any other | drawn, in the paler colours |
| `calendar` | dates | 731 days | the newest | a colour like any other | drawn, in the paler colours |
| `radar` | names | 12 | the first | the middle | refused |
| `funnel` | names, in the order of the steps | 20 | refused: a step left out would be a step nobody lost | a step with no width | refused |
| `treemap` | names | 39, or `top` | the smallest are added up as "Other (n)" | no tile, and a line in the table | refused |
| `sankey` | names, in two or more columns | 60 flows, and 30 names in one stage | refused: part of it would be a different answer | left out | refused |

At most eight series are drawn, and in a `heatmap` 60: the first that have a number in the rows drawn,
and not the largest, because which are largest can change with every refresh. A stack draws them all,
because a total with a part left out is wrong: the seven that come to the most in the whole cell, and
the rest added up as "Other (n)". A list of more than eight columns in `y` is refused.

"Other (n)" always stands for two or more. With `top = 5` and six rows, there are six bars.

These are the sentences:

- `Drawn from 666 of 86,400 points, every peak kept.`
- `The newest 200 of 1340.`, or for numbers `The last 200 of 1340.`
- `The first 50 of 1340.`
- `8 of 23 series.`
- `675 of 86,400 points, one in every 128.`

If you meet one of them often, the cell is the place to do something about it: group by week instead
of by day, or keep the rows that matter with a `filter` or a `limit`.

---

## Awkward data

| the data has | the chart does |
|---|---|
| a missing number | leaves a gap. It is never drawn as zero, and a line does not cross it. The table shows "—". Only a thinned line can pass over a gap, when it has more of them than there is room for: the narrowest go first |
| a missing `x` | leaves the row out and says how many: ``3 rows with no `day` left out.`` |
| a missing name in `by` | calls that series "—" |
| a day with no row at all | joins the days on each side of it, spaced by time. So it is for each series: two sensors read in turn are two lines |
| numbers below zero | hangs the bars from a visible zero line |
| one row | draws a dot, or one bar |
| no rows, or rows with no number in them | says "No rows to draw." or "No numbers to draw." and keeps its height, so that filtering does not move the page |
| the same number in every row | widens the axis around it |
| dates out of order | sorts them |
| a column of a CSV or JSON file with nothing in it yet | is refused, because a column with no values is read as text. Say what each column of the source is ([CUSTOMISING §3h](CUSTOMISING.md#3h-columns-a-source-declares)), all of them and not only the empty one |
| whole numbers past 9,007,199,254,740,992 | draws them, and may be out in the last digit, which a browser cannot hold. An id is a name: give it to `x` as text |
| a name one slip of the finger from what you wrote in `order` or under `series` | says so: ``No series named `nroth` — did you mean `north`?`` Nothing is said of a name that is only not there, as when a control has filtered it out |
| no place for a mark's `x`: a name that is not there, or a date before the first or after the last | leaves the mark out and says so: ``The mark `Price change` is not on this axis.`` |
| a long name | shortens it with "…", and leaves some out under a column where they would touch. The whole name is in the box and in the table |

---

## When a chart is refused

`dagpane check` reads the manifest and the columns, and refuses what cannot be drawn, naming the
pane. The mistakes it meets most:

| written | said |
|---|---|
| `kind = "lien"` | `` `lien` is not one of `line`, `area`, … — did you mean `line`? `` |
| `y = "revenu"` | `` no column `revenu` — did you mean `revenue`?; the table here has `week`, `region`, `revenue` `` |
| a `bar` with `x` and `y` the wrong way round | `` column `region` is text, and a chart draws numbers. `x` is what is compared and `y` is the number, whichever way the bars point: `x = "region", y = "revenue"` `` |
| `min = 3` on a `column` | `` a `column` starts at zero, because its length is the number, so it has no `min`; a `line` may start anywhere `` |
| `title` under `[pane.chart]` | `` a chart has no `title`: it is the pane's, and goes above `[pane.chart]` `` |
| `color` on a chart with several series | `` `color` paints a chart with one series, and this one has several: give each its own, as in `series.north = "blue"` `` |

Some things only the rows can show, and rows change while the page is open. Then the pane says what is
wrong, in place of the chart, and the rest of the page goes on:

| the rows | said |
|---|---|
| two for one place | `` two rows for `north`: a chart draws one number for each. Group the cell first: `group_by = { by = ["region"], … }` `` |
| two for one place and one series | `` two rows for `2026-08-07` and `north`: a chart draws one number for each. Group the cell first: `group_by = { by = ["day", "region"], … }` `` |
| one moment, written in two ways | `` `2026-08` and `2026-08-01` are the same moment, and a chart draws one number for each: write the dates in one way `` |
| dates, and one that is not | `` column `day` holds dates, and in row 12 `n/a`, which is not one (a date is 2026-11-09, 2026-11 or 2026-11-09T12:00:00Z) `` |

Rows are counted from 0. `dagpane check` does not see these, because it does not draw the page: open
it once before you hand it on.

---

## Credits

These charts are in the spirit of [evilcharts](https://evilcharts.com) (MIT, © 2026 Gurbinder). Also
looked at: Recharts and shadcn/ui (MIT), Apache ECharts and Apache Superset (Apache-2.0), and the
public documents of Grafana (AGPL-3.0, documents only), Metabase, Looker and Power BI. No code, name
or asset was taken from any of them. The charts are written in this repository, and why they are is
in [ADR-0017](adr/0017-twenty-charts-and-no-chart-language.md).
