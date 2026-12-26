// The browser of `reconnect.mjs` and `charts.mjs`: started, spoken to, and never waited for once it is
// not there to answer.
import { spawn } from "node:child_process";

// The first start on a machine that has just compiled everything reads all of Chromium off a busy
// disk: 12 seconds on a CI runner once, and more than 20 the next time. It is only waited out when it
// fails, and a browser that has stopped is not waited for.
const PATIENCE_MS = 90_000;

// `listening` is asked again and again for where the debug port is, and answers nothing until it is
// open. Gives the process at once, and `opened`, which waits for that answer.
export function chromium(path, args, listening) {
  const browser = spawn(path, ["--headless=new", "--no-sandbox", "--disable-gpu",
    "--disable-dev-shm-usage", ...args], { stdio: ["ignore", "ignore", "pipe"] });
  let failed = null, said = "";
  browser.on("error", (e) => { failed = e; });
  browser.stderr.on("data", (d) => { said = (said + d).slice(-2000); });
  const opened = async () => {
    const until = Date.now() + PATIENCE_MS;
    for (;;) {
      const at = await listening();
      if (at) return at;
      if (failed) throw failed;
      const stopped = browser.exitCode ?? browser.signalCode;
      const why = stopped !== null ? `chromium stopped (${stopped}) instead of opening its debug port`
        : Date.now() > until ? `chromium had not opened its debug port after ${PATIENCE_MS / 1000}s` : null;
      if (why) throw new Error(why + (said.trim() ? ". It said: " + said.trim() : ", and said nothing"));
      await new Promise((r) => setTimeout(r, 100));
    }
  };
  return { browser, opened };
}

// A child that a signal ended has no exit code, so asking for that alone would wait for it forever.
export const running = (child) => child.exitCode === null && child.signalCode === null;

// The connection to DevTools at `url`: `call`, which rejects once it is closed as well as when the
// answer is an error, `heard` for what is said unasked, and `close`. Calls go to `call.session`.
export async function devtools(url, heard) {
  const ws = new WebSocket(url), waiting = new Map();
  let nextId = 0, gone = null;
  ws.addEventListener("message", (e) => {
    const m = JSON.parse(e.data), one = waiting.get(m.id);
    if (!one) return heard(m);
    waiting.delete(m.id);
    if (m.error) one.reject(new Error(`${one.method}: ${m.error.message}`));
    else one.resolve(m.result);
  });
  await new Promise((resolve, reject) => {
    const lost = () => {
      gone = new Error("the connection to chromium is closed");
      for (const { reject } of waiting.values()) reject(gone);
      waiting.clear();
      reject(gone);
    };
    ws.addEventListener("open", resolve, { once: true });
    // One that never opened is an error and no close to an early Node 22, up to 22.12 at least.
    ws.addEventListener("error", lost);
    ws.addEventListener("close", lost);
  });
  const call = (method, params = {}) => new Promise((resolve, reject) => {
    if (gone) return reject(gone);
    const id = ++nextId, { session } = call;
    waiting.set(id, { method, resolve, reject });
    ws.send(JSON.stringify({ id, method, params, ...(session ? { sessionId: session } : {}) }));
  });
  return { call, close: () => ws.close() };
}
