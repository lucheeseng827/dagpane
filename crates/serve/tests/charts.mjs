// Do the charts draw, and can they be read, in a real browser?
//
// `charts_unit.mjs` holds the arithmetic under them. This is the rest: a real server over real
// files, and the page it serves in Chromium — what is on the screen, what a keyboard and a
// screen reader get, and what is left of a reader's place when the numbers change under them.
//
// Every file in `charts/` is one family of charts and is found by being there. Its default
// export is called with `t`, below, and says what it found with `t.check`.
//
// Driven like `reconnect.mjs`: the DevTools Protocol from bare Node, and no npm dependency.
//
//   node crates/serve/tests/charts.mjs <path-to-dagpane> [chrome]

import { spawn } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import { chromium, devtools, running } from "./chromium.mjs";

const DAGPANE = process.argv[2];
const CHROME = process.argv[3] ?? process.env.DAGPANE_CHROME ?? "/opt/pw-browsers/chromium";
if (!DAGPANE) {
  console.error("usage: node charts.mjs <path-to-dagpane> [chrome]");
  process.exit(2);
}

// One that is free now, and the same one for the whole run: the page has to find the server again
// after it was stopped.
const APP_PORT = await new Promise((done) => {
  const held = createServer().listen(0, "127.0.0.1", () => {
    const { port } = held.address();
    held.close(() => done(port));
  });
});
const URL_OF_APP = `http://127.0.0.1:${APP_PORT}/`;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let failures = 0;

// ── the server ───────────────────────────────────────────────────────────────────────────

const dir = mkdtempSync(join(tmpdir(), "dagpane-charts-"));
let server = null;

const answers = () => fetch(URL_OF_APP).then((r) => r.ok, () => false);

async function start() {
  let said = "";
  server = spawn(DAGPANE, ["run", join(dir, "app.toml"), "--port", String(APP_PORT)],
    { stdio: ["ignore", "ignore", "pipe"] });
  server.stderr.on("data", (d) => { said += d; });
  let failed = null;
  server.on("error", (e) => { failed = e; });
  for (let i = 0; i < 200; i++) {
    if (failed) { server = null; throw failed; }
    if (!running(server)) throw new Error("the server stopped instead of serving: " + said);
    if (await answers()) return;
    await sleep(50);
  }
  throw new Error("the server never began serving");
}

async function stop() {
  if (!server) return;
  const dead = new Promise((r) => server.once("exit", r));
  if (running(server)) {
    server.kill("SIGKILL");
    await dead;
  }
  server = null;
}

// ── the browser ──────────────────────────────────────────────────────────────────────────

// On a port of its own choosing, which it writes down in its profile: a browser left over from
// another run can never be the one that answers.
const profile = join(dir, "browser");
const { browser, opened } = chromium(CHROME,
  ["--remote-debugging-port=0", `--user-data-dir=${profile}`, "--lang=en-US", "about:blank"], () => {
    try { return /^(\d+)\n(\S+)/.exec(readFileSync(join(profile, "DevToolsActivePort"), "utf8")); }
    catch { return null; /* not written yet */ }
  });

let tools = null;
const call = (...what) => tools.call(...what);
const faults = [];           // exceptions nobody caught, and what the page wrote to its console

async function connect() {
  const at = await opened();
  tools = await devtools(`ws://127.0.0.1:${at[1]}${at[2]}`, (m) => {
    if (m.method === "Runtime.exceptionThrown") {
      const d = m.params.exceptionDetails;
      faults.push((d.exception && d.exception.description) || d.text);
    }
    if (m.method === "Runtime.consoleAPICalled" && m.params.type === "error") {
      faults.push(m.params.args.map((a) => a.description || a.value).join(" "));
    }
  });
  const { targetId } = await call("Target.createTarget", { url: "about:blank" });
  tools.call.session = (await call("Target.attachToTarget", { targetId, flatten: true })).sessionId;
  await call("Page.enable");
  await call("Runtime.enable");
}

// ── what a file in `charts/` is given ────────────────────────────────────────────────────

const KEYS = { ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40, Home: 36, End: 35, Escape: 27,
               Tab: 9, Enter: 13, Space: 32 };

const t = {
  faults,
  sleep,
  call,                      // DevTools itself, for what is not below
  stop,
  start,

  // Say whether something held, and what was there instead when it did not.
  check(what, holds, found) {
    if (holds) return console.log(`  ok   ${what}`);
    failures += 1;
    console.log(`  FAIL ${what}\n       ${typeof found === "string" ? found : JSON.stringify(found)}`);
  },

  // A file the app reads. Written again, it is a source with new rows.
  write(name, text) { writeFileSync(join(dir, name), text); },

  // Serve these files, `app.toml` among them, in place of whatever was served before.
  async serve(files) {
    await stop();
    for (const [name, text] of Object.entries(files)) t.write(name, text);
    await start();
  },

  // The page as a browser of this size and scheme opens it, once everything on it is drawn. Its
  // reader has asked for less motion unless `motion` is said, so that a drawing is at once where it
  // is going to be.
  async open({ width = 1280, height = 900, scheme = "light", motion = false } = {}) {
    faults.length = 0;
    await call("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 1, mobile: false });
    await call("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: scheme },
      { name: "prefers-reduced-motion", value: motion ? "no-preference" : "reduce" }] });
    await call("Page.navigate", { url: "about:blank" });
    await call("Page.navigate", { url: URL_OF_APP });
    await t.until("typeof painted === 'boolean' && painted", "the page is drawn");
    await t.settle();
  },

  // Two frames: a chart whose size has changed is drawn again in the next one.
  settle: () => t.read("new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(() => r(true))))"),

  // The value of an expression in the page. The page is one script, so its functions are there.
  async read(expression) {
    const r = await call("Runtime.evaluate", { expression, returnByValue: true, awaitPromise: true });
    if (r.exceptionDetails) {
      const d = r.exceptionDetails;
      throw new Error(((d.exception && d.exception.description) || d.text) + "\n  in " + expression);
    }
    return r.result.value;
  },

  // Wait for an expression to hold. One that throws does not hold yet: the page may be loading.
  async until(expression, what, ms = 30000) {
    const deadline = Date.now() + ms;
    let threw = "";
    while (Date.now() < deadline) {
      try { if (await t.read(expression)) return; threw = ""; } catch (e) { threw = " " + e.message; }
      await sleep(50);
    }
    throw new Error(`${what}: not within ${ms} ms: ${expression}${threw}`);
  },

  async press(...names) {
    for (const key of names) {
      // With the text a real one has, which is what presses a button that has the keyboard.
      const text = { Enter: "\r", Space: " " }[key];
      for (const type of [text ? "keyDown" : "rawKeyDown", "keyUp"]) {
        await call("Input.dispatchKeyEvent", { type, text, key: key === "Space" ? " " : key, code: key, windowsVirtualKeyCode: KEYS[key] });
      }
    }
  },

  point: (x, y) => call("Input.dispatchMouseEvent", { type: "mouseMoved", x, y }),
  // A press and a release where the pointer is taken to.
  async click(x, y) {
    await t.point(x, y);
    for (const type of ["mousePressed", "mouseReleased"]) {
      await call("Input.dispatchMouseEvent", { type, x, y, button: "left", clickCount: 1 });
    }
  },
  print: () => call("Page.printToPDF", { printBackground: true }),
};

try {
  await connect();
  const asked = process.argv.slice(4);
  const here = fileURLToPath(new URL("./charts/", import.meta.url));
  for (const name of readdirSync(here).filter((f) => f.endsWith(".mjs")).sort()) {
    if (asked.length && !asked.includes(name)) continue;
    console.log(`\n${name}`);
    const { default: family } = await import(join(here, name));
    try {
      await family(t);
    } catch (e) {
      failures += 1;
      console.log(`  FAIL ${name} stopped\n       ${e.message}`);
      if (faults.length) console.log("       the page said: " + faults.join("\n       "));
    }
  }
} catch (e) {
  failures += 1;
  console.log(`  FAIL the test itself\n       ${e.message}`);
} finally {
  if (browser.pid && running(browser)) {
    const gone = new Promise((r) => browser.once("exit", r));
    // Asked and not killed, so that it takes its children with it: they write to its profile too.
    if (tools) {
      tools.call.session = undefined;
      call("Browser.close").catch(() => {});
    } else {
      browser.kill();
    }
    await Promise.race([gone, sleep(5000)]);
    browser.kill("SIGKILL");
  }
  await stop();
  try {
    rmSync(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
  } catch (e) {
    // A file that will not go is not a chart that is wrong.
    console.log(`(left behind: ${dir}: ${e.message})`);
  }
}

console.log(failures ? `\n${failures} check(s) failed` : "\nall checks passed");
process.exit(failures ? 1 : 0);
