// Starts Chromium many times and measures how long the first page load takes to answer.
import { spawn, execSync } from "node:child_process";
import { createServer } from "node:http";
import { mkdtempSync, readFileSync, rmSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";

const [browser, rounds = "60", ...modes] = process.argv.slice(2);
const sleep = (ms) => new Promise((done) => setTimeout(done, ms));
const server = createServer((request, response) => {
  hits.push(Date.now());
  response.end("<title>ready</title>ready");
});
let hits = [];
await new Promise((done) => server.listen(0, "127.0.0.1", done));
const url = `http://127.0.0.1:${server.address().port}/`;

async function round(first) {
  const profile = mkdtempSync(join(tmpdir(), "nav-"));
  mkdirSync(join(profile, "temp"));
  const log = join(profile, "net.json");
  const started = Date.now();
  const child = spawn(browser, [
    `--user-data-dir=${profile}`, "--remote-debugging-address=127.0.0.1", "--remote-debugging-port=0",
    "--no-first-run", "--no-default-browser-check", "--disable-background-networking",
    "--disable-component-update", "--disable-sync", "--disable-extensions", "--site-per-process",
    "--password-store=basic", "--disk-cache-size=33554432", "--headless=new", `--log-net-log=${log}`,
    ...(process.platform === "linux" ? ["--no-sandbox"] : []), "about:blank",
  ], { stdio: "ignore" });
  let endpoint;
  while (!endpoint) {
    if (Date.now() - started > 60000) throw new Error("no endpoint after 60 s");
    try {
      const [port, path] = readFileSync(join(profile, "DevToolsActivePort"), "utf8").split("\n");
      if (path) endpoint = `ws://127.0.0.1:${port}${path}`;
    } catch {}
    if (!endpoint) await sleep(20);
  }
  const launch = Date.now() - started;
  const socket = new WebSocket(endpoint);
  await new Promise((done, fail) => { socket.onopen = done; socket.onerror = fail; });
  let next = 0;
  const waiting = new Map();
  socket.onmessage = ({ data }) => { const m = JSON.parse(data); waiting.get(m.id)?.(m.result ?? m.error); };
  const call = (method, params = {}, sessionId) => new Promise((done) => {
    waiting.set(++next, done);
    socket.send(JSON.stringify({ id: next, method, params, sessionId }));
  });
  const timed = async (...args) => { const t = Date.now(); const r = await call(...args); return [Date.now() - t, r]; };
  let ready = null;
  if (first === "cookies") [ready] = await timed("Storage.getCookies");
  if (first === "pause") await sleep(8000);
  const [create, target] = await timed("Target.createTarget", { url: "about:blank" });
  const [attach, session] = await timed("Target.attachToTarget", { targetId: target.targetId, flatten: true });
  hits = [];
  const asked = Date.now();
  const [navigate, answer] = await timed("Page.navigate", { url }, session.sessionId);
  const reached = hits.length ? hits[0] - asked : null;
  const [again] = await timed("Page.navigate", { url: `${url}again` }, session.sessionId);
  const exited = new Promise((done) => child.once("exit", done));
  call("Browser.close");
  await Promise.race([exited, sleep(10000)]);
  child.kill();
  const result = { launch, ready, create, attach, navigate, reached, again, error: answer.errorText };
  if (navigate > 2000) result.events = slowEvents(log);
  await sleep(200);
  try { rmSync(profile, { recursive: true, force: true, maxRetries: 5 }); } catch {}
  return result;
}

// What the browser's network log says happened while the page load waited.
function slowEvents(path) {
  let log;
  try { log = JSON.parse(readFileSync(path, "utf8")); } catch { return ["network log not readable"]; }
  const names = Object.fromEntries(Object.entries(log.constants.logEventTypes).map(([k, v]) => [v, k]));
  const kinds = Object.fromEntries(Object.entries(log.constants.logSourceType).map(([k, v]) => [v, k]));
  const first = Number(log.events[0].time);
  return log.events
    .filter((e) => /PROXY|PAC|WPAD|DHCP|URL_REQUEST_START_JOB|DNS_CONFIG|HOST_RESOLVER_(MANAGER_)?(REQUEST|JOB)|TCP_CONNECT|THROTTL/.test(names[e.type]))
    .slice(0, 120)
    .map((e) => `${Number(e.time) - first} ${kinds[e.source.type]}#${e.source.id} ${names[e.type]} ${["-", "begin", "end"][e.phase]} ${JSON.stringify(e.params ?? {}).slice(0, 220)}`);
}

if (process.platform === "win32") {
  for (const key of [
    'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings',
    'HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings\\Connections',
  ]) try { console.log(execSync(`reg query "${key}"`).toString()); } catch (e) { console.log(String(e.message)); }
}
const all = {};
for (let i = 0; i < Number(rounds); i++) {
  for (const mode of modes.length ? modes : ["default", "cookies", "pause"]) {
    const r = await round(mode);
    const { events, ...line } = r;
    console.log(i, mode, JSON.stringify(line));
    for (const e of events ?? []) console.log("    ", e);
    (all[mode] ??= []).push(r.navigate);
    (all[`${mode}, second page`] ??= []).push(r.again);
    if (r.ready !== null) (all[`${mode}, ready check`] ??= []).push(r.ready);
  }
}
for (const [mode, times] of Object.entries(all)) {
  times.sort((a, b) => a - b);
  console.log("SUMMARY", mode, "rounds", times.length, "median", times[times.length >> 1], "max", times.at(-1),
    "over 2 s:", times.filter((t) => t > 2000).length, "over 15 s:", times.filter((t) => t > 15000).length);
}
process.exit(0);
