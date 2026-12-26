# ADR-0017: twenty charts from one small table, and no chart language

**Status:** accepted. Replaces part of ADR-0007: that the runtime draws five things, and that a sixth
drawing is a script's.

## Context

ADR-0007 closed the built-in panes at five: text, a metric, a table, bars and a line. It gave a
reason that still holds. A sixth meant editing five places in two crates and shipping a new binary,
and a drawing should not cost that, so a `custom` pane hands the rows to a JavaScript function that
the app brings.

For whoever wanted a treemap of their own that was the right answer. For whoever wanted *the chart I
had in my spreadsheet* it was not one. The five could not put two lines on one chart, name an axis,
or give a colour to a region. The next step up was to write a renderer, with its own scales, dates,
gaps, legend and dark mode, and most people who can write a dashboard in TOML will not. The files they
wrote instead repeated one another, and few of them had a keyboard, a table or a print layout.

So the question was not whether a sixth drawing belongs here. It was where to stop once one does. The
options were:

1. **Embed a charting library.** Every chart there is, in a page that is then mostly a library, with
   an options object that nobody here can check, and errors that appear in a browser and not in
   `dagpane check`.
2. **A grammar of graphics**: marks, encodings, scales, layers. It can say anything. It is a language
   to learn, most of what can be said in it is not a chart anybody would read, and a mistake in it is
   an odd picture instead of a sentence.
3. **A closed list of familiar kinds**, all written in the same few words over the same small table.

## Decision

### 1. One pane, `chart`, and a closed list of kinds

Eighteen words draw the twenty charts people know from spreadsheets and BI tools: an `area` and a
`column` are two each, with `stack` and without, and a bubble chart is a `scatter` with `size`.

**A chart is a kind here if it can be drawn from one small table, in about a hundred lines of the
page.** All but the sankey are. That one takes a hundred and sixty, and four hundred more in the engine to
lay it out. It is here because people ask for it by name, and it is as far as the line goes. What cannot
is a `custom` renderer, as before: maps, 3D, candlesticks, a drawing of one company's own. The
line is about what the runtime has to carry for every app, whether it uses charts or not, and it is
meant to be used to say no.

### 2. Every kind is the same small table, in the same words

`x` is what the values are laid out along, `y` is the numbers, `by` splits them into series. They
mean that in every kind. Changing only the word `kind` changes the picture and leaves a manifest that
works, or one that `dagpane check` refuses with the reason.

The alternative was a vocabulary for each family: `name` and `value` for a pie, `from` and `to` for a
sankey. Each reads better alone. Together they mean that trying a column instead of a pie is a
rewrite, and trying is what people do with charts.

### 3. The engine shapes the numbers, and the page draws them

What a chart shows is decided in Rust: which rows, in what order, which are left out, what is added
up as "Other", what is an error. The page gets a small table of numbers and the pane's options, and
makes shapes. So the part that can be *wrong* is tested without a browser, is the same in the
WebAssembly build, and is digested like every other view: a chart whose numbers did not move is absent
from the patch (section 5 of `ARCHITECTURE.md`).

The options ride the pane, once, in the opening frame. A patch carries numbers and nothing else.

Numbers are rounded before they are sent, to the digits the chart writes or to a thousandth of its
height, whichever is finer. A change too small to see sends nothing, and a page, an embedded one
included, is told no more than its text and its picture need. That can be a digit or two more than the
text has, so it is not a way to keep a number from a reader, and `docs/CHARTS.md` says so.

### 4. One table of rules, and one check, asked twice

What each kind must have, may have, and does with too many rows is one table in the code. The check,
its sentences and the table in `docs/CHARTS.md` all come from it or are held to it by a test. The
compiler runs the check against the columns it worked out, and the pane runs it again on the table it
is handed, so a mistake is said in the same words whenever it is found.

A key that does nothing to a kind is refused, not ignored.

### 5. A chart says what it does not show, or does not draw

Three rules follow from this project's habit of not showing a number that is not true:

* **Too many rows are cut down, and a sentence under the chart says how.** A line is thinned so that
  every peak survives. Where a part would be a different answer, as in a waterfall, the chart is
  refused instead.
* **Two rows for one place are an error.** Taking the last, or adding them, would be a guess.
* **A missing number is a gap.** It is not zero, and a line does not cross it. A line that had to be
  thinned and has more gaps than points keeps the widest of them.

No key turns a safeguard off. A bar starts at zero, and nothing in the manifest says otherwise. `min` and `max` widen an axis and never cut the data. There is no second y axis.

### 6. Colours are names, and there are eight

An author writes `blue`, and gets a blue for each theme. The eight were chosen, and are tested, so that
neighbours in the list can be told apart by people who do not see red and green as others do. A hex
colour is allowed; nothing else is, for the reason `look.rs` gives: a stylesheet value that took any
string would take a `url(…)`.

Eight cannot be told apart in every pair, and four are pale on white. That is why a chart with several
series has a legend unless its author says otherwise, and why every chart has the Table button, which
has no key to turn it off.

### 7. No library, no build step, still one page

The drawings are plain JavaScript in `crates/serve/src/charts/`, one file for each family, joined to
the page, without their comments, when the crate is compiled. What is served is still one document with
one script in it that requests nothing. The files are separate so that one can be read without the
others; nobody has to run a bundler to change one.

### 8. The words are fixed before the drawings are

Words in a manifest are for ever and drawings are not. So every kind and key was settled, parsed and
checked together, while only `line`, `column` and `bar` could be drawn, and the others were refused by
name until they could. The alternative was to let words in one at a time as their drawings were ready,
and find at the fifteenth that the third should have been called something else. Drawing the rest
changed no word. A kind that is proposed later goes the same way: its words first, against the table.

## How it is checked

* `crates/app/src/chart/tests.rs` and `crates/app/tests/chart*.rs`: each kind takes exactly the keys
  `docs/CHARTS.md` lists, and every sample in it is drawn; what is refused, and in which words; gaps,
  order and limits; that an app with no chart in it sends the bytes it always sent.
* `crates/wasm/tests/same.rs`: one pane of every kind sends the same bytes on amd64, on arm64 and in
  WebAssembly.
* `crates/serve/tests/palette.rs`: reads the colours out of the page and measures them, in both themes.
* `crates/serve/tests/charts_unit.mjs` and `charts.mjs`: the arithmetic of the drawings in Node, and the
  drawings themselves in a real browser, with a keyboard, on a narrow screen and on paper.

Pictures are not compared with pictures. Such a test fails when a font changes and passes when a chart
misleads.

## Consequences

* **The words cannot be changed.** `x`, `y`, `by` and the eighteen kinds are in people's manifests from
  the first release that has them.
* **Every app carries the drawings**, whether it has a chart or not, since there is one page. They are
  half of it: 120 KB of 257, and 38 of 73 when a proxy compresses it. A test holds the chart files under
  a fixed size, so that growing them is a decision and not a drift.
* **A row can break a chart that worked.** One duplicate, and a good chart is a sentence at midday. The
  sentence names the place and the fix. It will annoy people, and a chart that quietly drew one of the
  two would be worse.
* **`bar` and `line` panes stay as they are.** Their keys and what they send have not changed, and a
  manifest that uses them needs no edit.
* **A program that matches on `PaneKind`, `View` or `ManifestError` needs an arm more.**
* **There are two ways to a drawing, and a rule for which.** Before writing a renderer, look for the kind.
  Before asking for a kind, ask whether it fits one small table.

If section 1 is reversed, the list grows one reasonable request at a time until it is option 2 with
worse grammar. If section 3 is, a number can be right in a test and wrong on the page.

### What is not built

* **`dagpane check` does not see the rows.** It opens no session, so a duplicate shows on the page and
  not in the check. Having it open one would help every kind of pane.
* **Only new points on the wire.** A chart is sent whole when it changes: at the most, a thousand rows
  of eight series, or the 366 by 60 cells of a heatmap.
* **Dates put into weeks or months.** The table comes from the cell, and the engine has no verb for it.
* **The page's drawing helpers, offered to custom renderers.**
