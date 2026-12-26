// Starts Chromium many times and records what it does while the first request waits.
import { spawn, execSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, existsSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { randomBytes } from "node:crypto";

const [browser, rounds = "20", slow = "15000"] = process.argv.slice(2);
const windows = process.platform === "win32";
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
// Where the profile goes, and what the disk is doing when the browser starts.
const work = join(process.cwd(), "disk-load");
const variants = {
  "quiet disk": { profiles: tmpdir() },
  "after heavy writes": { profiles: tmpdir(), load: true },
  "after heavy writes, flushed first": { profiles: tmpdir(), load: true, flush: true },
  "after heavy writes, profile on the work disk": { profiles: process.cwd(), load: true },
};

// Leaves about 4 GB of small and large files for the system to write out, like a build does.
function heavyWrites() {
  rmSync(work, { recursive: true, force: true, maxRetries: 5 });
  mkdirSync(work, { recursive: true });
  const block = randomBytes(1 << 20);
  for (let i = 0; i < 4000; i++) {
    const name = join(work, `f${i}`);
    writeFileSync(name, block);
  }
}

function flushDisks() {
  if (windows) execSync("powershell -NoProfile -Command \"Get-Volume | Where-Object { $_.DriveLetter -and $_.DriveType -eq 'Fixed' } | ForEach-Object { Write-VolumeCache $_.DriveLetter }\"");
  else execSync("sync");
}

async function round({ profiles, load, flush }) {
  const before = Date.now();
  if (load) heavyWrites();
  const wrote = Date.now() - before;
  if (flush) flushDisks();
  const flushed = Date.now() - before - wrote;
  const profile = mkdtempSync(join(profiles, "nav-"));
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
    ...(windows ? [] : ["--no-sandbox"]), "about:blank",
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
  const result = { wrote, flushed, launch: now(), ready: null };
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
    await Promise.race([cookies, sleep(120000)]);
    const exited = new Promise((done) => child.once("exit", done));
    call("Browser.close");
    await Promise.race([exited, sleep(15000)]);
  }
  child.kill();
  if (result.launch + (result.ready ?? 120000) > Number(slow)) {
    result.detail = [...messages.slice(0, 4), ...longest(trace)];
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
  return pieces.filter((e) => e.dur > 250000).sort((a, b) => b.dur - a.dur).slice(0, 15).sort((a, b) => a.ts - b.ts)
    .map((e) => `${Math.round((e.ts - first) / 1000)} +${Math.round(e.dur / 1000)} ms ${names[`process_name${e.pid}/`] ?? e.pid} / ${names[`thread_name${e.pid}/${e.tid}`] ?? e.tid}: ${e.name} ${JSON.stringify(e.args ?? {}).slice(0, 260)}`);
}

if (windows) {
  console.log(execSync("powershell -NoProfile -Command \"Get-Volume | Format-Table DriveLetter,FileSystemLabel,Size,SizeRemaining; Get-Partition | Format-Table DiskNumber,DriveLetter,Size; Get-PhysicalDisk | Format-Table DeviceId,FriendlyName,MediaType,Size\"").toString());
}
const all = {};
for (let i = 0; i < Number(rounds); i++) {
  for (const [name, options] of Object.entries(variants)) {
    const { detail, ...line } = await round(options);
    console.log(i, name, JSON.stringify(line));
    for (const d of detail ?? []) console.log("     ", d);
    (all[name] ??= []).push(line.launch + (line.ready ?? 120000));
  }
}
for (const [name, times] of Object.entries(all)) {
  times.sort((a, b) => a - b);
  console.log("SUMMARY", name, "rounds", times.length, "median", times[times.length >> 1], "max", times.at(-1), "over 10 s:", times.filter((t) => t > 10000).length, "over 30 s:", times.filter((t) => t > 30000).length);
}
process.exit(0);
