// Run: node crates/cito-native/tests/support/site-visual-audit.mjs
// Requires Playwright (or PLAYWRIGHT_MODULE) and Chromium (or CHROMIUM_EXECUTABLE).
// Serves only site/ on loopback; writes DPR 2 PNGs to CITO_SITE_CAPTURES or /tmp/cito-v134-signoff/final.
import assert from 'node:assert/strict';
import {createReadStream, existsSync} from 'node:fs';
import {mkdir, realpath, stat} from 'node:fs/promises';
import {createServer} from 'node:http';
import {createRequire} from 'node:module';
import {homedir} from 'node:os';
import {extname, join, sep} from 'node:path';

const require = createRequire(import.meta.url);
const cachedModule = join(homedir(), '.pi/agent/cache/ui-verify-deps/node_modules/playwright-core');
const modulePath = process.env.PLAYWRIGHT_MODULE ?? ['playwright', 'playwright-core', cachedModule]
  .find(candidate => { try { require.resolve(candidate); return true; } catch { return false; } });
assert.ok(modulePath, 'Install Playwright or set PLAYWRIGHT_MODULE');
const {chromium} = require(modulePath);
const cachedChromium = join(homedir(), 'Library/Caches/ms-playwright/chromium_headless_shell-1255/chrome-headless-shell-mac-arm64/chrome-headless-shell');
const executablePath = process.env.CHROMIUM_EXECUTABLE ?? (existsSync(cachedChromium) ? cachedChromium : undefined);
const output = process.env.CITO_SITE_CAPTURES ?? '/tmp/cito-v134-signoff/final';
const site = await realpath(new URL('../../../../site/', import.meta.url));
const pages = ['index.html', ...['guide', 'hosting', 'plugins', 'architecture'].map(name => `docs/${name}.html`)];
const viewports = [{width: 1440, height: 900}, {width: 1024, height: 800}, {width: 402, height: 874}, {width: 390, height: 844}];
const hostingBreakpoint = {width: 1080, height: 800};
const mime = {'.html': 'text/html; charset=utf-8', '.css': 'text/css', '.js': 'text/javascript', '.png': 'image/png', '.svg': 'image/svg+xml', '.woff2': 'font/woff2'};

const server = createServer(async (req, res) => {
  try {
    const pathname = decodeURIComponent(new URL(req.url, 'http://localhost').pathname);
    const file = await realpath(join(site, pathname === '/' ? '/index.html' : pathname));
    if (!file.startsWith(site + sep) || !(await stat(file)).isFile()) throw Error('Not a site file');
    res.setHeader('Content-Type', mime[extname(file)] ?? 'application/octet-stream');
    createReadStream(file).on('error', error => res.destroy(error)).pipe(res);
  } catch {
    res.writeHead(404).end();
  }
});
await new Promise((resolve, reject) => {
  server.once('error', reject);
  server.listen(0, '127.0.0.1', resolve);
});
const origin = `http://127.0.0.1:${server.address().port}`;

function trackErrors(page, issues) {
  page.on('console', msg => { if (msg.type() === 'error') issues.push(`console: ${msg.text()}`); });
  page.on('pageerror', error => issues.push(`page: ${error.message}`));
  page.on('requestfailed', req => issues.push(`request: ${req.url()} (${req.failure()?.errorText})`));
  page.on('response', res => { if (res.status() >= 400) issues.push(`HTTP ${res.status()}: ${res.url()}`); });
}

// Use native SVG units, transforming text bounds into each rectangle's local axes.
function measureSvg() {
  const issues = [];
  let checked = 0, minX = Infinity, minY = Infinity;
  for (const svg of document.querySelectorAll('svg')) {
    if (!svg.getBoundingClientRect().width) continue;
    const rects = [...svg.querySelectorAll('rect')].map(rect => ({rect, box: rect.getBBox()}))
      .sort((a, b) => a.box.width * a.box.height - b.box.width * b.box.height);
    for (const text of svg.querySelectorAll('text')) {
      const {x, y, width, height} = text.getBBox();
      const ctm = text.getCTM();
      for (const {rect, box} of rects) {
        const transform = rect.getCTM().inverse().multiply(ctm);
        const center = new DOMPoint(x + width / 2, y + height / 2).matrixTransform(transform);
        if (center.x < box.x || center.x > box.x + box.width || center.y < box.y || center.y > box.y + box.height) continue;
        const corners = [[x, y], [x + width, y], [x, y + height], [x + width, y + height]]
          .map(([cx, cy]) => new DOMPoint(cx, cy).matrixTransform(transform));
        const h = Math.min(...corners.map(p => Math.min(p.x - box.x, box.x + box.width - p.x)));
        const v = Math.min(...corners.map(p => Math.min(p.y - box.y, box.y + box.height - p.y)));
        checked++;
        minX = Math.min(minX, h);
        minY = Math.min(minY, v);
        if (h < 10 || v < 8) issues.push(`SVG ${text.textContent}: ${h.toFixed(2)} × ${v.toFixed(2)} clearance`);
        break;
      }
    }
  }
  return {issues, checked, minX, minY};
}

function measureLayout() {
  const issues = [];
  const tolerance = 1;
  const root = document.documentElement;
  const visible = el => el.checkVisibility({checkVisibilityCSS: true, opacityProperty: true});
  const bounds = el => el.getBoundingClientRect();
  const label = el => el.textContent.trim().replace(/\s+/g, ' ').slice(0, 65);
  const all = (selector, el = document) => [...el.querySelectorAll(selector)].filter(visible);
  if (root.scrollWidth > root.clientWidth) issues.push(`horizontal overflow: ${root.scrollWidth - root.clientWidth}px`);
  if (devicePixelRatio !== 2) issues.push(`unexpected DPR: ${devicePixelRatio}`);
  if (document.querySelector('[style]')) issues.push('Unexpected inline style');
  for (const image of all('img')) if (!image.complete || !image.naturalWidth) issues.push(`broken image: ${image.currentSrc || image.src}`);

  // Range fragments catch inline and vertical clipping that element scrollWidth misses.
  // Native scrolling code blocks, tables and outlines are intentionally recoverable.
  const texts = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  const range = document.createRange();
  for (let node; (node = texts.nextNode());) {
    const el = node.parentElement;
    if (!node.textContent.trim() || el.closest('script, style, svg, .skip-link, .hero-cta-row .copy-status') ||
        el.closest('details:not([open]) :not(summary, summary *)')) continue;
    range.selectNodeContents(node);
    const fragments = [...range.getClientRects()].filter(r => r.width && r.height);
    if (!fragments.length || getComputedStyle(el).visibility === 'hidden') continue;
    const edges = [0, root.clientWidth, -Infinity, Infinity];
    for (let parent = el; parent && parent !== root; parent = parent.parentElement) {
      const style = getComputedStyle(parent);
      const rect = bounds(parent);
      const clips = value => value === 'hidden' || value === 'clip';
      if (!rect.width || !rect.height) continue; // Inline ancestors need not generate a box.
      if (clips(style.overflowX)) {
        edges[0] = Math.max(edges[0], rect.left + parent.clientLeft);
        edges[1] = Math.min(edges[1], rect.left + parent.clientLeft + parent.clientWidth);
      } else if (/^(auto|scroll)$/.test(style.overflowX) && parent.scrollWidth > parent.clientWidth) {
        // Use the scrollable content extent, not just the initial visible slice.
        edges[1] = Math.max(edges[1], rect.left + parent.clientLeft + parent.scrollWidth - parent.scrollLeft);
      }
      if (clips(style.overflowY)) {
        edges[2] = Math.max(edges[2], rect.top + parent.clientTop);
        edges[3] = Math.min(edges[3], rect.top + parent.clientTop + parent.clientHeight);
      }
    }
    if (fragments.some(r => r.left < edges[0] - tolerance || r.right > edges[1] + tolerance ||
        r.top < edges[2] - tolerance || r.bottom > edges[3] + tolerance)) issues.push(`clipped text: ${label(el)}`);
  }

  function group(name, elements, alignment) {
    const boxes = elements.map(bounds);
    for (const [i, a] of boxes.entries()) for (const [j, b] of boxes.entries()) {
      if (j > i && Math.min(a.right, b.right) - Math.max(a.left, b.left) > tolerance &&
          Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > tolerance) {
        issues.push(`${name}: overlap (${label(elements[i])} / ${label(elements[j])})`);
      }
    }
    if (!alignment || boxes.length < 2) return;
    for (const [nameOfEdge, key] of Object.entries(alignment)) {
      const values = boxes.map(key);
      const drift = Math.max(...values) - Math.min(...values);
      if (drift > tolerance) issues.push(`${name}: ${nameOfEdge} drift ${drift.toFixed(2)}px`);
    }
  }
  const top = r => r.top;
  const bottom = r => r.bottom;
  const center = r => (r.top + r.bottom) / 2;
  const height = r => r.height;
  const width = root.clientWidth;
  group('header', all('.brand-link, .nav-links a'), {center});
  group('footer', all('.footer-links > *'));
  group('workflow navigation', all('.signal-nav a'), width > 680 ? {top, bottom} : null);
  group('workflow cards', all('.node-card'), width > 960 ? {top, bottom} : null);
  group('install controls', all('.hero-cta-row > *'), width > 680 ? {center, height} : null);
  group('scenarios', all('.scenario-col'), width > 960 ? {top} : null);
  group('tools', all('.tools-split > *'), width > 960 ? {top, bottom} : null);
  for (const row of all('.diff-block, .scale-row')) group('editorial row', all(':scope > *', row));
  group('docs columns', all('.docs-shell > *'), width >= 1080 && window.scrollY === 0 ? {top} : null);
  for (const nav of all('.docs-sidebar nav, .docs-toc, .toc-compact, .task-strip, .docs-jump-strip, .doc-pagination, .docs-pager')) {
    group('docs navigation', all('a, summary', nav));
  }
  return issues;
}

function measureTables() {
  const issues = [];
  const range = document.createRange();
  const fragments = () => [...range.getClientRects()].filter(rect => rect.width && rect.height);
  const identifiersByColumn = [0, 0, 0];
  for (const code of document.querySelectorAll('.docs-table :is(th, td) code')) {
    const text = code.textContent.trim();
    // Classify from the rendered content, not from the CSS opt-out class.
    if (!/^\S+$/.test(text)) {
      if (getComputedStyle(code).whiteSpace !== 'normal') issues.push(`table snippet cannot wrap: ${text}`);
      continue;
    }
    const column = code.closest('th, td').cellIndex;
    identifiersByColumn[column] = (identifiersByColumn[column] ?? 0) + 1;
    range.selectNodeContents(code);
    const count = fragments().length;
    if (count !== 1) issues.push(`table token ${text}: ${count} line fragments in column ${column + 1}`);
  }
  const headers = [...document.querySelectorAll('.apps-table thead th')];
  for (const th of headers) {
    range.selectNodeContents(th);
    if (fragments().length !== 1) issues.push(`split matrix header: ${th.textContent}`);
  }
  for (const th of document.querySelectorAll('.apps-table :is(tbody, tfoot) th')) {
    const texts = document.createTreeWalker(th, NodeFilter.SHOW_TEXT);
    for (let node; (node = texts.nextNode());) for (const {0: word, index} of node.data.matchAll(/\S+/g)) {
      range.setStart(node, index);
      range.setEnd(node, index + word.length);
      if (fragments().length > 1) issues.push(`split matrix row header: ${word}`);
    }
  }
  for (const wrap of document.querySelectorAll('.docs-table-wrap, .apps-table-wrap')) {
    const {overflowX} = getComputedStyle(wrap);
    if (!/^(auto|scroll)$/.test(overflowX) || wrap.tabIndex !== 0) issues.push('Table has no keyboard-accessible scroll container');
  }
  return {issues, identifiersByColumn, headers: headers.map(th => th.textContent)};
}

async function exerciseTableScroll(page) {
  let scrolled = 0;
  for (const wrap of await page.locator('.docs-table-wrap, .apps-table-wrap').all()) {
    const name = await wrap.getAttribute('aria-label');
    await wrap.focus();
    await page.keyboard.press('Shift+Tab');
    assert.ok(await wrap.evaluate(el => el !== document.activeElement), `${name}: cannot tab away`);
    await page.keyboard.press('Tab');
    assert.ok(await wrap.evaluate(el => el === document.activeElement && el.matches(':focus-visible')), `${name}: not keyboard focusable`);

    const max = await wrap.evaluate(el => el.scrollWidth - el.clientWidth);
    if (!max) continue;
    assert.equal(await wrap.evaluate(el => el.scrollLeft), 0, `${name}: table did not start at the first column`);
    for (let step = 0; step < 30; step++) {
      const left = await wrap.evaluate(el => el.scrollLeft);
      // Wait for the keyboard scroll to reach the endpoint before checking cell bounds.
      if (left >= max) break;
      await page.keyboard.press('ArrowRight');
      await page.waitForFunction(left => document.activeElement.scrollLeft > left, left);
    }
    assert.ok(await wrap.evaluate(el => {
      const left = el.getBoundingClientRect().left + el.clientLeft;
      const right = left + el.clientWidth;
      return el === document.activeElement && el.scrollLeft >= el.scrollWidth - el.clientWidth - 1 &&
        [...el.querySelectorAll('tr > :last-child')].every(cell => {
          const rect = cell.getBoundingClientRect();
          return rect.left >= left - 1 && rect.right <= right + 1;
        });
    }), `${name}: last column not fully reachable by keyboard`);
    scrolled++;
  }
  return scrolled;
}

function measureRouteContrast() {
  const context = document.createElement('canvas').getContext('2d', {willReadFrequently: true});
  const luminance = () => [...context.getImageData(0, 0, 1, 1).data].slice(0, 3).reduce((sum, channel, index) => {
    const s = channel / 255;
    return sum + (s <= .04045 ? s / 12.92 : ((s + .055) / 1.055) ** 2.4) * [.2126, .7152, .0722][index];
  }, 0);
  const groups = {
    arrows: ['.stage-connector path', '.hero-stage'],
    connectors: ['.svg-routes path', '.visual-frame'],
    ports: ['.svg-ports circle', '.visual-frame'],
  };
  return Object.fromEntries(Object.entries(groups).map(([name, [selector, surface]]) => [name,
    [...document.querySelectorAll(selector)].map(shape => {
      const style = getComputedStyle(shape);
      context.clearRect(0, 0, 1, 1);
      context.fillStyle = getComputedStyle(shape.closest(surface)).backgroundColor;
      context.fillRect(0, 0, 1, 1);
      const background = luminance();
      if (style.stroke === 'none' || !parseFloat(style.strokeWidth) || !shape.checkVisibility()) return 1;
      context.save();
      context.globalAlpha = Number(style.strokeOpacity) * Number(style.opacity);
      context.fillStyle = style.stroke;
      context.fillRect(0, 0, 1, 1);
      context.restore();
      const foreground = luminance();
      return (Math.max(background, foreground) + .05) / (Math.min(background, foreground) + .05);
    }),
  ]));
}

async function ready(page, path) {
  const res = await page.goto(`${origin}/${path}`, {waitUntil: 'load'});
  assert.ok(res?.ok(), `${path}: navigation failed`);
  await page.evaluate(async () => {
    await document.fonts.ready;
    // Load shipped lazy captures in offscreen sections too, before measuring/capturing.
    await Promise.all([...document.images].map(image => {
      image.loading = 'eager';
      return image.decode().catch(() => {}); // Broken images are reported with their URLs by the audit.
    }));
  });
}

const routes = [
  'work:alice/mcp#a4bf → work:alice/pi#4219',
  'work:alice/pi#4219 → work:@alice',
  'work:@alice → work:alice/pi#4219',
];

async function exerciseHome(page, issues) {
  const steps = page.getByRole('navigation', {name: 'Workflow steps'}).getByRole('link');
  assert.equal(await steps.count(), routes.length);
  const layout = () => page.locator('.hero-stage, .node-card, .stage-trace, .walkthrough-caption').evaluateAll(elements =>
    elements.flatMap(el => {
      const {top, height} = el.getBoundingClientRect();
      return [top + scrollY, height];
    }));
  const initialLayout = await layout();
  const contrast = [];
  async function check(index) {
    const current = page.locator('.signal-nav [aria-current="step"]');
    assert.equal(await current.count(), 1);
    assert.equal(await current.getAttribute('href'), await steps.nth(index).getAttribute('href'));
    const trace = page.locator('.signal-panel:visible .trace-route');
    assert.equal(await trace.count(), 1);
    assert.equal(await trace.innerText(), routes[index]);
    const drift = Math.max(...(await layout()).map((edge, i) => Math.abs(edge - initialLayout[i])));
    assert.ok(drift <= 1, `Workflow step ${index + 1} shifts the layout by ${drift.toFixed(2)}px`);
    if (!contrast[index]) {
      contrast[index] = await page.evaluate(measureRouteContrast);
      // Keep a margin over the 3:1 non-text threshold for all meaningful route strokes.
      for (const [group, ratios] of Object.entries(contrast[index])) {
        assert.ok(ratios.length, `No ${group} measured`);
        for (const [i, ratio] of ratios.entries()) {
          if (ratio < 3.2) issues.push(`Step ${index + 1} ${group} ${i + 1}: ${ratio.toFixed(2)}:1 < 3.2:1`);
        }
      }
    }
    issues.push(...await page.evaluate(measureLayout));
  }
  await check(0);
  await steps.nth(1).click();
  await check(1);
  await steps.nth(2).focus();
  await page.keyboard.press('Enter');
  await check(2);
  assert.equal(await steps.nth(2).evaluate(el => el === document.activeElement), true);
  await page.goBack();
  await page.waitForFunction(href => location.hash === href && document.querySelector('.signal-nav [aria-current="step"]')?.hash === href,
    await steps.nth(1).getAttribute('href'));
  await check(1);
  await page.locator('.step-next:visible').click();
  await page.waitForFunction(() => document.activeElement?.matches('.signal-panel:not([aria-hidden])'));
  await check(2);
  const demo = page.locator('[data-reply-demo]');
  const reply = demo.getByRole('button', {name: 'Reply & Wake'});
  assert.equal(await demo.getByRole('status').innerText(), 'Example reply · No messages are sent.');
  await reply.focus();
  await page.keyboard.press('Enter');
  assert.equal(await demo.getByRole('status').innerText(), 'Demo: Reply delivered. The original Pi session woke.');
  assert.equal(await demo.locator('.hitl-route code').innerText(), '→ work:alice/pi#4219');
  assert.equal(await demo.locator('.reply-delivered').isVisible(), true);
  assert.equal(await demo.locator('.reply-waiting').isVisible(), false);
  assert.equal(await demo.locator('.hitl-guard .pill').innerText(), 'Untrusted');
  issues.push(...await page.evaluate(measureLayout));
  const replay = demo.getByRole('button', {name: 'Replay demo'});
  assert.equal(await replay.evaluate(el => document.activeElement === el ? 'reply button' : document.activeElement?.outerHTML.slice(0, 180)), 'reply button', 'Reply keeps keyboard focus');
  await replay.click();
  assert.equal(await reply.isVisible(), true);
  assert.equal(await demo.locator('.reply-waiting').isVisible(), true);
  assert.equal(await demo.getByRole('status').innerText(), 'Example reply · No messages are sent.');
  return contrast;
}

async function exerciseOutline(page, path, issues) {
  const compact = page.locator('.toc-compact');
  const desktop = page.locator('.docs-toc');
  const inCompact = await compact.isVisible();
  assert.notEqual(inCompact, await desktop.isVisible(), 'Exactly one on-page outline');
  const hrefs = locator => locator.locator('a').evaluateAll(links => links.map(link => link.hash));
  const headings = await page.locator('main h2[id], main h3[id]').evaluateAll(items => items.map(el => `#${el.id}`));
  assert.ok(headings.length);
  assert.deepEqual(await hrefs(compact), headings);
  assert.deepEqual(await hrefs(desktop), headings);
  const outline = inCompact ? compact : desktop;
  const markers = page.locator(':is(.docs-toc, .toc-compact) a[aria-current="location"]');
  const activeDestinations = () => markers.evaluateAll(links => links.map(link => link.hash));
  assert.equal(await page.evaluate(() => scrollY), 0);
  assert.deepEqual(await activeDestinations(), [headings[0], headings[0]], 'Both outlines mark the first section at y = 0');
  if (inCompact) await compact.locator('summary').click();
  issues.push(...await page.evaluate(measureLayout));
  const marked = outline.locator('a[aria-current="location"]');
  assert.ok(await marked.evaluate(el => {
    const active = getComputedStyle(el);
    const inactive = getComputedStyle(el.closest('nav').querySelector('a:not([aria-current])'));
    return parseFloat(active.borderInlineStartWidth) > 0 && active.borderInlineStartColor !== inactive.borderInlineStartColor &&
      active.color !== inactive.color;
  }), 'Current section has a visible accent bar and highlighted text');
  const destinations = new Map([
    ['docs/guide.html', '#cloud-chat'],
    ['docs/hosting.html', '#docker'],
    ['docs/architecture.html', '#scoped-replies'],
  ]);
  const destination = destinations.get(path);
  const link = destination ? outline.locator(`a[href="${destination}"]`) : outline.getByRole('link').nth(1);
  const hash = await link.getAttribute('href');
  await link.focus();
  await page.keyboard.press('Enter');
  await page.waitForFunction(hash => location.hash === hash && [...document.querySelectorAll('a[aria-current="location"]')]
    .some(link => link.hash === hash), hash);
  if (inCompact) assert.equal(await compact.getAttribute('open'), null);
  const target = await page.locator(hash).evaluate(el => ({top: el.getBoundingClientRect().top,
    chromeBottom: Math.max(document.querySelector('.site-header').getBoundingClientRect().bottom,
      document.querySelector('.toc-compact').getBoundingClientRect().bottom), height: innerHeight,
    focused: document.activeElement === el}));
  assert.ok(target.top >= target.chromeBottom - 1 && target.top < target.height, `TOC target ${hash} obscured: ${JSON.stringify(target)}`);
  assert.ok(target.focused, `TOC target ${hash} did not receive keyboard focus`);

  const middle = headings[Math.floor(headings.length / 2)];
  for (const section of [middle, headings.at(-1), middle, headings[0]]) {
    await page.locator(section).evaluate(el => el.scrollIntoView());
    await page.waitForFunction(section => [...document.querySelectorAll(':is(.docs-toc, .toc-compact) a[aria-current="location"]')]
      .filter(link => link.hash === section).length === 2, section);
    assert.deepEqual(await activeDestinations(), [section, section]);
    assert.equal(await page.evaluate(() => location.hash), hash, 'Scrolling must not rewrite the fragment');
  }
}

async function capture(page, path, theme, viewport, files) {
  async function save(name, clip, fullPage = true) {
    await page.screenshot({path: join(output, `${name}.png`), fullPage, clip, animations: 'disabled'});
    files.push(`${name}.png`);
  }
  if (path !== 'index.html') {
    if (viewport.width === 1440 && (theme === 'light' || path === 'docs/guide.html')) await save(`${path.replace('/', '-').replace('.html', '')}-${theme}`);
    return;
  }
  if (viewport.width === 402 || viewport.width === 390) return save(`home-${theme}-${viewport.width}`, undefined, false);
  if (viewport.width !== 1440) return;
  await page.getByRole('navigation', {name: 'Workflow steps'}).getByRole('link').nth(2).click();
  await page.mouse.move(0, 0);
  await page.evaluate(() => scrollTo(0, 0));
  const crop = async (name, start, end) => {
    const top = start ? Math.floor((await page.locator(start).boundingBox()).y) : 0;
    const bottom = end ? Math.ceil((await page.locator(end).boundingBox()).y) : await page.evaluate(() => document.documentElement.scrollHeight);
    await save(`home-${theme}-${name}`, {x: 0, y: top, width: viewport.width, height: bottom - top});
  };
  await crop('hero', null, '#why-cito');
  await crop('differentiators', '#why-cito', '#scenarios');
  if (theme === 'light') {
    await crop('scenarios-scale', '#scenarios', '#tools');
    await crop('tools-footer', '#tools');
    await save('home-light-full');
  }
}

let browser;
const files = [], failures = [];
let matrixPassed = 0;
try {
  browser = await chromium.launch({executablePath, headless: true});
  console.log(`Chromium ${browser.version()} · DPR 2`);
  await mkdir(output, {recursive: true});
  for (const theme of ['light', 'dark']) for (const viewport of [...viewports, hostingBreakpoint]) {
    const supplemental = viewport === hostingBreakpoint;
    const context = await browser.newContext({viewport, colorScheme: theme, deviceScaleFactor: 2, reducedMotion: 'reduce'});
    context.setDefaultTimeout(5000);
    try {
      for (const path of supplemental ? ['docs/hosting.html'] : pages) {
        const page = await context.newPage();
        const issues = [];
        const cell = `${path} ${theme} ${viewport.width}×${viewport.height}`;
        trackErrors(page, issues);
        const diagrams = [];
        let hostingCoverage = '';
        try {
          await ready(page, path);
          issues.push(...await page.evaluate(measureLayout));
          const tables = await page.evaluate(measureTables);
          issues.push(...tables.issues);
          if (path === 'docs/hosting.html') {
            assert.ok(tables.identifiersByColumn.every(count => count > 0), 'Expected identifiers in all three Hosting table columns');
          }
          if (path === 'index.html') {
            assert.deepEqual(tables.headers, ['App or channel', 'Terminal', 'Desktop']);
            if (viewport.width === 402 || viewport.width === 390) {
              const eyebrow = page.locator('.eyebrow-pill');
              assert.equal(await eyebrow.innerText(), 'Built for Pi · Open to Codex, Grok & more');
              const {height, lines} = await eyebrow.evaluate(el => {
                const range = document.createRange();
                const text = [...el.childNodes].find(node => node.nodeType === Node.TEXT_NODE && node.textContent.trim());
                range.selectNodeContents(text);
                return {height: el.getBoundingClientRect().height, lines: range.getClientRects().length};
              });
              assert.equal(lines, 1, 'Mobile hero eyebrow must stay on one line');
              assert.ok(height > 0 && height <= 36, `Mobile hero eyebrow is ${height}px tall`);
              console.log(`Hero eyebrow (${theme}, ${viewport.width}×${viewport.height}): ${lines} line, ${height}px`);
            }
          }
          diagrams.push(await page.evaluate(measureSvg));
          if (path === 'docs/architecture.html') {
            const src = await page.locator('img.topology-svg').evaluate(img => img.currentSrc);
            const asset = await context.newPage();
            trackErrors(asset, issues);
            try {
              assert.ok((await asset.goto(src))?.ok());
              await asset.evaluate(() => document.fonts.ready);
              diagrams.push(await asset.evaluate(measureSvg));
              assert.ok(diagrams.at(-1).checked > 0, 'No boxed topology labels measured');
            } finally { await asset.close(); }
          }
          if (path === 'index.html') assert.ok(diagrams[0].checked > 0, 'No boxed homepage labels measured');
          for (const diagram of diagrams) issues.push(...diagram.issues);
          await capture(page, path, theme, viewport, files);
          if (path === 'index.html') {
            await ready(page, path);
            const contrast = await exerciseHome(page, issues);
            if (viewport.width === 1440) {
              const minimum = Math.min(...contrast.flatMap(step => Object.values(step).flat()));
              console.log(`Route contrast (${theme}): Grok → Pi ${contrast[2].arrows[0].toFixed(2)}:1, Codex → Hub ${contrast[2].connectors[1].toFixed(2)}:1, minimum across all routes and steps ${minimum.toFixed(2)}:1`);
            }
          } else await exerciseOutline(page, path, issues);
          const scrolled = await exerciseTableScroll(page);
          if (path === 'docs/hosting.html') {
            if (viewport.width === 390) assert.ok(scrolled > 0, 'Expected keyboard scrolling in compact Hosting tables');
            hostingCoverage = `; Hosting identifiers by column: ${tables.identifiersByColumn.join('/')}, ${scrolled} overflowing tables keyboard-scrolled through last column`;
          }
        } catch (error) {
          issues.push(error.stack ?? String(error));
        } finally { await page.close(); }
        const defects = [...new Set(issues)];
        const boxes = diagrams.reduce((count, diagram) => count + diagram.checked, 0);
        const clearance = boxes ? `, minimum ${Math.min(...diagrams.map(d => d.minX)).toFixed(2)} × ${Math.min(...diagrams.map(d => d.minY)).toFixed(2)}` : '';
        console.log(`${defects.length ? 'FAIL' : 'PASS'} ${cell} (${boxes} SVG labels${clearance}${hostingCoverage})`);
        if (!supplemental && !defects.length) matrixPassed++;
        if (defects.length) {
          failures.push(cell);
          for (const defect of defects) console.error(`  ${defect}`);
        }
      }
    } finally { await context.close(); }
  }
  assert.equal(new Set(files).size, 16, 'Expected 16 distinct saved screenshots');
  console.log(`Saved ${files.length} PNGs in ${output}:\n${files.sort().join('\n')}`);
  console.log(`${matrixPassed}/${pages.length * viewports.length * 2} cells passed (including workflow/reply on home and outline navigation on docs)`);
  assert.equal(failures.length, 0, 'Visual audit defects');
} finally {
  await browser?.close();
  await new Promise((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
}
