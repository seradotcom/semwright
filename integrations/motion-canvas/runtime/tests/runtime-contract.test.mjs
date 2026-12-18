import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';

const pkg = JSON.parse(fs.readFileSync(new URL('../package.json', import.meta.url)));
const render = fs.readFileSync(new URL('../render.mjs', import.meta.url), 'utf8');
const nativeAuthoring = fs.readFileSync(new URL('../../../composition/motion/native.ts', import.meta.url), 'utf8');

test('runtime dependencies use exact versions', () => {
  for (const [name, version] of Object.entries({...pkg.dependencies, ...pkg.devDependencies})) {
    if (name === '@semwright/motion-canvas-vite-plugin') {
      assert.equal(version, 'file:vendor/semwright-motion-canvas-vite-plugin-3.17.2-semwright.1.tgz');
      const lock = JSON.parse(fs.readFileSync(new URL('../package-lock.json', import.meta.url)));
      const provenance = JSON.parse(fs.readFileSync(new URL('../vendor/motion-canvas-vite-plugin.provenance.json', import.meta.url)));
      const pinned = lock.packages['node_modules/' + name];
      assert.equal(pinned.version, '3.17.2-semwright.1');
      assert.equal(pinned.resolved, version);
      assert.equal(pinned.integrity, provenance.archive.integrity);
      assert.match(pinned.integrity, /^sha512-[A-Za-z0-9+/]{86}==$/);
      assert.notEqual(pinned.link, true);
    } else {
      assert.match(version, /^\d+\.\d+\.\d+$/, `${name} must use an exact version`);
    }
  }
  assert.equal(pkg.engines.node, '22.22.0');
  assert.equal(pkg.dependencies['@motion-canvas/core'], '3.17.2');
  assert.equal(pkg.dependencies.playwright, '1.61.1');
});

test('render harness is bound to Driver Host, runtime-bundle browser, and local origin', () => {
  assert.ok(render.includes('SEMWRIGHT_DRIVER_SANDBOX'));
  assert.ok(render.includes('landlock-bwrap-v1'));
  assert.ok(render.includes('windows-appcontainer-job-v1'));
  assert.ok(render.includes("if (process.platform !== 'win32') await fs.symlink(path.join(runtimeRoot, 'node_modules'), path.join(work, 'node_modules'), 'dir');"));
  assert.ok(render.includes('runtimeModulesPlugin(runtimeRoot)'));
  assert.ok(render.includes('buildForEditor:true'));
  assert.ok(render.includes('project:normalizePath(projectEntry)'));
  assert.ok(render.includes("await import(motionPluginEntry)"));
  assert.ok(render.includes('firefox.launchPersistentContext'));
  assert.ok(render.includes('context.pages()[0]'));
  assert.ok(!render.includes('context.newPage()'));
  assert.ok(render.includes('const runtimeRoot = await fs.realpath(process.cwd())'));
  assert.ok(render.includes("const fs = process.platform === 'win32' ? {...fsPromises, realpath: windowsRealpath, cp: windowsCopyTree} : fsPromises;"));
  assert.ok(render.includes("process.env.PLAYWRIGHT_BROWSERS_PATH = '0'"));
  assert.ok(render.includes("await import('playwright')"));
  assert.ok(render.includes("containedFile(runtimeRoot, browserPath, `${engine} executable`)"));
  assert.ok(render.includes('chromiumHeadlessShellPath(chromium.executablePath())'));
  // Only the Windows AppContainer selects the single-process Chromium engine.
  assert.ok(render.includes("const engine = process.platform === 'win32' ? 'chromium' : 'firefox';"));
  assert.ok(render.includes('chromium.launchPersistentContext'));
  assert.ok(render.includes("'--disable-gpu','--enable-features=NetworkServiceInProcess2'"));
  assert.ok(render.includes('chromiumSandbox:false'));
  assert.ok(render.includes('executablePath:browser'));
  assert.ok(!render.includes('a.browser'));
  assert.ok(render.includes("'project-root'"));
  assert.ok(render.includes("'output-root'"));
  assert.ok(render.includes("'fontconfig-root'"));
  assert.ok(render.includes('escapes owner-granted root'));
  assert.ok(render.includes('escapes runtime bundle'));
  assert.ok(render.includes("MOZ_DISABLE_CONTENT_SANDBOX:'1'"));
  assert.ok(render.includes("'dom.ipc.forkserver.enable':false"));
  // Firefox stays multi-process; the single-process path is Chromium on Windows only.
  assert.ok(!render.includes('MOZ_FORCE_DISABLE_E10S'));
  assert.ok(!render.includes('MOZ_WEBRENDER'));
  assert.ok(!render.includes('connectOverCDP'));
  assert.ok(render.includes('semwright.invalid'));
  assert.ok(render.includes('undefined, {timeout:config.timeoutMs}'));
  assert.ok(render.includes("route.abort('blockedbyclient')"));
});

test('render harness retains bounded diagnostics when browser rendering stalls', () => {
  assert.ok(render.includes("phase:'created'"));
  assert.ok(render.includes("failurePhase='render_wait_timeout'"));
  assert.ok(render.includes('diagnostics.length < 32'));
});

test('renderer TypeErrors expose only allowlisted stack origins and normalized hints', () => {
  assert.ok(render.includes('function classifyLogStack(payload)'));
  assert.ok(render.includes('function classifyTypeErrorDetail(message)'));
  assert.ok(render.includes("'read:'+match[1]"));
  assert.ok(render.includes("'set:'+match[1]"));
  assert.ok(render.includes("'not_function:'+match[1]"));
  assert.ok(render.includes("(?:can't|Can't) access property"));
  assert.ok(render.includes('message.length>512'));
  assert.ok(render.includes('detail:failureDetail'));
  assert.equal((render.match(/failureDetail=typeof state\.typeErrorDetail/g) ?? []).length, 2);
  assert.ok(render.includes("stack.includes('semwright-authoring-native')"));
  assert.ok(render.includes("stack.includes('semwright-exporter')"));
  assert.ok(render.includes("stack.includes('@motion-canvas/core')"));
  assert.ok(render.includes("stack.includes('@motion-canvas_core')"));
  assert.ok(render.includes("stack.includes('@motion-canvas/2d')"));
  assert.ok(render.includes("stack.includes('@motion-canvas_2d')"));
  for (const classification of [
    'renderer_state_semwright_native',
    'renderer_state_semwright_exporter',
    'renderer_state_motion_core',
    'renderer_state_motion_2d',
  ]) {
    assert.ok(render.includes(classification));
  }
  assert.ok(!render.includes('renderer_log_type_error_semwright_native'));
  assert.ok(!render.includes('renderer_log_type_error_motion_core'));
});

test('authoring font evidence is derived from pinned Fontsource resources and browser readiness', () => {
  assert.equal(pkg.dependencies['@fontsource-variable/instrument-sans'], '5.3.0');
  assert.equal(pkg.dependencies['@fontsource/ibm-plex-mono'], '5.3.0');
  assert.ok(render.includes('pinnedFontEvidence'));
  assert.ok(render.includes('unicode-range'));
  assert.ok(render.includes('await fonts.ready'));
  assert.ok(render.includes('await loadPinnedFontFaces(document.fonts'));
  assert.ok(render.includes("if (fonts.check(descriptor, requestedSample) !== true) throw new Error('pinned font check failed after load');"));
  assert.ok(render.includes("if (fonts.check(descriptor, request.sample) !== true) throw new Error('pinned font check failed after ready');"));
  assert.ok(render.includes('font_resources_sha256'));
  assert.ok(!render.includes('font_ready:known(true)'));
});

test('native styled text preserves Motion Canvas public Txt layout contract', () => {
  assert.ok(nativeAuthoring.includes('new Txt({text:r.text'));
  assert.ok(!nativeAuthoring.includes('TxtLeaf'));
  assert.ok(nativeAuthoring.includes("case 'fixed':if(!(n instanceof Txt))n.layout(false)"));
});

test('native observation never forces layout geometry before the native draw', () => {
  const renderIndex=nativeAuthoring.indexOf('const result=observeNativeRender(n,context,reg,()=>render(context));');
  const matrixIndex=nativeAuthoring.indexOf('const matrix=context.getTransform().multiply(n.localToParent());');
  const bboxIndex=nativeAuthoring.indexOf('const box=n.cacheBBox();');
  assert.ok(renderIndex>=0);
  assert.ok(matrixIndex>renderIndex);
  assert.ok(bboxIndex>matrixIndex);
  assert.ok(nativeAuthoring.includes('reg.rendered.add(id)'));
  assert.ok(nativeAuthoring.includes("drawn:rendered"));
  assert.ok(!nativeAuthoring.includes('local_size:n instanceof Layout&&n.width()>0'));
});

test('terminal authored shots stay visible through the final half-open frame', () => {
  assert.match(nativeAuthoring, /if\(begin>lastTick\+1e-9\)return;/);
  assert.match(nativeAuthoring, /if\(finish<=lastTick\+1e-9\)\{\s*yield\* atNativeFrame\(finish\);\s*root\.opacity\(0\);/);
  assert.ok(nativeAuthoring.includes("time<sec(r.data.end)-1e-9"));
});

test('native text probe normalizes DOMRectList before iteration', () => {
  assert.ok(nativeAuthoring.includes('Array.from(range.getClientRects())'));
  assert.ok(!nativeAuthoring.includes('[...range.getClientRects()]'));
});

test('native text digests use the bounded Node harness binding, not browser WebCrypto', () => {
  assert.ok(render.includes("page.exposeBinding('__SEMWRIGHT_TEXT_DIGEST__'"));
  assert.ok(render.includes("Buffer.byteLength(text, 'utf8') > 65_536"));
  assert.ok(render.includes("createHash('sha256').update(Buffer.from(text, 'utf8')).digest('hex')"));
  assert.ok(nativeAuthoring.includes('globalThis.__SEMWRIGHT_TEXT_DIGEST__'));
  assert.ok(nativeAuthoring.includes('native text digest binding unavailable'));
  assert.ok(!nativeAuthoring.includes('crypto.subtle.digest'));
});
