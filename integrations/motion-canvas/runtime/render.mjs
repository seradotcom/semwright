import fsPromises from 'node:fs/promises';
import path from 'node:path';
import os from 'node:os';
import process from 'node:process';
import {createHash} from 'node:crypto';
import {fileURLToPath} from 'node:url';
// Inside the Windows AppContainer the native realpath cannot ask the mount manager for
// the drive-letter form, and ancestors above the granted folders cannot even be lstat'ed.
// Windows therefore walks the path itself: every component it can inspect is resolved if
// it is a link or junction; a component the sandbox is denied (EPERM/EACCES) lies above the
// granted folders, which sandboxed code cannot change, and is kept as spelled.
async function windowsRealpath(value) {
  let pending = path.resolve(String(value)).split(path.sep).filter(Boolean);
  let current = pending.shift() + path.sep;
  for (let hops = 0; pending.length; ) {
    const next = path.join(current, pending.shift());
    let stat = null;
    try { stat = await fsPromises.lstat(next); }
    catch (error) { if (error?.code !== 'EPERM' && error?.code !== 'EACCES') throw error; }
    if (stat?.isSymbolicLink()) {
      if (++hops > 32) fail('path link depth exceeded');
      const link = await fsPromises.readlink(next);
      pending = [...path.resolve(current, link).split(path.sep).filter(Boolean), ...pending];
      current = pending.shift() + path.sep;
    } else current = next;
  }
  return current;
}
// fs.cp stats every ancestor of the destination, which the sandbox may not inspect. The
// project is copied entry by entry instead; its node_modules link is replaced afterwards.
async function windowsCopyTree(source, destination, options, depth = 0) {
  if (depth > 64) fail('project stage depth exceeded');
  if (depth) await fsPromises.mkdir(destination);
  for (const entry of await fsPromises.readdir(source, {withFileTypes: true})) {
    const from = path.join(source, entry.name), to = path.join(destination, entry.name);
    if (entry.isDirectory()) await windowsCopyTree(from, to, options, depth + 1);
    else if (entry.isFile()) await fsPromises.copyFile(from, to);
    else if (!(depth === 0 && entry.name === 'node_modules')) fail('project stage: links and special files are not supported on Windows');
  }
}
const fs = process.platform === 'win32' ? {...fsPromises, realpath: windowsRealpath, cp: windowsCopyTree} : fsPromises;
// Host-private progress: only the fixed phase name, so a timed-out render shows where it stopped.
// Inside the Windows AppContainer the NUL device cannot be opened, and libuv opens NUL for
// every 'ignore' stdio slot. Replace those slots with pipes that are closed (stdin) or drained.
async function installWindowsNullFreeSpawn() {
  const {default: childProcess} = await import('node:child_process');
  if (childProcess.spawn.semwrightNullFree) return;
  const original = childProcess.spawn;
  const spawn = function (command, args, options) {
    let spawnArgs = args; let spawnOptions = options;
    if (!Array.isArray(spawnArgs)) { spawnOptions = spawnArgs; spawnArgs = []; }
    const stdio = spawnOptions?.stdio;
    const slots = stdio === 'ignore' ? ['ignore', 'ignore', 'ignore'] : Array.isArray(stdio) ? stdio : null;
    if (!slots || !slots.includes('ignore')) return original.call(this, command, spawnArgs, spawnOptions);
    const replaced = slots.map(slot => slot === 'ignore' ? 'pipe' : slot);
    const child = original.call(this, command, spawnArgs, {...spawnOptions, stdio: replaced});
    slots.forEach((slot, index) => {
      if (slot !== 'ignore') return;
      const stream = child.stdio[index];
      if (!stream) return;
      if (index === 0) stream.end(); else stream.resume();
      stream.on('error', () => {});
    });
    return child;
  };
  spawn.semwrightNullFree = true;
  childProcess.spawn = spawn;
}
async function windowsSpawnProbe(browser, launchEnv) {
  // Host-private stderr: Windows spawn probe codes only, never paths or third-party text.
  const {spawnSync} = await import('node:child_process');
  const result = {};
  const record = (name, run) => {
    try { const r = run(); result[name] = r.error ? String(r.error.code ?? 'error') : `status:${r.status}`; }
    catch (error) { result[name] = String(error?.code ?? 'throw'); }
  };
  const access = async (name, target) => {
    try { await fsPromises.access(target); result[name] = 'ok'; }
    catch (error) { result[name] = String(error?.code ?? 'error'); }
  };
  try { const handle = await fsPromises.open(browser, 'r'); await handle.close(); result.open = 'ok'; }
  catch (error) { result.open = String(error?.code ?? 'error'); }
  try { const handle = await fsPromises.open('\\\\.\\NUL', 'r'); await handle.close(); result.nul_open = 'ok'; }
  catch (error) { result.nul_open = String(error?.code ?? 'error'); }
  await access('cwd_access', process.cwd());
  await access('tmp_access', os.tmpdir());
  const system32 = path.join(process.env.SystemRoot ?? 'C:\\Windows', 'System32');
  const cmd = path.join(system32, 'cmd.exe');
  await access('cmd_access', cmd);
  const quick = {stdio: 'ignore', timeout: 20000};
  record('node_ignore', () => spawnSync(process.execPath, ['-e', '0'], quick));
  record('node_hidden', () => spawnSync(process.execPath, ['-e', '0'], {...quick, windowsHide: true}));
  record('node_detached', () => spawnSync(process.execPath, ['-e', '0'], {...quick, detached: true}));
  record('node_tmp_cwd', () => spawnSync(process.execPath, ['-e', '0'], {...quick, windowsHide: true, cwd: os.tmpdir()}));
  record('node_min_env', () => spawnSync(process.execPath, ['-e', '0'], {...quick, windowsHide: true, env: {SystemRoot: process.env.SystemRoot ?? ''}}));
  record('cmd_hidden', () => spawnSync(cmd, ['/d', '/c', 'exit 3'], {...quick, windowsHide: true}));
  record('cmd_system32_cwd', () => spawnSync(cmd, ['/d', '/c', 'exit 3'], {...quick, windowsHide: true, cwd: system32}));
  record('browser_ignore', () => spawnSync(browser, ['--version'], quick));
  record('browser_hidden', () => spawnSync(browser, ['--version'], {...quick, windowsHide: true, env: launchEnv}));
  record('browser_tmp_cwd', () => spawnSync(browser, ['--version'], {...quick, windowsHide: true, env: launchEnv, cwd: os.tmpdir()}));
  // Exit status of a minimal single-process headless page load, to tell a browser crash
  // (NTSTATUS exit code) from a launch-protocol failure.
  record('browser_single_process_dump', () => spawnSync(browser, ['--headless', '--single-process', '--no-sandbox',
    '--disable-gpu', '--in-process-gpu', `--user-data-dir=${path.join(os.tmpdir(), 'semwright-probe-profile')}`,
    '--dump-dom', 'about:blank'], {...quick, windowsHide: true, env: launchEnv}));
  record('browser_multi_process_dump', () => spawnSync(browser, ['--headless', '--no-sandbox', '--disable-gpu',
    `--user-data-dir=${path.join(os.tmpdir(), 'semwright-probe-profile-2')}`, '--dump-dom', 'about:blank'],
    {...quick, windowsHide: true, env: launchEnv}));
  process.stderr.write(JSON.stringify({phase: 'windows_spawn_probe', ...result}) + '\n');
}
function notePhase() { process.stderr.write(JSON.stringify({phase:failurePhase})+'\n'); }
function noteModule() { process.stderr.write(JSON.stringify({phase:failurePhase,module:failureModule})+'\n'); }
function fail(message) { const error = new Error(message); error.semwrightOwned = true; throw error; }
function unicodeRanges(css) {
  const ranges=[];
  for(const match of css.matchAll(/unicode-range:\s*([^;]+);/gi)){
    for(const token of match[1].split(',').map(x=>x.trim())){
      const value=token.replace(/^U\+/i,'');
      let start;let end;
      if(value.includes('?')){start=parseInt(value.replaceAll('?','0'),16);end=parseInt(value.replaceAll('?','F'),16);}
      else if(value.includes('-')){const parts=value.split('-',2);start=parseInt(parts[0],16);end=parseInt(parts[1],16);}
      else{start=parseInt(value,16);end=start;}
      if(!Number.isSafeInteger(start)||!Number.isSafeInteger(end)||start<0||end<start||end>0x10ffff)fail('invalid pinned font unicode-range');
      ranges.push([start,end]);
    }
  }
  return ranges;
}
async function pinnedFontEvidence(runtimeRoot){
  const specs=[
    {family:'Instrument Sans Variable',css:'node_modules/@fontsource-variable/instrument-sans/index.css',weights:[400,500,600,700]},
    {family:'IBM Plex Mono',css:'node_modules/@fontsource/ibm-plex-mono/400.css',weights:[400]},
  ];
  const evidence=[];
  for(const spec of specs){
    const cssPath=path.join(runtimeRoot,spec.css);const css=await fs.readFile(cssPath,'utf8');
    const refs=[...css.matchAll(/url\((?:['"]?)([^)'"]+\.woff2)(?:['"]?)\)/g)].map(m=>m[1]);
    if(refs.length===0)fail(`pinned font ${spec.family} exposes no WOFF2 files`);
    const hash=createHash('sha256');hash.update(Buffer.from(spec.css+'\n','utf8'));hash.update(Buffer.from(css,'utf8'));
    for(const rel of [...new Set(refs)].sort()){
      if(rel.includes('..')||path.isAbsolute(rel)||rel.includes('\\'))fail('invalid pinned font path');
      const bytes=await fs.readFile(path.resolve(path.dirname(cssPath),rel));
      if(bytes.length===0||bytes.length>16*1024*1024)fail('pinned font file exceeds bounds');
      hash.update(Buffer.from(rel+'\n','utf8'));hash.update(bytes);
    }
    const codepoints=unicodeRanges(css);if(codepoints.length===0)fail(`pinned font ${spec.family} has no Unicode coverage`);
    evidence.push({family:spec.family,sha256:hash.digest('hex'),weights:spec.weights,codepoints,face_loaded:false});
  }
  return evidence;
}
// BEGIN MANAGED FONT CONFIG V1 (pure configuration tests extract these functions).
function validateManagedFontConfig(fonts) {
  if (!Array.isArray(fonts) || fonts.length > 2) throw new Error('managed font budget');
  const families = new Set();
  const digests = new Set();
  for (const font of fonts) {
    if (!font || typeof font.family !== 'string' || font.family.length < 1 || font.family.length > 128
        || /[\u0000-\u001f\u007f]/.test(font.family)
        || ['instrument sans variable','ibm plex mono'].includes(font.family.toLowerCase())
        || families.has(font.family.toLowerCase()) || !/^[a-f0-9]{64}$/.test(font.sha256)
        || typeof font.path !== 'string' || !/^assets\/[a-z0-9_-]+\.(?:ttf|otf)$/.test(font.path)
        || !Number.isSafeInteger(font.bytes) || font.bytes < 1 || font.bytes > 16*1024*1024
        || font.face_loaded !== false) throw new Error('managed font identity differs');
    families.add(font.family.toLowerCase());
    // One file can serve both primary and mono roles; Rust deduplicates it.
    if (digests.has(font.sha256)) throw new Error('managed font digest is ambiguous');
    digests.add(font.sha256);
    const metadata = font.metadata;
    if (!metadata || metadata.normal !== true || !Array.isArray(metadata.family_names)
        || !metadata.family_names.includes(font.family) || metadata.family_names.length > 16
        || !Number.isInteger(metadata.weight_min) || !Number.isInteger(metadata.weight_max)
        || metadata.weight_min < 1 || metadata.weight_max > 1000 || metadata.weight_min > metadata.weight_max
        || !Number.isInteger(metadata.glyph_count) || metadata.glyph_count < 1
        || !Number.isInteger(metadata.embedding_rights) || metadata.embedding_rights < 0
        || metadata.embedding_rights > 65535 || (metadata.embedding_rights & 0x0200) !== 0
        || ![0,8].includes(metadata.embedding_rights & 0x000f)) {
      throw new Error('managed font parsed metadata differs');
    }
    if (!Array.isArray(font.weights) || font.weights.length < 1 || font.weights.length > 16
        || font.weights.some((weight,index) => !Number.isInteger(weight)
          || weight < metadata.weight_min || weight > metadata.weight_max
          || (index > 0 && font.weights[index-1] >= weight))) {
      throw new Error('managed font weight coverage differs');
    }
    if (!Array.isArray(font.codepoints) || font.codepoints.length > 256
        || font.codepoints.some((range,index) => !Array.isArray(range) || range.length !== 2
          || !range.every(Number.isInteger) || range[0] < 33 || range[1] < range[0] || range[1] > 0x10ffff
          || (range[0] <= 0xdfff && range[1] >= 0xd800)
          || (index > 0 && font.codepoints[index-1][1] >= range[0]))) {
      throw new Error('managed font cmap coverage differs');
    }
    if (typeof font.sample !== 'string' || [...font.sample].length !== 1
        || (font.codepoints.length === 0 ? font.sample !== ' '
          : !font.codepoints.some(([a,b]) => a <= font.sample.codePointAt(0) && font.sample.codePointAt(0) <= b))) {
      throw new Error('managed font readiness sample differs');
    }
  }
  return fonts;
}
// END MANAGED FONT CONFIG V1.
async function verifyManagedFontFiles(root, fonts) {
  for (const font of validateManagedFontConfig(fonts)) {
    const bytes = await fs.readFile(await containedFile(root,path.join(root,font.path),'managed font'));
    if (bytes.length !== font.bytes || createHash('sha256').update(bytes).digest('hex') !== font.sha256) {
      fail('managed font bytes changed');
    }
  }
}

function args() {
  const out = {};
  for (let i = 2; i < process.argv.length; i += 2) {
    const key = process.argv[i]; const value = process.argv[i + 1];
    if (!key?.startsWith('--') || value === undefined) fail('invalid arguments');
    out[key.slice(2)] = value;
  }
  const required = ['project-root', 'project-relative', 'output-root', 'output-relative', 'fontconfig-root', 'config'];
  for (const key of required) if (!out[key]) fail(`missing --${key}`);
  if (Object.keys(out).some(key => !required.includes(key))) fail('unknown argument');
  return out;
}
function safeRelative(value, label) {
  if (!value || value.includes('\\') || path.isAbsolute(value)) fail(`invalid ${label}`);
  const parts = value.split('/');
  if (parts.some(part => !part || part === '.' || part === '..')) fail(`invalid ${label}`);
  return parts;
}
async function childOf(rootValue, relative, label) {
  const root = await fs.realpath(rootValue);
  const target = await fs.realpath(path.join(root, ...safeRelative(relative, label)));
  const relation = path.relative(root, target);
  if (!relation || relation.startsWith('..' + path.sep) || relation === '..' || path.isAbsolute(relation)) {
    fail(`${label} escapes owner-granted root`);
  }
  return {root, target};
}
async function containedFile(root, candidate, label) {
  const canonicalRoot = await fs.realpath(root);
  const canonical = await fs.realpath(candidate);
  const relation = path.relative(canonicalRoot, canonical);
  if (!relation || relation.startsWith('..' + path.sep) || relation === '..' || path.isAbsolute(relation)) {
    fail(`${label} escapes runtime bundle`);
  }
  const stat = await fs.stat(canonical);
  if (!stat.isFile()) fail(`${label} is not a file`);
  return canonical;
}

// BEGIN SVG RECTANGLE RADII (unit tests extract the exact native adapter).
function installSvgRectangleRadii(SvgClass, PathClass) {
  if (!SvgClass || typeof SvgClass.extractElementNodes !== 'function' || typeof PathClass !== 'function') throw new Error('SVG native rectangle binding unavailable');
  const original = SvgClass.extractElementNodes;
  SvgClass.extractElementNodes = function*(element, ...arguments_) {
    for (const shape of original.call(this, element, ...arguments_)) {
      if (element.tagName !== 'rect') { yield shape; continue; }
      const width = shape.props.width, height = shape.props.height;
      const hasX = element.hasAttribute('rx'), hasY = element.hasAttribute('ry');
      let rx = hasX ? parseFloat(element.getAttribute('rx')) : 0;
      let ry = hasY ? parseFloat(element.getAttribute('ry')) : 0;
      if (hasX && !hasY) ry = rx;
      if (hasY && !hasX) rx = ry;
      if (![width, height, rx, ry].every(Number.isFinite) || width < 0 || height < 0 || rx < 0 || ry < 0) throw new Error('Invalid SVG rectangle geometry');
      rx = Math.min(rx, width / 2); ry = Math.min(ry, height / 2);
      // SVG rx/ry are the two axes of EVERY corner. Motion Canvas 3.17.2
      // interprets its [rx,ry] array as alternating corner radii instead.
      if (rx === 0 || ry === 0) shape.props.radius = [0,0,0,0];
      else if (rx === ry) shape.props.radius = [rx,rx,rx,rx];
      else {
        const left = -width/2, right = width/2, top = -height/2, bottom = height/2;
        const {width:unusedWidth, height:unusedHeight, radius:unusedRadius, ...properties} = shape.props;
        shape.type = PathClass;
        shape.props = {...properties, tweenAlignPath:true,
          data:'M '+(left+rx)+' '+top+' H '+(right-rx)+' A '+rx+' '+ry+' 0 0 1 '+right+' '+(top+ry)+
            ' V '+(bottom-ry)+' A '+rx+' '+ry+' 0 0 1 '+(right-rx)+' '+bottom+
            ' H '+(left+rx)+' A '+rx+' '+ry+' 0 0 1 '+left+' '+(bottom-ry)+
            ' V '+(top+ry)+' A '+rx+' '+ry+' 0 0 1 '+(left+rx)+' '+top+' Z'};
      }
      yield shape;
    }
  };
}
// END SVG RECTANGLE RADII.

// Integer frame clock and strict singleton boundary for Motion Canvas 3.17.2.
function stableFrameSeconds(frame, fps) {
  if (!Number.isSafeInteger(frame) || frame < 0 || !Number.isFinite(fps) || fps <= 0) throw new Error('invalid integer frame clock');
  // An interior representative maps to the same integer under core's Math.ceil.
  const seconds = frame === 0 ? 0 : (frame - 0.25) / fps;
  if (!Number.isFinite(seconds) || Math.ceil(seconds * fps) !== frame) throw new Error('integer frame clock roundtrip mismatch');
  return seconds;
}
function installSingletonTailGuard(exporterClass, config, observed) {
  const expected = config.endFrameExclusive - config.firstFrame;
  if (expected !== 1) return;
  if (!exporterClass || typeof exporterClass.create !== 'function') throw new Error('Semwright exporter binding unavailable');
  const originalCreate = exporterClass.create;
  exporterClass.create = async function(...createArguments) {
    const exporter = await originalCreate.apply(this, createArguments);
    if (!exporter || typeof exporter.handleFrame !== 'function') throw new Error('Semwright exporter binding unavailable');
    const originalHandleFrame = exporter.handleFrame;
    const accepted = new Set();
    let tailFiltered = false;
    exporter.handleFrame = async function(canvas, frame, sceneFrame, sceneName, signal) {
      // Core3.17.2 always progresses/exports once before its >=to check.
      // Drop exactly that singleton tail, only after the requested frame was accepted.
      if (!signal.aborted && Number.isSafeInteger(frame) && frame === config.endFrameExclusive
          && accepted.size === expected && accepted.has(config.firstFrame) && !tailFiltered) {
        tailFiltered = true;
        observed.singletonTailFiltered = true;
        return;
      }
      // Every other frame still reaches the unchanged strict HOST binding.
      await originalHandleFrame.call(this, canvas, frame, sceneFrame, sceneName, signal);
      if (!signal.aborted) accepted.add(frame);
    };
    return exporter;
  };
}
function boundedRendererLog(payload) {
  const truncate = (value, maximum) => {
    if (typeof value !== 'string') return '';
    const encoder = new TextEncoder(), decoder = new TextDecoder();
    let text = decoder.decode(encoder.encode(value.slice(0, maximum)).subarray(0, maximum));
    while (encoder.encode(text).length > maximum) text = text.slice(0, -1);
    return text;
  };
  // Error fields are commonly non-enumerable: read these scalars explicitly.
  const read = key => { try { return typeof payload?.[key] === 'string' ? payload[key] : ''; } catch { return ''; } };
  const diagnostic = {name:truncate(read('name'),128),message:truncate(read('message'),2048),stack:truncate(read('stack'),8192)};
  while (new TextEncoder().encode(JSON.stringify(diagnostic)).length > 12 * 1024) {
    if (diagnostic.stack.length) diagnostic.stack = diagnostic.stack.slice(0, Math.floor(diagnostic.stack.length / 2));
    else if (diagnostic.message.length) diagnostic.message = diagnostic.message.slice(0, Math.floor(diagnostic.message.length / 2));
    else break;
  }
  return diagnostic;
}

// BEGIN PINNED FONT READINESS V04 (browser API mock tests extract exactly these functions).
async function loadPinnedFontFaces(fonts, timeoutMs, managedFonts = []) {
  if (!fonts || typeof fonts.load !== 'function' || typeof fonts.check !== 'function'
      || !fonts.ready || typeof fonts.ready.then !== 'function' || !Number.isSafeInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 10000) {
    throw new Error('pinned font readiness API or deadline unavailable');
  }
  // These exact faces are imported by both compiler routes. CSS pins remain unchanged.
  // Readiness evidence covers the weights requested here, not a font's full weight axis.
  const specs = [
    {family:'Instrument Sans Variable',weights:[400,500,600,700]},
    {family:'IBM Plex Mono',weights:[400]},
  ];
  if (!Array.isArray(managedFonts) || managedFonts.length > 2) throw new Error('managed font readiness budget');
  const managedFamilies = new Set();
  for (const font of managedFonts) {
    if (!font || typeof font.family !== 'string' || font.family.length < 1 || font.family.length > 128
        || /[\u0000-\u001f\u007f]/.test(font.family)
        || specs.some(spec => spec.family.toLowerCase() === font.family.toLowerCase())
        || managedFamilies.has(font.family.toLowerCase()) || !/^[a-f0-9]{64}$/.test(font.sha256)
        || !Array.isArray(font.weights) || font.weights.length < 1 || font.weights.length > 16
        || font.weights.some((w,i) => !Number.isInteger(w) || w < 1 || w > 1000 || (i > 0 && font.weights[i-1] >= w))
        || typeof font.sample !== 'string' || [...font.sample].length !== 1) {
      throw new Error('managed font readiness request differs');
    }
    managedFamilies.add(font.family.toLowerCase());
    specs.push({family:font.family,weights:font.weights,sample:font.sample,sha256:font.sha256});
  }
  const sample = 'SEMWRIGHT 0123456789';
  const normalizeFamily = value => typeof value === 'string' ? value.replace(/^(['"])(.*)\1$/, '$2') : '';
  let timer;
  const deadline = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error('pinned font readiness deadline exceeded')), timeoutMs);
  });
  const work = (async () => {
    const requests = await Promise.all(specs.flatMap(spec => spec.weights.map(async weight => {
      const descriptor = String(weight) + ' 16px ' + JSON.stringify(spec.family);
      const requestedSample = spec.sample ?? sample;
      const loaded = await fonts.load(descriptor, requestedSample);
      if (!Array.isArray(loaded) || loaded.length === 0 || loaded.length > 16
          || (spec.sha256 && loaded.length !== 1)) {
        throw new Error('pinned font load returned an empty or unbounded face set');
      }
      const faces = loaded.map(face => {
        if (normalizeFamily(face.family) !== spec.family || face.status !== 'loaded'
            || typeof face.weight !== 'string' || face.weight.length > 64
            || face.style !== 'normal') {
          throw new Error('pinned font face readback differs');
        }
        if (!/^\d{1,4}(?: \d{1,4})?$/.test(face.weight)) throw new Error('pinned font weight readback differs');
        const range=face.weight.split(' ').map(Number);
        if (range[0] < 1 || range[range.length-1] > 1000 || range[0] > weight || range[range.length-1] < weight) {
          throw new Error('pinned font weight readback differs');
        }
        return {family:normalizeFamily(face.family),status:face.status,weight:face.weight,style:face.style};
      });
      if (fonts.check(descriptor, requestedSample) !== true) throw new Error('pinned font check failed after load');
      return {family:spec.family,requested_weight:weight,sample:requestedSample,
        ...(spec.sha256 ? {asset_sha256:spec.sha256} : {}),
        loaded_face_count:faces.length,faces,check_after_load:true};
    })));
    await fonts.ready;
    if (fonts.status !== 'loaded') throw new Error('pinned font set remains pending');
    for (const request of requests) {
      const descriptor = String(request.requested_weight) + ' 16px ' + JSON.stringify(request.family);
      if (fonts.check(descriptor, request.sample) !== true) throw new Error('pinned font check failed after ready');
      request.check_after_ready = true;
    }
    return {version:1,method:'actual browser FontFaceSet.load/ready/check and FontFace scalar readbacks',
      observed_before_renderer_render:true,sample,timeout_ms:timeoutMs,status_after_ready:fonts.status,requests};
  })();
  try { return await Promise.race([work, deadline]); }
  finally { clearTimeout(timer); }
}
// END PINNED FONT READINESS V04.

// The AppContainer may not create a junction to the read-only runtime, so on Windows bare
// imports from the staged project and virtual modules resolve from the runtime itself.
function runtimeModulesPlugin(runtimeRoot) {
  const anchor = path.join(runtimeRoot, 'package.json');
  const runtimeModules = path.join(runtimeRoot, 'node_modules') + path.sep;
  return {name:'semwright-runtime-modules', enforce:'pre', async resolveId(source, importer, options) {
    if (!/^[@A-Za-z]/.test(source) || source.includes(':')) return null;
    if (importer && path.normalize(importer).startsWith(runtimeModules)) return null;
    return this.resolve(source, anchor, {...options, skipSelf:true});
  }};
}
function harnessPlugin(config, entry) {
  const id = '\0semwright-render-entry';
  return {
    name: 'semwright:controlled-render-harness',
    enforce: 'post',
    config() { return {build:{rollupOptions:{input:entry}}}; },
    resolveId(source) { if (source === 'virtual:semwright-render') return id; },
    load(source) {
      if (source !== id) return;
      return `
import project from '/src/project.ts?project';
import {Renderer, Vector2} from '@motion-canvas/core';
import {SVG, Path} from '@motion-canvas/2d';
const config=${JSON.stringify(config)};
${stableFrameSeconds.toString()}
${installSingletonTailGuard.toString()}
${boundedRendererLog.toString()}
${loadPinnedFontFaces.toString()}
${installSvgRectangleRadii.toString()}
installSvgRectangleRadii(SVG,Path);
const state={done:false,result:null,frame:config.firstFrame,error:null,errorClass:null,rendererLogClass:null,rendererLogDiagnostic:null,typeErrorDetail:null,singletonTailFiltered:false,fontReadiness:null,phase:'created'};
const desiredRange=[stableFrameSeconds(config.firstFrame,config.fps),stableFrameSeconds(config.endFrameExclusive-1,config.fps)];
installSingletonTailGuard(project.meta.rendering.exporter.exporters.find(candidate=>candidate.id==='@semwright/driver/image-sequence'),config,state);
const renderer=new Renderer(project);
function classifyAuthoringMessage(message){
  if(typeof message!=='string'||message.length===0)return null;
  if(/^(invalid align|unsupported subject kind|unannounced overlap|overlay anchor unavailable|split requires exactly two layout children|unknown archetype|duplicate logical id|unknown layer|native parent graph cannot be resolved|annotation binding missing|node limit|invalid rational|unsafe color|native scene bounds|caption requires native Txt)$/.test(message))return 'authoring_model';
  if(/^(non-finite |width requires layout|height requires layout|line start requires Line|line end requires Line|font size requires Layout|tracking requires Layout|fill requires shape|zoom requires Camera|vector operand required|unknown easing|connection requires Line|trace requires native Line|follow requires Camera|incompatible morph topology|selection requires Code|counter requires text|region requires Layout)/.test(message))return 'authoring_model';
  if(/^missing subject /.test(message)||/^original value unavailable: /.test(message))return 'authoring_model';
  if(message==='native signal not available'||message==='stage compositor baseline changed'||message==='native frame clock not supplied by exporter'||message==='native authoring probe unavailable'||message==='native text digest binding unavailable'||message==='native text digest binding returned invalid hash'||message==='Semwright exporter binding unavailable'||message==='asset must be a generated local import')return 'authoring_protocol';
  if(message==='Failed to initialize WebGL.'||message==='Failed to initialize the shader program.'||message==='Unknown shader compilation error.')return 'webgl_unavailable';
  if(message==='PlaybackManager has not been properly initialized')return 'playback_protocol';
  if(message==='Invalid scene.')return 'invalid_scene';
  return null;
}
function classifyLogStack(payload){
  const stack=typeof payload?.stack==='string'?payload.stack:'';
  // Vite development/build stack URLs may preserve source paths or rewrite scoped
  // package names into dependency chunk names. Only classify to an allowlisted
  // module family; never surface the URL, frame, line, stack, or message.
  if(stack.includes('semwright-authoring-native')||stack.includes('/src/semwright-authoring-native'))return 'semwright_native';
  if(stack.includes('semwright-exporter')||stack.includes('/src/semwright-exporter'))return 'semwright_exporter';
  if(stack.includes('@motion-canvas/core')||stack.includes('@motion-canvas_core'))return 'motion_core';
  if(stack.includes('@motion-canvas/2d')||stack.includes('@motion-canvas_2d'))return 'motion_2d';
  return null;
}
function classifyTypeErrorDetail(message){
  if(typeof message!=='string')return null;
  if(message.length>512)return 'other';
  let match=/^Cannot read properties of (?:undefined|null) \(reading '([A-Za-z_$][A-Za-z0-9_$]{0,63})'\)$/.exec(message);
  if(match)return 'read:'+match[1];
  match=/^Cannot set properties of (?:undefined|null) \(setting '([A-Za-z_$][A-Za-z0-9_$]{0,63})'\)$/.exec(message);
  if(match)return 'set:'+match[1];
  match=/^(?:can't|Can't) access property ["']([A-Za-z_$][A-Za-z0-9_$]{0,63})["'], .+ is (?:undefined|null)$/.exec(message);
  if(match)return 'read:'+match[1];
  match=/^(?:can't|Can't) assign to property ["']([A-Za-z_$][A-Za-z0-9_$]{0,63})["'] on .*(?:undefined|null).*$/.exec(message);
  if(match)return 'set:'+match[1];
  match=/^([A-Za-z_$][A-Za-z0-9_$]{0,63}) is not a function$/.exec(message);
  if(match)return 'not_function:'+match[1];
  match=/\.([A-Za-z_$][A-Za-z0-9_$]{0,63}) is not a function$/.exec(message);
  if(match)return 'not_function:'+match[1];
  if(message.includes(' is not iterable'))return 'not_iterable';
  if(message==='Cannot convert undefined or null to object')return 'null_object';
  return 'other';
}
function classifyRendererLog(payload){
  if(!payload||payload.level!=='error')return null;
  const name=typeof payload.name==='string'?payload.name:'';
  const message=typeof payload.message==='string'?payload.message:'';
  const authoring=classifyAuthoringMessage(message);
  if(authoring==='authoring_model')return 'renderer_log_authoring_model';
  if(authoring==='authoring_protocol')return 'renderer_log_authoring_protocol';
  if(authoring==='webgl_unavailable')return 'renderer_log_webgl_unavailable';
  if(authoring==='playback_protocol')return 'renderer_log_playback_protocol';
  if(authoring==='invalid_scene')return 'renderer_log_invalid_scene';
  if(name==='TypeError'){
    state.typeErrorDetail=classifyTypeErrorDetail(message);
    const origin=classifyLogStack(payload);
    if(origin==='semwright_native')return 'renderer_state_semwright_native';
    if(origin==='semwright_exporter')return 'renderer_state_semwright_exporter';
    if(origin==='motion_core')return 'renderer_state_motion_core';
    if(origin==='motion_2d')return 'renderer_state_motion_2d';
    return 'renderer_log_type_error';
  }
  if(name==='RangeError')return 'renderer_log_range_error';
  if(message.startsWith('Could not find the \"')&&message.endsWith('\" exporter.'))return 'renderer_log_exporter_missing';
  if(message.includes('Tried to access an asynchronous property before the node was ready.'))return 'renderer_log_async_property';
  return 'renderer_log_error';
}
function classifyRendererStack(error){
  const stack=typeof error?.stack==='string'?error.stack:'';
  if(stack.includes('semwright-authoring-native'))return 'renderer_state_semwright_native';
  if(stack.includes('semwright-exporter'))return 'renderer_state_semwright_exporter';
  if(stack.includes('@motion-canvas/core'))return 'renderer_state_motion_core';
  if(stack.includes('@motion-canvas/2d'))return 'renderer_state_motion_2d';
  return null;
}
project.logger.onLogged.subscribe(payload=>{const classified=classifyRendererLog(payload);if(classified){state.rendererLogClass=classified;state.rendererLogDiagnostic=boundedRendererLog(payload);}});
if(config.authoring){globalThis.__SEMWRIGHT_NATIVE_CONFIG__={fps_num:config.fpsNum,fps_den:config.fpsDen,render_input_digest:config.renderInputDigest,native_stage_version:'3.17.2',font_evidence:config.fontEvidence??[],
 ...(config.textPixelObservationFrames?{text_pixel_observation_frames:config.textPixelObservationFrames,text_pixel_background:config.alpha?null:config.background}:{})};}
window.__SEMWRIGHT_RENDER__={state,abort:()=>renderer.abort()};
renderer.onFrameChanged.subscribe(frame=>{state.frame=frame;state.phase='frame';});
renderer.onFinished.subscribe(result=>{state.result=result;});
(async()=>{
  try {
    state.phase='font_loading';
    state.fontReadiness=await loadPinnedFontFaces(document.fonts,Math.min(config.timeoutMs,10000),config.managedFonts??[]);
    if(config.authoring){
      const binding=globalThis.__SEMWRIGHT_NATIVE_CONFIG__;
      binding.font_evidence=binding.font_evidence.map(face=>({...face,
        face_loaded:face.weights.every(weight=>state.fontReadiness.requests.some(request=>
          request.family===face.family && request.requested_weight===weight && request.check_after_ready
          && (!(config.managedFonts??[]).some(font=>font.family===face.family) || request.asset_sha256===face.sha256)))}));
    }
    state.phase='rendering';
    await renderer.render({
      name:'frames',
      size:new Vector2(config.width,config.height),
      resolutionScale:1,
      colorSpace:config.colorSpace,
      background:config.alpha?null:config.background,
      // Motion Canvas 3.17.2 treats the range end as inclusive; Semwright profiles are half-open.
      range:desiredRange,
      fps:config.fps,
      exporter:{name:'@semwright/driver/image-sequence',options:{}},
    });
    state.phase='finished';
    state.done=true;
  } catch(error) {
    const text=String(error?.message ?? error ?? '');
    let errorClass='renderer_state_error';
    const authoring=classifyAuthoringMessage(text);
    if(authoring==='authoring_model')errorClass='renderer_state_authoring_model';
    else if(authoring==='authoring_protocol')errorClass='renderer_state_authoring_protocol';
    else if(authoring==='webgl_unavailable')errorClass='renderer_state_webgl_unavailable';
    else if(authoring==='playback_protocol')errorClass='renderer_state_playback_protocol';
    else if(authoring==='invalid_scene')errorClass='renderer_state_invalid_scene';
    else if(error?.name==='TypeError'){state.typeErrorDetail=classifyTypeErrorDetail(text);errorClass='renderer_state_type_error';}
    else if(error?.name==='RangeError')errorClass='renderer_state_range_error';
    else {
      const stackClass=classifyRendererStack(error);
      if(stackClass)errorClass=stackClass;
      else if(state.frame<=config.firstFrame)errorClass='renderer_state_before_first_frame';
      else errorClass='renderer_state_after_first_frame';
    }
    state.error=String(error);state.errorClass=errorClass;state.phase='error';state.done=true;
  }
})();
`;
    },
  };
}
function contentType(file) {
  const ext = path.extname(file).toLowerCase();
  return ({'.html':'text/html; charset=utf-8','.js':'text/javascript; charset=utf-8','.mjs':'text/javascript; charset=utf-8','.css':'text/css; charset=utf-8','.json':'application/json','.svg':'image/svg+xml','.png':'image/png','.jpg':'image/jpeg','.jpeg':'image/jpeg','.woff2':'font/woff2','.woff':'font/woff','.mp4':'video/mp4','.webm':'video/webm','.wav':'audio/wav','.mp3':'audio/mpeg'})[ext] || 'application/octet-stream';
}
let failurePhase = 'startup';
let failureDetail = null;
// Keep local failure details bounded and separate from the public classification.
const DIAGNOSTIC_PHASES = new Set(['startup','arguments','runtime_module_load','font_evidence','project_stage','vite_build','frame_export','browser_launch','page_load','render_wait','render_wait_timeout','renderer_state_authoring_model','renderer_state_authoring_protocol','renderer_state_webgl_unavailable','renderer_state_playback_protocol','renderer_state_invalid_scene','renderer_state_type_error','renderer_state_range_error','renderer_state_semwright_native','renderer_state_semwright_exporter','renderer_state_motion_core','renderer_state_motion_2d','renderer_state_before_first_frame','renderer_state_after_first_frame','renderer_state_error','renderer_log_authoring_model','renderer_log_authoring_protocol','renderer_log_webgl_unavailable','renderer_log_playback_protocol','renderer_log_invalid_scene','renderer_log_type_error','renderer_log_range_error','renderer_log_exporter_missing','renderer_log_async_property','renderer_log_error','render_result_error','render_result_aborted','render_result_unknown','render_nonzero','observation','finalize']);
let failureOutput = null;
let failureModule = null;
let failurePublication = null;
const FAILURE_JSON_MAX_BYTES = 64 * 1024;
const FAILURE_STACK_MAX_BYTES = 16 * 1024;
function boundedUtf8(value, maximum) {
  let bounded = Buffer.from(String(value ?? ''), 'utf8').subarray(0, maximum).toString('utf8');
  while (Buffer.byteLength(bounded, 'utf8') > maximum) bounded = bounded.slice(0, -1);
  return bounded;
}
function failureReceipt(error, errorClass, binding, module) {
  if (!DIAGNOSTIC_PHASES.has(errorClass) || !/^[a-f0-9]{64}$/.test(binding)) fail('invalid finite failure classification or binding');
  const names = new Set(['Error','TypeError','RangeError','SyntaxError','AggregateError','TimeoutError']);
  const codes = new Set(['ERR_MODULE_NOT_FOUND','MODULE_NOT_FOUND','ERR_DLOPEN_FAILED','EACCES','EPERM','ENOMEM']);
  const modules = new Set(['vite','motion_canvas_vite_plugin','playwright']);
  const receipt = {version:2,ok:false,render_input_digest:binding,error_class:errorClass,
    runtime_module:modules.has(module)?module:null,
    exception_name:names.has(error?.name)?error.name:'OtherError',
    exception_code:codes.has(error?.code)?error.code:null,
    local_stack_only:boundedUtf8(error?.stack ?? error, FAILURE_STACK_MAX_BYTES)};
  let bytes = Buffer.from(JSON.stringify(receipt)+'\n', 'utf8');
  while (bytes.length > FAILURE_JSON_MAX_BYTES && receipt.local_stack_only.length) {
    receipt.local_stack_only = receipt.local_stack_only.slice(0, Math.floor(receipt.local_stack_only.length / 2));
    bytes = Buffer.from(JSON.stringify(receipt)+'\n', 'utf8');
  }
  if (bytes.length > FAILURE_JSON_MAX_BYTES) fail('native failure receipt exceeds byte budget');
  return bytes;
}
async function writeFailureReceipt(error, errorClass, selected=failureOutput, module=failureModule) {
  if (!selected) return false;
  if (!/^[a-f0-9]{64}$/.test(selected.binding) || !/^render-[a-f0-9]{32}$/.test(selected.relative)) {
    fail('invalid native failure output binding');
  }
  const checked = await childOf(selected.root, selected.relative, 'native failure output');
  if (checked.root !== selected.root || checked.target !== selected.target
      || checked.target !== path.join(checked.root, selected.relative)
      || !(await fs.lstat(checked.target)).isDirectory()) fail('native failure output alias');
  const bytes = failureReceipt(error,errorClass,selected.binding,module);
  const handle = await fs.open(path.join(checked.target,'native-failure-receipt.json'),'wx',0o600);
  try { await handle.writeFile(bytes); await handle.sync(); } finally { await handle.close(); }
  return true;
}

function publishFailureOnce(error) {
  if (failurePublication !== null) return failurePublication;
  const errorClass = DIAGNOSTIC_PHASES.has(failurePhase) ? failurePhase : 'startup';
  const selected = failureOutput;
  const module = failureModule;
  // Store the attempt before asynchronous filesystem work. A failed publication
  // must not be replayed by the outer handler or replace the original exception.
  failurePublication = Promise.resolve().then(async () => {
    let diagnosticPersisted = false;
    try { diagnosticPersisted = await writeFailureReceipt(error,errorClass,selected,module); } catch {}
    return {errorClass,diagnosticPersisted};
  });
  return failurePublication;
}

// BEGIN NATIVE TEXT PIXEL CONFIG V1 (pure guard; no render or file operations).
function validateTextPixelObservationConfig(config) {
  const frames=config.textPixelObservationFrames;
  if(frames===undefined)return;
  if(!Array.isArray(frames)||frames.length===0||frames.length>7||config.authoring!==true
      ||!Number.isSafeInteger(config.width)||!Number.isSafeInteger(config.height)
      ||config.width<1||config.height<1||config.width>4096||config.height>4096
      ||config.width*config.height>1920*1080
      ||!Number.isSafeInteger(config.firstFrame)||!Number.isSafeInteger(config.endFrameExclusive)
      ||frames.some((frame,index)=>!Number.isSafeInteger(frame)||frame<config.firstFrame
        ||frame>=config.endFrameExclusive||(index>0&&frames[index-1]>=frame))) {
    fail('native text pixel sample roster differs from admitted authoring profile');
  }
}
// END NATIVE TEXT PIXEL CONFIG V1.

function chromiumHeadlessShellPath(chromeExecutable) {
  const match = /^(.*[\\/])chromium-(\d+)[\\/]chrome-win64[\\/]chrome\.exe$/.exec(chromeExecutable);
  if (!match) fail('unexpected Chromium executable layout');
  return path.join(`${match[1]}chromium_headless_shell-${match[2]}`, 'chrome-headless-shell-win64', 'chrome-headless-shell.exe');
}

async function main() {
  failurePhase = 'arguments'; notePhase();
  const a = args();
  const config = globalThis.__SEMWRIGHT_RENDER_INPUT__;
  if(!config||config.renderInputDigest!==a.config||!/^[a-f0-9]{64}$/.test(a.config))fail('render input binding absent or changed');
  validateTextPixelObservationConfig(config);
  const {root: outputRoot,target: output} = await childOf(a['output-root'], a['output-relative'], 'output');
  if (!/^render-[a-f0-9]{32}$/.test(a['output-relative'])
      || output !== path.join(outputRoot,a['output-relative'])
      || !(await fs.lstat(output)).isDirectory()) fail('native render output is not an ordinary unique child');
  failureOutput = {root:outputRoot,target:output,relative:a['output-relative'],binding:a.config};
  const runtimeRoot = await fs.realpath(process.cwd());
  // Driver Host intentionally clears ambient environment. Pin Playwright's
  // browser registry to this owner-granted runtime bundle before importing it.
  process.env.PLAYWRIGHT_BROWSERS_PATH = '0';
  failurePhase = 'runtime_module_load'; notePhase();
  failureModule = 'motion_canvas_vite_plugin'; noteModule();
  const lockBytes=await fs.readFile(await containedFile(runtimeRoot,path.join(runtimeRoot,'package-lock.json'),'dependency lock'));
  if(createHash('sha256').update(lockBytes).digest('hex')!==config.dependencyLockDigest)fail('dependency lock binding changed');
  const verifierBytes=await fs.readFile(await containedFile(runtimeRoot,path.join(runtimeRoot,'plugin-integrity.mjs'),'plugin verifier'));
  if(verifierBytes.length>8192||createHash('sha256').update(verifierBytes).digest('hex')!=='2f77b6f4e3ed440f7792dd9b772aa00131ca64895e9f24c49c29ab2c3de32662')fail('motion plugin verifier binding changed');
  const {verifyMotionCanvasPlugin}=await import('data:text/javascript;base64,'+verifierBytes.toString('base64'));
  const motionPluginEntry=import.meta.resolve('@semwright/motion-canvas-vite-plugin');
  await verifyMotionCanvasPlugin(runtimeRoot,lockBytes,motionPluginEntry);
  failureModule = 'vite'; noteModule();
  const {build,normalizePath} = await import('vite');
  failureModule = 'motion_canvas_vite_plugin'; noteModule();
  const {default:motionCanvasModule} = await import(motionPluginEntry);
  const motionCanvas = typeof motionCanvasModule === 'function' ? motionCanvasModule : motionCanvasModule.default;
  failureModule = 'playwright'; noteModule();
  const {firefox, chromium} = await import('playwright');
  // Inside the Windows AppContainer a browser cannot create the helper processes and IPC
  // channels a multi-process engine needs. Chromium can run every component in one process,
  // so Windows renders with it; Linux keeps the Firefox engine its goldens were recorded on.
  const engine = process.platform === 'win32' ? 'chromium' : 'firefox';
  failureModule = null;
  failurePhase = 'font_evidence'; notePhase();
  if(!Array.isArray(config.fontResourcePins)||config.fontResourcePins.length===0||config.fontResourcePins.length>128)fail('font resource pin budget');
  const resourceHash=createHash('sha256');
  for(const pin of config.fontResourcePins){
    safeRelative(pin.path,'font resource');
    const bytes=await fs.readFile(await containedFile(runtimeRoot,path.join(runtimeRoot,pin.path),'font resource'));
    if(bytes.length===0||bytes.length>16*1024*1024||createHash('sha256').update(bytes).digest('hex')!==pin.sha256)fail('font resource binding changed');
    resourceHash.update(pin.path);resourceHash.update(Buffer.from([0]));resourceHash.update(pin.sha256);resourceHash.update(Buffer.from([0]));
  }
  const managedFonts = validateManagedFontConfig(config.managedFonts??[]);
  const {target: project} = await childOf(a['project-root'], a['project-relative'], 'project');
  await verifyManagedFontFiles(project,managedFonts);
  for(const font of managedFonts){
    resourceHash.update(Buffer.from('managed-font\0'));
    resourceHash.update(font.path);resourceHash.update(Buffer.from([0]));
    resourceHash.update(font.sha256);resourceHash.update(Buffer.from([0]));
  }
  if(resourceHash.digest('hex')!==config.fontResourcesDigest)fail('font resource digest binding changed');
  if(config.authoring) config.fontEvidence=[...await pinnedFontEvidence(runtimeRoot),...managedFonts];
  const fontconfigRoot = await fs.realpath(a['fontconfig-root']);
  if (!(await fs.stat(fontconfigRoot)).isDirectory()) fail('fontconfig root is not a directory');
  // The full Chrome binary starts Crashpad unconditionally, and Crashpad's global named pipe is
  // denied inside the AppContainer. The headless shell build of the same revision has no crash
  // reporter unless asked for one, so Windows renders with it.
  const browserPath = engine === 'chromium' ? chromiumHeadlessShellPath(chromium.executablePath()) : firefox.executablePath();
  const browser = await containedFile(runtimeRoot, browserPath, `${engine} executable`);
  const work = await fs.mkdtemp(path.join(os.tmpdir(), 'semwright-motion-render-'));
  const dist = path.join(work, '.semwright-render-dist');
  let context; let page; let cancelling = false;
  const diagnostics = [];
  const note = (kind, message) => { if (diagnostics.length < 32) diagnostics.push({kind,message:String(message).slice(0,512)}); };
  const cleanup = async () => { try { await context?.close(); } catch {} await fs.rm(work, {recursive:true,force:true}).catch(()=>{}); };
  const cancel = async () => { if (cancelling) return; cancelling = true; try { await page?.evaluate(() => window.__SEMWRIGHT_RENDER__?.abort()); } catch {} await cleanup(); process.exitCode = 130; };
  process.once('SIGTERM', cancel); process.once('SIGINT', cancel);
  try {
    failurePhase = 'project_stage'; notePhase();
    await fs.cp(project, work, {recursive:true,dereference:false,errorOnExist:false});
    await verifyManagedFontFiles(work,managedFonts);
    await fs.rm(path.join(work, 'node_modules'), {recursive:true,force:true});
    if (process.platform !== 'win32') await fs.symlink(path.join(runtimeRoot, 'node_modules'), path.join(work, 'node_modules'), 'dir');
    await fs.writeFile(path.join(work, 'semwright-render.html'), '<!doctype html><meta charset="utf-8"><script type="module" src="/semwright-entry.js"></script>');
    await fs.writeFile(path.join(work, 'semwright-entry.js'), "import 'virtual:semwright-render';\n");
    const projectEntry=path.join(work,'src/project.ts');
    const renderEntry=path.join(work,'semwright-render.html');
    failurePhase = 'vite_build'; notePhase();
    await build({root:work,configFile:false,logLevel:'error',base:'/',...(process.platform==='win32'?{resolve:{preserveSymlinks:true}}:{}),plugins:[motionCanvas({project:normalizePath(projectEntry),editor:path.join(runtimeRoot,'stub-editor/main.js'),buildForEditor:true,settingsFile:'.semwright-settings.json'}),harnessPlugin(config,renderEntry),...(process.platform==='win32'?[runtimeModulesPlugin(runtimeRoot)]:[])],build:{outDir:dist,emptyOutDir:true,rollupOptions:{input:renderEntry}}});
    failurePhase = 'frame_export'; notePhase();
    await fs.mkdir(path.join(output, 'frames'), {recursive:true});
    if (!['landlock-bwrap-v1','windows-appcontainer-job-v1'].includes(process.env.SEMWRIGHT_DRIVER_SANDBOX)) fail('renderer requires the Semwright Driver Host sandbox');
    const profile = path.join(work, `.semwright-${engine}-profile`);
    failurePhase = 'browser_launch'; notePhase();
    const launchEnv = {
        ...process.env,
        FONTCONFIG_PATH:fontconfigRoot,
        FONTCONFIG_FILE:path.join(fontconfigRoot,'fonts.conf'),
        TMPDIR:output,
        TMP:output,
        TEMP:output,
        XDG_CACHE_HOME:path.join(output,'.cache'),
        XDG_CONFIG_HOME:path.join(output,'.config'),
        XDG_DATA_HOME:path.join(output,'.data'),
        MOZ_ASSUME_USER_NS:'0',
        MOZ_DISABLE_CONTENT_SANDBOX:'1',
    };
    if (process.platform === 'win32') await installWindowsNullFreeSpawn();
    try {
      context = engine === 'chromium'
        ? await chromium.launchPersistentContext(profile, {
          headless:true,
          executablePath:browser,
          viewport:{width:config.width,height:config.height},
          serviceWorkers:'block',
          // The Driver Host sandbox is the isolation boundary; the browser's own sandbox
          // would need child processes the AppContainer forbids.
          chromiumSandbox:false,
          args:['--single-process','--no-zygote','--disable-gpu','--in-process-gpu',
            '--enable-features=NetworkServiceInProcess2','--disable-features=NetworkServiceSandbox',
            // Crashpad creates a global named pipe, which the AppContainer denies and Chrome
            // treats as fatal; crash reporting has no use inside the render sandbox anyway.
            '--disable-breakpad','--disable-crash-reporter','--disable-crashpad-for-testing','--no-first-run',
            '--disable-background-networking','--disable-component-update',
            '--enable-logging=stderr','--log-level=0'],
          env:{...launchEnv,CHROME_HEADLESS:'1'},
        })
        : await firefox.launchPersistentContext(profile, {
          headless:true,
          executablePath:browser,
          viewport:{width:config.width,height:config.height},
          serviceWorkers:'block',
          firefoxUserPrefs:{'dom.ipc.forkserver.enable':false},
          env:launchEnv,
        });
    } catch (error) {
      if (process.platform === 'win32') await windowsSpawnProbe(browser, launchEnv).catch(() => {});
      throw error;
    }
    page = context.pages()[0];
    if (!page) fail('browser persistent context exposed no startup page');
    page.on('pageerror', error => note('pageerror', error));
    page.on('console', message => { if (['error','warning'].includes(message.type())) note(`console:${message.type()}`, message.text()); });
    const written = new Set();
    const canvasColorRecords = new Map();
    let observationBytes=0;
    const observationHash=createHash('sha256');
    let observationCount=0;
    if(config.authoring) await fs.writeFile(path.join(output,'native-observations.ndjson'),'',{flag:'wx'});
    await page.exposeBinding('__SEMWRIGHT_TEXT_DIGEST__', async (_source, text) => {
      if (typeof text !== 'string' || Buffer.byteLength(text, 'utf8') > 65_536) fail('invalid text digest payload');
      return createHash('sha256').update(Buffer.from(text, 'utf8')).digest('hex');
    });
    await page.exposeBinding('__SEMWRIGHT_EXPORT_FRAME__', async (_source, payload) => {
      if (!payload || !Number.isSafeInteger(payload.frame) || payload.frame < config.firstFrame || payload.frame >= config.endFrameExclusive || typeof payload.data !== 'string' || !payload.data.startsWith('data:image/png;base64,')) fail('invalid frame payload');
      if (written.has(payload.frame)) fail('duplicate frame payload');
      const bytes = Buffer.from(payload.data.slice('data:image/png;base64,'.length), 'base64');
      if (bytes.length < 8 || bytes.length > 32 * 1024 * 1024 || bytes.subarray(0,8).toString('hex') !== '89504e470d0a1a0a') fail('invalid PNG payload');
      const actual=payload.canvas_color;
      if(!actual||typeof actual!=='object'||Array.isArray(actual)
          ||Object.keys(actual).sort().join(',')!=='alpha,api,color_space,height,width'
          ||actual.api!=='CanvasRenderingContext2D.getContextAttributes'
          ||!['srgb','display-p3'].includes(actual.color_space)||typeof actual.alpha!=='boolean'
          ||!Number.isSafeInteger(actual.width)||!Number.isSafeInteger(actual.height)
          ||actual.width<1||actual.width>4096||actual.height<1||actual.height>4096)fail('native canvas color observation incomplete');
      canvasColorRecords.set(payload.frame,{index:payload.frame-config.firstFrame,frame:payload.frame,
        png_sha256:createHash('sha256').update(bytes).digest('hex'),canvas:actual});
      written.add(payload.frame);
      if(config.authoring){
        if(!payload.observation||payload.observation.frame!==payload.frame)fail('native observation/frame mismatch');
        const line=Buffer.from(JSON.stringify(payload.observation)+'\n','utf8');
        observationBytes+=line.length;
        if(line.length>524288||observationBytes>64*1024*1024)fail('native observation byte budget exceeded');
        observationHash.update(line);observationCount++;
        await fs.appendFile(path.join(output,'native-observations.ndjson'),line);
      }
      await fs.writeFile(path.join(output, 'frames', `${String(payload.frame).padStart(6,'0')}.png`), bytes, {flag:'wx'});
    });
    await page.route('**/*', async route => {
      const url = new URL(route.request().url());
      if (url.hostname !== 'semwright.invalid') return route.abort('blockedbyclient');
      let rel = decodeURIComponent(url.pathname.replace(/^\/+/, '')) || 'semwright-render.html';
      if (rel.includes('..') || rel.includes('\\') || path.isAbsolute(rel)) return route.abort('blockedbyclient');
      const file = path.resolve(dist, rel);
      if (!file.startsWith(path.resolve(dist) + path.sep) && file !== path.resolve(dist, 'semwright-render.html')) return route.abort('blockedbyclient');
      try { const body = await fs.readFile(file); await route.fulfill({status:200,body,contentType:contentType(file)}); }
      catch { await route.fulfill({status:404,body:'not found',contentType:'text/plain'}); }
    });
    failurePhase = 'page_load'; notePhase();
    await page.goto('http://semwright.invalid/semwright-render.html', {waitUntil:'domcontentloaded',timeout:config.timeoutMs});
    failurePhase = 'render_wait';
    try {
      await page.waitForFunction(() => window.__SEMWRIGHT_RENDER__?.state?.done === true, undefined, {timeout:config.timeoutMs});
    } catch (error) {
      failurePhase='render_wait_timeout';
      throw error;
    }
    const state = await page.evaluate(() => window.__SEMWRIGHT_RENDER__.state);
    if (state.error) {
      const allowedStateClasses=new Set(['renderer_state_authoring_model','renderer_state_authoring_protocol','renderer_state_webgl_unavailable','renderer_state_playback_protocol','renderer_state_invalid_scene','renderer_state_type_error','renderer_state_range_error','renderer_state_semwright_native','renderer_state_semwright_exporter','renderer_state_motion_core','renderer_state_motion_2d','renderer_state_before_first_frame','renderer_state_after_first_frame','renderer_state_error']);
      const allowedLogClasses=new Set(['renderer_log_authoring_model','renderer_log_authoring_protocol','renderer_log_webgl_unavailable','renderer_log_playback_protocol','renderer_log_invalid_scene','renderer_log_type_error','renderer_state_semwright_native','renderer_state_semwright_exporter','renderer_state_motion_core','renderer_state_motion_2d','renderer_log_range_error','renderer_log_exporter_missing','renderer_log_async_property','renderer_log_error']);
      const stateClass=allowedStateClasses.has(state.errorClass)?state.errorClass:'renderer_state_error';
      const logClass=allowedLogClasses.has(state.rendererLogClass)?state.rendererLogClass:null;
      failurePhase=stateClass==='renderer_state_error'&&logClass?logClass:stateClass;
      failureDetail=typeof state.typeErrorDetail==='string'?state.typeErrorDetail:null;
      fail(`renderer failed: ${state.error}`);
    }
    if (state.result !== 0) {
      if(state.result===2)failurePhase='render_result_aborted';
      else if(state.result===1)failurePhase=state.rendererLogClass??'render_result_error';
      else failurePhase='render_result_unknown';
      failureDetail=typeof state.typeErrorDetail==='string'?state.typeErrorDetail:null;
      fail(`renderer result ${state.result}; renderer_log_local=${JSON.stringify(state.rendererLogDiagnostic)}; state=${JSON.stringify(state)} diagnostics=${JSON.stringify(diagnostics)}`);
    }
    failurePhase = 'observation';
    if (!state.fontReadiness || state.fontReadiness.observed_before_renderer_render !== true
        || state.fontReadiness.status_after_ready !== 'loaded'
        || state.fontReadiness.requests?.length !== 5+managedFonts.reduce((sum,font)=>sum+font.weights.length,0)) fail('native font readiness observation incomplete');
    const fontReceipt = {version:1,render_input_digest:config.renderInputDigest,
      font_resources_sha256:config.fontResourcesDigest,first_frame:config.firstFrame,
      end_frame_exclusive:config.endFrameExclusive,fps_num:config.fpsNum,fps_den:config.fpsDen,
      authoring:config.authoring === true,readiness:state.fontReadiness,managed_fonts:managedFonts,
      scope:'actual native browser readiness; local receipt only, no reference bitmap identity claim'};
    const fontReceiptBytes=Buffer.from(JSON.stringify(fontReceipt)+'\n','utf8');
    if(fontReceiptBytes.length>32768)fail('native font readiness receipt exceeds bounds');
    const fontReceiptFile=await fs.open(path.join(output,'font-readiness-receipt.json'),'wx',0o600);
    try { await fontReceiptFile.writeFile(fontReceiptBytes); await fontReceiptFile.sync(); }
    finally { await fontReceiptFile.close(); }
    if(config.authoring){
      if(observationCount!==config.endFrameExclusive-config.firstFrame)fail('native observation count incomplete');
      await fs.writeFile(path.join(output,'native-observations-receipt.json'),JSON.stringify({version:1,render_input_digest:config.renderInputDigest,font_resources_sha256:config.fontResourcesDigest,sha256:observationHash.digest('hex'),bytes:observationBytes,frames:observationCount,fps_num:config.fpsNum,fps_den:config.fpsDen}),{flag:'wx'});
    }
    if(canvasColorRecords.size!==config.endFrameExclusive-config.firstFrame)fail('native canvas color observation count mismatch');
    const canvasColors=Buffer.from(JSON.stringify({schema:'semwright.motion-canvas-context-color/1',
      render_input_digest:config.renderInputDigest,
      frames:[...canvasColorRecords.entries()].sort((a,b)=>a[0]-b[0]).map(entry=>entry[1])})+'\n','utf8');
    if(canvasColors.length>16*1024*1024)fail('native canvas color observation exceeds bounds');
    const canvasColorsFile=await fs.open(path.join(output,'canvas-color-observations.json'),'wx',0o600);
    try { await canvasColorsFile.writeFile(canvasColors); await canvasColorsFile.sync(); }
    finally { await canvasColorsFile.close(); }
    failurePhase = 'finalize';
    const files = (await fs.readdir(path.join(output,'frames'))).sort();
    process.stdout.write(JSON.stringify({ok:true,renderer:`motion-canvas-core-renderer-v3.17.2-${engine}`,lastFrame:state.frame,files:files.map(file=>`frames/${file}`)})+'\n');
  } catch (error) {
    // Browser cleanup may never settle; retain the first error before entering it.
    await publishFailureOnce(error);
    throw error;
  } finally { await cleanup(); }
}
main().catch(async error => {
  const {errorClass,diagnosticPersisted} = await publishFailureOnce(error);
  process.stdout.write(JSON.stringify({ok:false,errorClass,detail:failureDetail,diagnosticPersisted})+'\n');
  // Host-private stderr: the renderer's own fixed check message, or only an allowlisted
  // system error code, never paths or third-party text.
  const ownCheck = error?.semwrightOwned === true ? String(error.message).slice(0, 160) : null;
  const systemCode = ['ENOENT','EACCES','EPERM','EINVAL','ENOTDIR','EISDIR','ELOOP','EBUSY','UNKNOWN'].includes(error?.code) ? error.code : null;
  process.stderr.write(JSON.stringify({ok:false,errorClass,diagnosticPersisted,ownCheck,systemCode})+'\n');
  process.exitCode = 1;
});
