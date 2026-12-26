// Starts Chromium many times and records what it does while the first request waits.
import { spawn, execSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, existsSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";

const [browser, rounds = "20", slow = "2500"] = process.argv.slice(2);
const windows = process.platform === "win32";
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const variants = {
  plain: [],
  "network in the browser process": ["--enable-features=NetworkServiceInProcess2"],
  "no network sandbox": ["--disable-features=NetworkServiceSandbox"],
  "no gpu": ["--disable-gpu"],
};

async function round(flags) {
  const profile = mkdtempSync(join(tmpdir(), "nav-"));
  const trace = join(profile, "trace.json");
  const started = Date.now();
  const now = () => Date.now() - started;
  const child = spawn(browser, [
    `--user-data-dir=${profile}`, "--remote-debugging-address=127.0.0.1", "--remote-debugging-port=0",
    "--no-first-run", "--no-default-browser-check", "--disable-background-networking",
    "--disable-component-update", "--disable-sync", "--disable-extensions", "--site-per-process",
    "--password-store=basic", "--disk-cache-size=33554432", "--headless=new",
    "--enable-logging=stderr", "--trace-startup=startup,browser,navigation,toplevel,net,loading,ServiceManager,sandbox,base",
    `--trace-startup-file=${trace}`, "--trace-startup-format=json", "--trace-startup-duration=0",
    ...(windows ? [] : ["--no-sandbox"]), ...flags, "about:blank",
  ], { stdio: ["ignore", "ignore", "pipe"] });
  const messages = [];
  child.stderr.on("data", (data) => messages.push(`${now()} ${String(data).trim().slice(0, 600)}`));
  let endpoint;
  while (!endpoint) {
    if (now() > 120000) break;
    try {
      const [port, path] = readFileSync(join(profile, "DevToolsActivePort"), "utf8").split("\n");
      if (path) endpoint = `ws://127.0.0.1:${port}${path}`;
    } catch {}
    if (!endpoint) await sleep(20);
  }
  const result = { launch: now(), ready: null, processes: [] };
  if (endpoint) {
    const socket = new WebSocket(endpoint);
    await new Promise((done, fail) => { socket.onopen = done; socket.onerror = fail; });
    let next = 0;
    const waiting = new Map();
    socket.onmessage = ({ data }) => { const m = JSON.parse(data); waiting.get(m.id)?.(m.result ?? m.error); };
    const call = (method, params = {}) => new Promise((done) => {
      waiting.set(++next, done);
      socket.send(JSON.stringify({ id: next, method, params }));
    });
    const asked = now();
    const cookies = call("Storage.getCookies").then(() => { result.ready = now() - asked; });
    const seen = new Set();
    while (result.ready === null && now() < 120000) {
      const info = await Promise.race([call("SystemInfo.getProcessInfo"), sleep(1000)]);
      for (const { type, id } of info?.processInfo ?? []) {
        if (!seen.has(id)) { seen.add(id); result.processes.push(`${now() - asked} ${type}`); }
      }
      await Promise.race([cookies, sleep(100)]);
    }
    const exited = new Promise((done) => child.once("exit", done));
    call("Browser.close");
    await Promise.race([exited, sleep(15000)]);
  }
  child.kill();
  if (result.launch + (result.ready ?? 120000) > Number(slow)) {
    result.detail = [...messages.slice(0, 25), ...longest(trace)];
  }
  await sleep(100);
  try { rmSync(profile, { recursive: true, force: true, maxRetries: 5 }); } catch {}
  return result;
}

// The longest pieces of work in the browser's own trace.
function longest(path) {
  if (!existsSync(path)) return ["no trace"];
  let events;
  try { events = JSON.parse(readFileSync(path, "utf8")).traceEvents; } catch (e) { return [`trace not readable: ${e.message}`]; }
  const names = {};
  for (const e of events) if (e.ph === "M" && e.args?.name) names[`${e.name}${e.pid}/${e.name === "thread_name" ? e.tid : ""}`] = e.args.name;
  const first = events.filter((e) => e.ts > 0).reduce((low, e) => Math.min(low, e.ts), Infinity);
  const open = {};
  const pieces = [];
  for (const e of events) {
    if (e.ph === "X") pieces.push({ ...e, dur: e.dur ?? 0 });
    const key = `${e.pid} ${e.cat} ${e.name} ${JSON.stringify(e.id ?? e.id2 ?? "")}`;
    if (e.ph === "b" || e.ph === "S") open[key] = e;
    if ((e.ph === "e" || e.ph === "F") && open[key]) pieces.push({ ...open[key], dur: e.ts - open[key].ts, end: e });
  }
  return pieces.filter((e) => e.dur > 250000).sort((a, b) => b.dur - a.dur).slice(0, 45).sort((a, b) => a.ts - b.ts)
    .map((e) => `${Math.round((e.ts - first) / 1000)} +${Math.round(e.dur / 1000)} ms ${names[`process_name${e.pid}/`] ?? e.pid} / ${names[`thread_name${e.pid}/${e.tid}`] ?? e.tid}: ${e.name} ${JSON.stringify(e.args ?? {}).slice(0, 260)}`);
}

if (windows) {
  for (const command of ["powershell -NoProfile -Command \"Get-MpComputerStatus | Format-List AMServiceEnabled,RealTimeProtectionEnabled,AntivirusEnabled\""]) {
    try { console.log(execSync(command).toString().trim()); } catch (e) { console.log(String(e.message)); }
  }
}
const all = {};
for (let i = 0; i < Number(rounds); i++) {
  for (const [name, flags] of Object.entries(variants)) {
    const { detail, ...line } = await round(flags);
    console.log(i, name, JSON.stringify(line));
    for (const d of detail ?? []) console.log("     ", d);
    (all[name] ??= []).push(line.ready ?? 120000);
  }
}
for (const [name, times] of Object.entries(all)) {
  times.sort((a, b) => a - b);
  console.log("SUMMARY", name, "rounds", times.length, "median", times[times.length >> 1], "max", times.at(-1), "over 5 s:", times.filter((t) => t > 5000).length);
}
process.exit(0);
