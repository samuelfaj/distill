// Render one frame of a benchmark page at t=7s to a PNG.
// Usage: node render.mjs <index.html | project dir> <out.png> [seconds]
import { createRequire } from 'node:module';
import { existsSync, mkdirSync, readdirSync, statSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';

const require = createRequire(import.meta.url);
const PLAYWRIGHT_FALLBACK = '/Users/samuelfajreldines/dev/jev-build/benchmark/eiffel/auto';

function loadPlaywright(target) {
  const candidates = [resolve(target), PLAYWRIGHT_FALLBACK, process.cwd()];
  for (const base of candidates) {
    try {
      return require(require.resolve('playwright', { paths: [base] }));
    } catch {}
  }
  return require('playwright');
}

function findHtml(target) {
  if (target.endsWith('.html')) return resolve(target);
  const root = join(target, 'index.html');
  if (existsSync(root)) return root;
  const matches = [];
  const walk = (dir, depth) => {
    if (depth > 4) return;
    for (const name of readdirSync(dir)) {
      if (name === 'node_modules' || name.startsWith('.')) continue;
      const path = join(dir, name);
      if (statSync(path).isDirectory()) walk(path, depth + 1);
      else if (name.endsWith('.html')) matches.push([depth, path]);
    }
  };
  walk(target, 0);
  matches.sort((a, b) => a[0] - b[0] || a[1].localeCompare(b[1]));
  return matches.length ? matches[0][1] : null;
}

const [target, outPath, secondsArg] = process.argv.slice(2);
if (!target || !outPath) {
  console.error('usage: node render.mjs <index.html | project dir> <out.png> [seconds]');
  process.exit(2);
}
const seconds = Number(secondsArg ?? 7);
const html = findHtml(resolve(target));
if (!html) {
  console.error(`no HTML found under ${target}`);
  process.exit(1);
}

mkdirSync(dirname(resolve(outPath)), { recursive: true });
const { chromium } = loadPlaywright(target);
const launchOptions = {
  args: ['--use-gl=angle', '--use-angle=metal', '--enable-unsafe-swiftshader', '--ignore-gpu-blocklist'],
};
let browser;
try {
  browser = await chromium.launch(launchOptions);
} catch (error) {
  if (!/Executable doesn't exist/.test(String(error))) throw error;
  console.error('bundled chromium missing; falling back to system Chrome');
  browser = await chromium.launch({ ...launchOptions, channel: 'chrome' });
}
try {
  const page = await browser.newPage({ viewport: { width: 1280, height: 720 } });
  const errors = [];
  page.on('console', (m) => { if (m.type() === 'error') errors.push(`${m.type()}: ${m.text()}`); });
  page.on('pageerror', (e) => errors.push('pageerror: ' + e.message));
  page.setDefaultTimeout(180000);
  await page.goto(pathToFileURL(html).href + '?capture');
  await page.waitForFunction(
    () => (typeof window.ready === 'boolean' ? window.ready : typeof window.renderAt === 'function'),
    null,
    { timeout: 180000 },
  );
  const renderAtKind = await page.evaluate(() => typeof window.renderAt);
  if (renderAtKind !== 'function') {
    throw new Error('page does not expose window.renderAt');
  }
  const shot = await page.evaluate(async (t) => {
    await window.renderAt(t);
    const canvas = document.querySelector('canvas');
    if (canvas) {
      const gl = canvas.getContext('webgl2') || canvas.getContext('webgl');
      if (gl) gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, new Uint8Array(4));
      return canvas.toDataURL('image/png');
    }
    return null;
  }, seconds);
  if (shot) {
    writeFileSync(resolve(outPath), Buffer.from(shot.split(',')[1], 'base64'));
  } else {
    await page.screenshot({ path: resolve(outPath) });
  }
  console.log(`rendered ${html} at t=${seconds} -> ${outPath}${errors.length ? ` (${errors.length} console errors)` : ''}`);
  for (const error of errors.slice(0, 5)) console.error(error);
} finally {
  await browser.close();
}
