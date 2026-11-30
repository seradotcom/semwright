// Run explicitly with the installed runtime dependencies and Playwright Firefox.
// The optional Chrome channel selects a separately installed browser.
import assert from 'node:assert/strict';
import {fileURLToPath} from 'node:url';
import {build} from 'esbuild'; // Pinned by Vite in the runtime lockfile.
import {chromium, firefox} from 'playwright';

const chrome = process.argv[2] === '--chrome';
assert.equal(process.argv.length, chrome ? 3 : 2, 'usage: node native-shot-visibility-dom-focal.mjs [--chrome]');
const {outputFiles: [bundle]} = await build({
  entryPoints: [fileURLToPath(new URL('./native-shot-visibility-focal.ts', import.meta.url))],
  bundle: true, write: false, platform: 'browser', format: 'esm',
});
const browser = chrome
  ? await chromium.launch({channel: 'chrome', headless: true})
  : await firefox.launch({headless: true});
const origin = 'http://127.0.0.1';
const html = '<!doctype html><meta charset="utf-8"><script type="module" src="/fixture.js"></script>';

try {
  const context = await browser.newContext({serviceWorkers: 'block'});
  await context.route('**/*', route => {
    const request = route.request();
    if (request.method() !== 'GET') return route.abort();
    switch (request.url()) {
      case origin + '/': return route.fulfill({contentType: 'text/html', body: html});
      case origin + '/fixture.js':
        return route.fulfill({contentType: 'text/javascript', body: bundle.text});
      default: return route.abort();
    }
  });
  let cases = 0;
  for (const [fpsNum, fpsDen] of [[30, 1], [30_000, 1_001]]) {
    for (const [cutFrame, endFrame] of [[1, 4], [1, 2], [4, 5], [1.5, 2], [1.5, 4]]) {
      const options = {fpsNum, fpsDen, cutFrame, endFrame};
      const page = await context.newPage();
      page.setDefaultTimeout(15_000);
      try {
        await page.goto(origin + '/');
        await page.waitForFunction(() => typeof window.observeShotCut === 'function');
        let deadline;
        const result = await Promise.race([
          page.evaluate(input => window.observeShotCut(input), options),
          new Promise((_, reject) => {
            deadline = setTimeout(() => reject(new Error('shot observation timed out')), 15_000);
          }),
        ]).finally(() => clearTimeout(deadline));
        const expected = Array.from({length: endFrame}, (_, frame) =>
          frame < cutFrame ? [240, 32, 32, 255] : [32, 240, 32, 255]);
        assert.deepEqual(result.pixels, expected, 'shot colors at ' + JSON.stringify(options));
        assert.equal(result.lastFixedFrame, endFrame - 1, 'visibility must not extend the scene');
        cases++;
      } finally {
        await page.close();
      }
    }
  }
  assert.equal(cases, 10);
  process.stdout.write('PASS ' + cases + ' shot visibility cases\n');
} finally {
  await browser.close();
}
