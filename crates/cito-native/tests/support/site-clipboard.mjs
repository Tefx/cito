// purpose: exercise shipped site controls and check reference docs against their sources.
// usage: node --test crates/cito-native/tests/support/site-clipboard.mjs (also invoked by Rust).
// effects: none outside VM contexts.
// requires: Node.js standard library only.
import assert from 'node:assert/strict';
import {existsSync, readFileSync, readdirSync, realpathSync} from 'node:fs';
import {sep} from 'node:path';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';
const root = new URL('../../../../', import.meta.url);
const site = new URL('site/', root);
const source = readFileSync(new URL('scripts/hero-preview.js', site), 'utf8');

const installCommand = 'brew install --cask tefx/tap/cito';
function fixture(writeText, {visible = installCommand, block = null} = {}) {
  const badge = {textContent: 'Copy', setAttribute() {}};
  let click, now = 0, nextTimer = 0;
  const timers = new Map();
  const button = {
    disabled: false,
    querySelector: selector => ({'[data-copy-badge]': badge, code: visible === null ? null : {textContent: visible}})[selector],
    hasAttribute: name => name === 'data-copy-code' && block !== null,
    closest: selector => {
      assert.equal(selector, '.code-block');
      return {querySelector: selector => {
        assert.equal(selector, 'pre code');
        return {textContent: block};
      }};
    },
    addEventListener: (_event, handler) => { click = handler; }
  };
  const matches = {
    '.copy-command-pill': block === null && visible !== null,
    '[data-copy-code]': block !== null
  };
  runInNewContext(source, {
    document: {querySelectorAll: selector => selector.split(/,\s*/).some(part => matches[part]) ? [button] : []},
    navigator: {clipboard: writeText ? {writeText} : undefined},
    setTimeout: (callback, delay) => { timers.set(++nextTimer, {at: now + delay, callback}); return nextTimer; },
    clearTimeout: timer => timers.delete(timer)
  });
  return {badge, button, click: () => click(), advance(ms) {
    now += ms;
    for (const [id, timer] of timers) if (timer.at <= now) {
      timers.delete(id);
      timer.callback();
    }
  }};
}
test('install clipboard copies visible code and handles pending and failed copies', async () => {
  let resolve;
  const writes = [];
  const f = fixture(command => { writes.push(command); return new Promise(r => { resolve = r; }); });
  const pending = f.click();
  assert.equal(f.badge.textContent, 'Copy');
  assert.equal(f.button.disabled, true);
  await f.click();
  assert.deepEqual(writes, [installCommand]);
  resolve();
  await pending;
  assert.equal(f.badge.textContent, 'Copied ✓');
  assert.equal(f.button.disabled, false);
  f.advance(1999);
  assert.equal(f.badge.textContent, 'Copied ✓');
  f.advance(1);
  assert.equal(f.badge.textContent, 'Copy');
  let attempt = 0;
  const retry = fixture(async () => { if (++attempt === 1) throw Error('Permission denied'); });
  await retry.click();
  assert.equal(retry.badge.textContent, 'Copy failed');
  assert.equal(retry.button.disabled, false);
  await retry.click();
  assert.equal(retry.badge.textContent, 'Copied ✓');
  const missing = fixture();
  await missing.click();
  assert.equal(missing.badge.textContent, 'Copy failed');
  assert.equal(missing.button.disabled, false);
});

const pages = readdirSync(site, {recursive: true}).filter(name => name.endsWith('.html')).sort();
for (const required of ['index.html', 'docs/guide.html', 'docs/hosting.html', 'docs/plugins.html', 'docs/architecture.html']) {
  assert.ok(pages.includes(required), `Missing required page: ${required}`);
}
const documents = new Map(pages.map(page => [page, readFileSync(new URL(page, site), 'utf8')]));
const homepage = documents.get('index.html');
const hosting = documents.get('docs/hosting.html');
const deployment = readFileSync(new URL('../deploy/hub/README.md', site), 'utf8');
const readme = readFileSync(new URL('../README.md', site), 'utf8');

assert.doesNotMatch(deployment, /^\|.*`CITO_|^#{2,} .*Environment Variable/im, 'Quickstart must not duplicate the environment reference');
for (const ref of [
  'site/assets/brand/cito-logo-dark.svg',
  'site/assets/screenshots/menu-dark.png',
  'site/assets/screenshots/directory-dark.png',
  'deploy/hub/README.md',
  'docs/DESIGN.md',
  'docs/RELEASING.md'
]) {
  assert.ok(readme.includes(ref), `README.md missing reference: ${ref}`);
  assert.ok(existsSync(new URL(`../${ref}`, site)), `README.md broken reference: ${ref}`);
}
assert.match(hosting, /Linux, use kernel 5\.3 or newer with <code>pidfd_open<\/code>/);
assert.match(hosting, /<code>libsqlite3-dev<\/code> and <code>pkg-config<\/code> for source builds and <code>libsqlite3-0<\/code> on the runtime host/);

const attributes = markup => Object.fromEntries([...markup.matchAll(/(?:^|\s)([\w-]+)\s*=\s*("([^"]*)"|'([^']*)')/g)]
  .map(([, name, , doubleQuoted, singleQuoted]) => [name, doubleQuoted ?? singleQuoted]));
const publishedSite = new URL('https://tefx.github.io/cito/');
const anchorIds = new Map();
for (const [page, html] of documents) {
  const ids = [...html.matchAll(/<[a-z][\w-]*\b([^>]*)>/gi)]
    .map(([, attrs]) => attributes(attrs).id).filter(id => id !== undefined).map(decodeHtml);
  assert.equal(new Set(ids).size, ids.length, `${page}: duplicate IDs`);
  anchorIds.set(page, new Set(ids));
}
const sitePath = target => decodeURIComponent(target.pathname.slice(publishedSite.pathname.length)).replace(/(^|\/)$/, '$1index.html');
const isPublished = target => target.origin === publishedSite.origin && target.pathname.startsWith(publishedSite.pathname);
const siteRoot = realpathSync(site) + sep;
function assertSiteFile(target, label) {
  const file = new URL(sitePath(target), site);
  assert.ok(existsSync(file), `${label}: broken reference`);
  assert.ok(realpathSync(file).startsWith(siteRoot), `${label}: reference escapes the site directory`);
}
const download = 'https://github.com/Tefx/cito/releases/latest/download/Cito-macos-arm64.zip';

test('all published pages point og:image at the shared social card', () => {
  const card = 'https://tefx.github.io/cito/assets/og-card.png';
  for (const [page, html] of documents) {
    const images = [...html.matchAll(/<meta\b([^>]*)>/gi)].map(([, attrs]) => attributes(attrs))
      .filter(meta => meta.property === 'og:image').map(meta => meta.content);
    assert.deepEqual(images, [card], page);
  }
  assertSiteFile(new URL(card), `Social card ${card}`);
});
const operatorPage = new URL('docs/hosting.html', publishedSite);
const operatorSections = anchorIds.get('docs/hosting.html');
const operatorLinks = new Set();
for (const [, href] of deployment.matchAll(/\[[^\]]+\]\(([^)]+)\)/g)) {
  if (!href.startsWith('https:')) {
    assert.ok(existsSync(new URL(href, new URL('../deploy/hub/', site))), `Quickstart: broken link ${href}`);
    continue;
  }
  const target = new URL(href);
  if (target.origin !== operatorPage.origin || target.pathname !== operatorPage.pathname) continue;
  const section = target.hash.slice(1);
  assert.ok(!section || operatorSections.has(section), `Quickstart: broken link ${href}`);
  operatorLinks.add(section);
}
for (const section of ['', 'docker', 'systemd', 'reverse-proxy', 'oidc', 'telegram', 'backup', 'environment']) {
  assert.ok(operatorLinks.has(section), `Quickstart: missing operator link ${section || '(overview)'}`);
}
assert.ok(operatorSections.has('standalone'), 'hosting.html: missing standalone server section');
const quickstartCommands = [...deployment.matchAll(/^```sh\n([\s\S]*?)\n```$/gm)].flatMap(([, block]) => block.split('\n'));
assert.deepEqual(quickstartCommands, [
  'docker compose -f deploy/hub/docker-compose.yml up -d --build',
  'docker compose -f deploy/hub/docker-compose.yml logs --tail=50 cito-hub',
  'curl --fail http://127.0.0.1:4291/health',
  'docker compose -f deploy/hub/docker-compose.yml stop'
]);
for (const [page, html] of documents) {
  assert.doesNotMatch(html, /class="[^"]*\bdocs-figure-stage--compact\b/, page);
  for (const control of html.matchAll(/<(?:button|input)\b([^>]*)(?:>([\s\S]*?)<\/button>|\s*\/?>)/g)) {
    assert.doesNotMatch(`${control[1]} ${control[2] || ''}`, /Paste Invite Code|My Macs|Desktop Banner|BannerWindow/, page);
  }
  for (const [, markup] of html.matchAll(/<[a-z][\w-]*\b([^>]*)>/gi)) {
    const src = attributes(markup).src;
    if (src === undefined) continue;
    const target = new URL(decodeHtml(src), new URL(page, publishedSite));
    if (isPublished(target)) assertSiteFile(target, `${page}: src ${src}`);
    else assert.match(src, /^(?:https?:|data:|\/\/)/i, `${page}: src escapes site root: ${src}`);
  }
  for (const [, anchor, label, link] of html.matchAll(/<a\b([^>]*)>([\s\S]*?)<\/a>|<link\b([^>]*)>/g)) {
    const attrs = attributes(anchor ?? link);
    assert.ok(attrs.href, `${page}: ${anchor === undefined ? 'link' : 'a'} missing href`);
    const href = decodeHtml(attrs.href);
    const target = new URL(href, new URL(page, publishedSite));
    if (isPublished(target)) {
      const path = sitePath(target);
      const fragment = decodeURIComponent(target.hash.slice(1));
      assertSiteFile(target, `${page}: href ${href}`);
      if (fragment) {
        assert.ok(anchorIds.get(path)?.has(fragment), `${page}: missing anchor ${href}`);
      }
    } else {
      assert.ok(/^(?:[a-z][a-z\d+.-]*:|\/\/)/i.test(href), `${page}: link escapes the site root: ${href}`);
      assert.ok(['https:', 'http:', 'mailto:'].includes(target.protocol), `${page}: unsupported link ${href}`);
    }
    if (anchor !== undefined && href.startsWith('https://github.com/Tefx/cito')) {
      assert.equal(attrs.target, '_blank', page);
      assert.ok(attrs.rel?.split(/\s+/).includes('noopener') && attrs.rel?.split(/\s+/).includes('noreferrer'), page);
      if (/Download Cito\.app|Cito-macos-arm64\.zip/.test(label)) assert.equal(href, download, page);
    }
  }
}
// Decode the supported HTML references before comparing text as seen by the browser.
function decodeHtml(html) {
  return html.replace(/&(#x[0-9a-f]+|#\d+|amp|lt|gt|quot|apos|nbsp);/gi, (match, entity) => {
    const named = {amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: '\u00a0'};
    if (entity.startsWith('#')) return String.fromCodePoint(entity[1].toLowerCase() === 'x' ? parseInt(entity.slice(2), 16) : Number(entity.slice(1)));
    return named[entity] ?? match;
  });
}

test('links and buttons bind trailing arrows to their labels', () => {
  for (const [page, html] of documents) {
    for (const [, , label] of html.matchAll(/<(a|button)(?=[\s>])[^>]*>([\s\S]*?)<\/\1\s*>/gi)) {
      const text = decodeHtml(label.replace(/<[^>]*>/g, '')).replace(/^[ \t\r\n]+|[ \t\r\n]+$/g, '');
      if (/[→↗]$/.test(text)) assert.match(text, /\u00a0[→↗]$/, `${page}: bind the arrow in ${JSON.stringify(text)}`);
    }
  }
});

test('homepage copy does not expose environment variable names', () => {
  assert.doesNotMatch(homepage, /\b(?:CLAUDE_CODE_MESSAGING_SOCKET|CODEX_THREAD_ID|CITO_[A-Z0-9_]+)\b/);
});

test('shared CSS lets text links wrap and keeps hero captions in prose flow', () => {
  const css = readFileSync(new URL('styles/main.css', site), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
  for (const [, selectors, declarations] of css.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
    if (/\.text-link(?![\w-])/.test(selectors)) {
      assert.doesNotMatch(declarations, /(?:^|;)\s*white-space\s*:\s*nowrap\b/i, selectors.trim());
    }
    if (/\.hero-stage\s+figcaption(?![\w-])/.test(selectors)) {
      assert.doesNotMatch(declarations, /(?:^|;)\s*justify-content\s*:\s*space-between\b/i, selectors.trim());
    }
  }
});

const codeBlocks = html => [...html.matchAll(/<div class="code-block">\s*<button\b([^>]*)>([\s\S]*?)<\/button>\s*<pre\b[^>]*><code(?: [^>]*)?>([\s\S]*?)<\/code><\/pre>\s*<\/div>/g)];
// Check scroll-region focus and exercise every shipped documentation copy control.
const examplesByPage = new Map();
for (const [page, html] of documents) {
  assert.match(html, /<a class="skip-link" href="#main-content">/);
  const pres = [...html.matchAll(/<pre\b([^>]*)>/g)];
  for (const [, attrs] of pres) {
    assert.equal(attributes(attrs).tabindex, '0', `${page}: every pre must be keyboard focusable`);
  }
  if (!page.startsWith('docs/')) continue;
  const toc = [...html.matchAll(/<details class="toc-mobile">\s*<summary>On This Page<\/summary>([\s\S]*?)<\/details>/g)];
  assert.equal(toc.length, 1, `${page}: expected one collapsed-by-default TOC`);
  const headings = [...html.matchAll(/<h2 id="([^"]+)">/g)].map(([, id]) => id);
  assert.deepEqual([...toc[0][1].matchAll(/href="#([^"]+)"/g)].map(([, id]) => id), headings, `${page}: TOC order`);
  const blocks = codeBlocks(html);
  examplesByPage.set(page, blocks.map(([, , , code]) => decodeHtml(code)));
  test(`${page}: every code example copies its visible text`, async () => {
    assert.equal(blocks.length, pres.length, `${page}: every pre needs a copy control`);
    assert.ok(blocks.length > 0, `${page}: no code examples`);
    for (const [, attrs, label, code] of blocks) {
      assert.match(attrs, /\bdata-copy-code\b/);
      assert.match(attrs, /type="button"/);
      assert.match(attrs, /aria-label="Copy code block"/);
      assert.match(label, /<span data-copy-badge>Copy<\/span>/);
      const expected = decodeHtml(code);
      const writes = [];
      const block = fixture(async text => writes.push(text), {block: expected});
      await block.click();
      assert.deepEqual(writes, [expected], page);
      assert.equal(block.badge.textContent, 'Copied ✓');
      block.advance(1999);
      assert.equal(block.badge.textContent, 'Copied ✓');
      block.advance(1);
      assert.equal(block.badge.textContent, 'Copy');
    }
  });
}
const hostingExamples = examplesByPage.get('docs/hosting.html');
const nginx = hostingExamples.find(example => example.startsWith('location / {'));
assert.ok(nginx, 'hosting.html: missing Nginx location example');
assert.match(nginx, /^\s*client_max_body_size 8m;$/m);
for (const command of ['cito hub --port', 'docker compose -f deploy/hub/docker-compose.yml up',
  'sudo systemctl enable --now cito-hub', 'reverse_proxy 127.0.0.1:4291', 'PRAGMA integrity_check;']) {
  assert.ok(hostingExamples.some(example => example.includes(command)), `hosting.html: missing copyable example for ${command}`);
}
test('homepage install buttons work without legacy data-copy-command', async () => {
  const homepageCopy = [...homepage.matchAll(/<button\b([^>]*)>([\s\S]*?)<\/button>/g)]
    .filter(([, attrs]) => attributes(attrs).class?.split(/\s+/).includes('copy-command-pill'));
  assert.ok(homepageCopy.length > 0, 'index.html: missing install copy control');
  for (const [, attrs, label] of homepageCopy) {
    assert.doesNotMatch(attrs, /\bdata-copy-command\b/, 'index.html: install text must come from the visible code');
    const visible = decodeHtml(label.match(/<code\b[^>]*>([^<]+)<\/code>/)?.[1] ?? '');
    assert.ok(visible.trim(), 'index.html: missing visible install command');
    assert.match(label, /\bdata-copy-badge\b/);
    const writes = [];
    const control = fixture(async text => writes.push(text), {visible});
    await control.click();
    assert.deepEqual(writes, [visible]);
    assert.equal(control.badge.textContent, 'Copied ✓');
  }
});
test('code clipboard preserves whitespace and settles pending copies and badge timers', async () => {
  const exact = '<tag key="value"> & text\n  indented\n';
  let finishCode;
  const codeWrites = [];
  const code = fixture(text => { codeWrites.push(text); return new Promise(resolve => { finishCode = resolve; }); }, {block: exact});
  const copy = code.click();
  await code.click();
  assert.deepEqual(codeWrites, [exact]);
  assert.equal(code.button.disabled, true);
  finishCode();
  await copy;
  code.advance(1500);
  const secondCopy = code.click();
  code.advance(500);
  assert.equal(code.badge.textContent, 'Copied ✓', 'An old reset must not run during a newer pending copy');
  finishCode();
  await secondCopy;
  code.advance(1999);
  assert.equal(code.badge.textContent, 'Copied ✓');
  code.advance(1);
  assert.equal(code.badge.textContent, 'Copy');
  const codeRetry = fixture(async () => { throw Error('Permission denied'); }, {block: exact});
  await codeRetry.click();
  assert.equal(codeRetry.badge.textContent, 'Copy failed');
  assert.equal(codeRetry.button.disabled, false);
  codeRetry.advance(2000);
  assert.equal(codeRetry.badge.textContent, 'Copy');
});

const diagram = readFileSync(new URL('assets/art/architecture-topology.svg', site), 'utf8');
const diagramLabels = attributes(diagram.match(/<svg\b([^>]*)>/)[1])['aria-labelledby']?.split(/\s+/);
for (const tag of ['title', 'desc']) {
  const label = diagram.match(new RegExp(`<${tag}\\b([^>]*)>([^<]+)</${tag}>`));
  assert.ok(label?.[2].trim(), `Topology: missing ${tag}`);
  const id = attributes(label[1]).id;
  assert.ok(id && diagramLabels?.includes(id), `Topology: ${tag} is not referenced by aria-labelledby`);
}
// Find the bounds of the elements bound by the runtime, independent of layout classes.
function elementsWith(html, attribute, matches = () => true) {
  const starts = html.matchAll(new RegExp(`<([a-z][\\w-]*)\\b([^>]*\\s${attribute}(?=[\\s=>])[^>]*)>`, 'g'));
  return [...starts].filter(([, tag, attrs]) => matches(attributes(attrs)[attribute], tag)).map(match => {
    const [start, tag, attrs] = match;
    let depth = 1;
    const content = html.slice(match.index + start.length);
    for (const match of content.matchAll(new RegExp(`</?${tag}(?=[\\s>])[^>]*>`, 'g'))) {
      depth += match[0].startsWith('</') ? -1 : 1;
      if (depth === 0) return [attrs, content.slice(0, match.index)];
    }
    assert.fail(`Missing end tag for ${attribute}`);
  });
}
let focused;
function element(markup) {
  const attrs = attributes(markup);
  const handlers = {};
  return {
    id: attrs.id,
    getAttribute: name => attrs[name],
    setAttribute: (name, value) => { attrs[name] = value; },
    hidden: /(?:^|\s)hidden(?=[\s=]|$)/.test(markup),
    addEventListener: (event, handler) => { handlers[event] = handler; },
    dispatch: (event, value) => handlers[event](value),
    focus() { focused = this; }
  };
}
function proportionalImage(markup, page) {
  const image = element(markup);
  assert.ok(image.getAttribute('alt')?.trim(), 'Missing screenshot alternative text');
  const pixels = readFileSync(new URL(image.getAttribute('src'), new URL(page, site)));
  const width = pixels.readUInt32BE(16);
  const height = pixels.readUInt32BE(20);
  assert.equal(Number(image.getAttribute('width')), width);
  assert.equal(Number(image.getAttribute('height')), height);
  if (image.getAttribute('class')?.split(/\s+/).includes('screenshot-img')) {
    const logical = image.getAttribute('style') ?? '';
    assert.match(logical, new RegExp(`--logical-w:\\s*${width / 2}\\s*(?:;|$)`));
    assert.doesNotMatch(logical, /--logical-h\b/, `${page}: derive height from the image dimensions`);
  }
}
const screenshotTags = html => [...html.matchAll(/<img\b([^>]*src="[^"]*\/screenshots\/[^"]+"[^>]*)>/g)];
const groups = elementsWith(homepage, 'data-surface-preview');
assert.ok(groups.length > 0, 'index.html: missing interactive workflow previews');
const previews = groups.map(([, html]) => {
  const previewElement = attrs => {
    assert.doesNotMatch(attrs, /\bdata-preview-(?:tab|panel|target)\b/, 'index.html: use ARIA preview targets');
    return element(attrs);
  };
  const tabs = elementsWith(html, 'role', role => role === 'tab').map(([attrs]) => previewElement(attrs));
  const panels = elementsWith(html, 'role', role => role === 'tabpanel').map(([attrs, content]) => {
    assert.ok(content.trim(), 'index.html: empty preview panel');
    const panel = previewElement(attrs);
    assert.ok(panel.id, 'index.html: preview panel missing id');
    return panel;
  });
  assert.ok(tabs.length > 0, 'index.html: missing preview tabs');
  const targets = tabs.map(tab => tab.getAttribute('aria-controls'));
  assert.deepEqual(targets.toSorted(), panels.map(panel => panel.id).sort(), 'index.html: tab/panel targets');
  for (const [i, tab] of tabs.entries()) {
    const panel = panels.find(panel => panel.id === targets[i]);
    assert.equal(panel.getAttribute('aria-labelledby'), tab.id);
    assert.equal(tab.getAttribute('aria-selected'), String(i === 0));
    assert.equal(panel.hidden, i !== 0);
  }
  // Deliberately decouple DOM panel order from tab order in the runtime fixture.
  panels.reverse();
  return {tabs, panels, querySelectorAll: selector => ({
    '[role="tab"][aria-controls]': tabs,
    '[role="tabpanel"][id]': panels
  })[selector] ?? []};
});
assert.ok(screenshotTags(homepage).length > 0, 'index.html: missing workflow screenshots');
for (const [, attrs] of screenshotTags(homepage)) proportionalImage(attrs, 'index.html');
test('workflow clicks and keyboard navigation activate aria-controls targets by panel id', () => {
  runInNewContext(source, {
    document: {querySelectorAll: selector => selector === '[data-surface-preview]' ? previews : []},
    navigator: {}
  });
  function active(preview, index) {
    for (const [i, tab] of preview.tabs.entries()) {
      assert.equal(tab.getAttribute('aria-selected'), String(i === index));
      assert.equal(tab.tabIndex, i === index ? 0 : -1);
    }
    const target = preview.tabs[index].getAttribute('aria-controls');
    for (const panel of preview.panels) assert.equal(panel.hidden, panel.id !== target);
  }
  const selected = previews.map(() => 0);
  for (const [index, preview] of previews.entries()) {
    active(preview, 0);
    for (const [i, tab] of preview.tabs.entries()) {
      tab.dispatch('click');
      selected[index] = i;
      for (const [other, group] of previews.entries()) active(group, selected[other]);
    }
    for (const [key, target] of [['Home', 0], ['ArrowLeft', preview.tabs.length - 1], ['ArrowRight', 0], ['End', preview.tabs.length - 1]]) {
      let prevented = false;
      preview.tabs[selected[index]].dispatch('keydown', {key, preventDefault() { prevented = true; }});
      selected[index] = target;
      assert.equal(prevented, true);
      assert.equal(focused, preview.tabs[target]);
      for (const [other, group] of previews.entries()) active(group, selected[other]);
    }
    preview.tabs[selected[index]].dispatch('keydown', {key: 'Tab', preventDefault() { assert.fail('Tab must keep native focus navigation'); }});
    active(preview, selected[index]);
  }
});
const guide = documents.get('docs/guide.html');
const headings = [...guide.matchAll(/<h2 id="([^"]+)">/g)];
assert.deepEqual(headings.map(([, id]) => id), [
  'installation', 'agent-apps', 'settings-walkthrough', 'telegram-pairing', 'lan-and-team-hubs'
]);
const sections = Object.fromEntries(headings.map((heading, index) => [
  heading[1], guide.slice(heading.index, headings[index + 1]?.index ?? guide.length)
]));
for (const [section, screenshots] of Object.entries({
  'agent-apps': ['settings-apps-dark.png'],
  'settings-walkthrough': ['menu-dark.png', 'directory-dark.png', 'activity-dark.png'],
  'telegram-pairing': ['settings-channels-dark.png'],
  'lan-and-team-hubs': ['settings-hubs-dark.png']
})) {
  const figures = [...sections[section].matchAll(/<figure\b[^>]*>([\s\S]*?)<\/figure>/g)];
  assert.deepEqual(figures.map(match => match[1].match(/screenshots\/([^"]+)/)[1]), screenshots);
  for (const figure of figures) {
    assert.match(figure[1], /<div class="docs-figure-stage">/);
    assert.match(figure[1], /<figcaption\b[^>]*>\s*\S[\s\S]*<\/figcaption>/);
    const images = screenshotTags(figure[1]);
    assert.equal(images.length, 1);
    proportionalImage(images[0][1], 'docs/guide.html');
  }
  assert.equal([...sections[section].matchAll(/class="docs-figure docs-figure--staged"/g)].length, screenshots.length);
}
const daily = sections['settings-walkthrough'];
assert.match(daily, /<table class="docs-table">[\s\S]+<th scope="row">Stop \/ Stop All<\/th>[\s\S]+<\/table>/);
assert.equal([...daily.matchAll(/<h3>/g)].length, 3);
for (const part of daily.split('<h3>').slice(1)) assert.equal([...part.matchAll(/<figure\b/g)].length, 1);
const sharing = sections['lan-and-team-hubs'];
assert.ok(sharing.indexOf('settings-hubs-dark.png') < sharing.indexOf('<h3>Joining a Shared Team Hub'));

function inventoryDrift(label, documented, source) {
  const missing = [...source.difference(documented)].sort();
  const unknown = [...documented.difference(source)].sort();
  return [
    ...(missing.length ? [`${label}: missing ${missing.join(', ')}`] : []),
    ...(unknown.length ? [`${label}: unknown ${unknown.join(', ')}`] : [])
  ];
}

function sectionFrom(html, id) {
  const section = html.match(new RegExp(`<h([23])\\b[^>]*\\bid="${id}"[^>]*>[\\s\\S]*?</h\\1>([\\s\\S]*?)(?=<h2\\b|</main>)`));
  assert.ok(section, `Missing reference section #${id}`);
  return section[2];
}

function tableRows(table) {
  const body = table.match(/<tbody\b[^>]*>([\s\S]*?)<\/tbody>/)?.[1];
  assert.ok(body, 'Reference table missing tbody');
  return [...body.matchAll(/<tr\b[^>]*>([\s\S]*?)<\/tr>/g)].map(([, row]) =>
    [...row.matchAll(/<t([dh])\b[^>]*>([\s\S]*?)<\/t\1>/g)].map(([, , cell]) => decodeHtml(cell.replace(/<[^>]*>/g, '')).trim()));
}

const plugins = new URL('plugins/', root);
const manifests = readdirSync(plugins).sort().flatMap(dir => {
  const file = new URL(`${dir}/plugin.json`, plugins);
  return existsSync(file) ? [JSON.parse(readFileSync(file, 'utf8'))] : [];
});
assert.ok(manifests.length, 'Missing bundled plugin manifests');
const core = new URL('crates/cito-native/src/core/', root);
const coreSource = file => readFileSync(new URL(file, core), 'utf8');

// These reads exist in production source but are reserved for the test runner or
// cfg(test) worker processes. Match exact names so new controls are not hidden.
const internalEnv = new Set([
  'CITO_PROCESS_DISCOVERY_ROOT_PID', // Launcher/fixture ancestry boundary, not operator configuration.
  'CITO_CONFIG_LOCK_TEST_PATH',
  'CITO_SETUP_TEST_ARGS',
  'CITO_SETUP_TEST_LAUNCH_CONFIG',
  'CITO_SETUP_TEST_LOAD_CONFIG',
  'CITO_UI_RECEIPT_TIMEOUT', // Read only by the headless companion.
  'CITO_UI_TEST_COMMANDS_FD',
  'CITO_UNINSTALL_TEST_WORKER'
]);

test('hosting environment tables match production environment reads', () => {
  const expected = new Set(manifests.map(manifest => manifest.channelEnv).filter(name => name?.startsWith('CITO_')));
  for (const dir of ['crates/', 'plugins/', 'src/macos/']) {
    const tree = new URL(dir, root);
    const files = readdirSync(tree, {recursive: true}).filter(file =>
      /\.(rs|ts|swift)$/.test(file) && !/(^|\/)(tests|target|node_modules)\/|(?:^|\/|_)tests\.rs$/.test(file));
    for (const file of files) {
      const text = readFileSync(new URL(file, tree), 'utf8');
      // Match lookup sites, not mentions in diagnostics, exports, or unrelated constants.
      for (const [, rust, member, indexed] of text.matchAll(
        /\b(?:env::var(?:_os)?|env_value|config_home|resolve_cli_binary)\(\s*(?:&?req,\s*)?"(CITO_[A-Z0-9_]+)"|\bprocess\.env\.(CITO_[A-Z0-9_]+)\b|\b(?:process\.env|processInfo\.environment)\[\s*["'](CITO_[A-Z0-9_]+)["']\s*\]/g
      )) expected.add(rust ?? member ?? indexed);
    }
  }
  // The Hub CLI resolves flags through their environment-key mapping before env_value.
  const hub = coreSource('hub.rs');
  for (const [, name] of hub.matchAll(/^\s*"--[\w-]+"\s*=>\s*"(CITO_[A-Z0-9_]+)"/gm)) expected.add(name);
  for (const name of internalEnv) expected.delete(name);

  // The dynamic family is documented once; explicit keys are only valid for
  // manifest-declared Hub-scoped fields (including the uppercase legacy alias).
  const family = 'CITO_PLUGIN_<ID>_<KEY>';
  const seedKeys = new Set();
  if (hub.includes('env_value(&format!("CITO_PLUGIN_{prefix}_{snake}"))')) {
    expected.add(family);
    for (const {id, kind, fields} of manifests) {
      if (kind !== 'human-channel') continue;
      for (const {key, scope} of fields ?? []) {
        if (scope !== 'hub') continue;
        const prefix = `CITO_PLUGIN_${id.replaceAll('-', '_').toUpperCase()}_`;
        seedKeys.add(prefix + key.replace(/(?!^)[A-Z]/g, letter => `_${letter}`).toUpperCase());
        if (hub.includes('env_value(&format!("CITO_PLUGIN_{prefix}_{}", key.to_uppercase()))')) {
          seedKeys.add(prefix + key.toUpperCase());
        }
      }
    }
  }

  const tables = [...sectionFrom(hosting, 'environment').matchAll(/<table\b[^>]*>([\s\S]*?)<\/table>/g)];
  assert.ok(tables.length, 'hosting.html #environment: missing tables');
  const documented = new Set();
  for (const [, table] of tables) {
    const names = new Set();
    for (const [name, description] of tableRows(table)) {
      assert.ok(name?.startsWith('CITO_'), `hosting.html #environment: invalid variable row ${name}`);
      assert.ok(!names.has(name), `hosting.html #environment: duplicate ${name} in one table`);
      assert.ok(description, `hosting.html #environment: ${name} missing behavior`);
      names.add(name);
      documented.add(name);
    }
    assert.ok(names.size, 'hosting.html #environment: empty variable table');
  }
  const errors = inventoryDrift('hosting.html #environment', documented.difference(seedKeys), expected);
  assert.ok(!errors.length, errors.join('\n'));
});

const flags = text => new Set(text.match(/(?<![\w-])-{1,2}[a-z][\w-]*/g));
const usage = text => {
  const body = text.match(/\bconst USAGE:\s*&str\s*=\s*"([^"]+)";/)?.[1];
  assert.ok(body, 'Missing Rust USAGE literal');
  return body;
};

// Separate inbox's read/ack and policy forms so moving a flag to the wrong
// synopsis fails even if the combined command-level flag set is unchanged.
function synopses(text) {
  const result = new Map();
  for (const [, name, body] of text.matchAll(/^[ \t]*(?:Usage: )?cito ([\w-]+)([^\n]*(?:\n[ \t]+\[[^\n]*)*)/gm)) {
    const key = name.startsWith('-') ? 'cito' : name === 'inbox'
      ? `inbox ${/^\s+\[pause\|resume\]/.test(body) ? 'policy' : 'read'}` : name;
    result.set(key, (result.get(key) ?? new Set()).union(flags(`${name}${body}`)));
  }
  return result;
}

const architecture = documents.get('docs/architecture.html');
test('architecture CLI synopsis flags match Rust usage', () => {
  const cli = coreSource('cli.rs');
  const mainUsage = usage(cli);
  const commandSection = mainUsage.match(/\nCommands:\n([\s\S]+?)\n\n/)?.[1];
  assert.ok(commandSection, 'cli.rs USAGE: missing commands');
  const commands = new Set([...commandSection.matchAll(/^\s+([\w-]+)\s+/gm)].map(([, name]) => name));
  const commandUsage = cli.match(/\bfn command_usage\([^\n]*\{([\s\S]*?)\n}/)?.[1];
  assert.ok(commandUsage, 'cli.rs: missing command_usage');
  const expected = synopses(mainUsage);
  // The root USAGE mentions `help` separately from the command inventory.
  expected.delete('help');
  for (const [, name, literal] of commandUsage.matchAll(/"([\w-]+)"\s*=>\s*"((?:[^"\\]|\\.)*)"/g)) {
    const forms = synopses(literal.replaceAll('\\n', '\n'));
    assert.ok(forms.size, `cli.rs command_usage: missing synopsis for ${name}`);
    for (const [key, value] of forms) expected.set(key, value);
  }
  for (const name of ['hub', 'setup']) expected.set(name, flags(usage(coreSource(`${name}.rs`))));
  const sourceCommands = new Set([...expected.keys()].filter(key => key !== 'cito').map(key => key.split(' ')[0]));
  assert.deepEqual(inventoryDrift('cli.rs USAGE vs command usage', commands, sourceCommands), []);

  const cliReference = codeBlocks(sectionFrom(architecture, 'cli-commands')).map(([, , , code]) => decodeHtml(code));
  const documented = synopses(cliReference.join('\n'));
  const errors = inventoryDrift('architecture.html CLI forms', new Set(documented.keys()), new Set(expected.keys()));
  for (const [key, expectedFlags] of expected) {
    if (documented.has(key)) errors.push(...inventoryDrift(`architecture.html cito${key === 'cito' ? '' : ` ${key}`}`, documented.get(key), expectedFlags));
  }
  assert.ok(!errors.length, errors.join('\n'));
});

test('architecture MCP table matches the published tool schemas', () => {
  const literal = coreSource('daemon/mcp.rs').match(/\bfn tools_list\(\)[^\n]*\{\s*let mut tools = json!\((\{[\s\S]*?\})\);/)?.[1];
  assert.ok(literal, 'mcp.rs: missing tools_list JSON literal');
  const {tools} = JSON.parse(literal);
  assert.ok(tools.length, 'mcp.rs: empty tools_list');
  const table = sectionFrom(architecture, 'mcp-tools').match(/<table\b[^>]*>([\s\S]*?)<\/table>/)?.[1];
  assert.ok(table, 'architecture.html #mcp-tools: missing tool table');
  const documented = new Map();
  for (const [name, parameters] of tableRows(table)) {
    assert.ok(name && !documented.has(name), `architecture.html MCP: missing or duplicate tool name ${name}`);
    const params = parameters?.match(/^\{([^}]*)\}$/)?.[1];
    assert.ok(params !== undefined, `architecture.html MCP: missing parameter keys for ${name}`);
    const keys = params.split(',').map(param => param.trim()).filter(Boolean);
    assert.equal(new Set(keys.map(key => key.replace(/\?$/, ''))).size, keys.length, `architecture.html MCP: duplicate key for ${name}`);
    documented.set(name, new Set(keys));
  }
  const errors = inventoryDrift('architecture.html MCP tools', new Set(documented.keys()), new Set(tools.map(tool => tool.name)));
  for (const {name, inputSchema} of tools) {
    if (!documented.has(name)) continue;
    const required = new Set(inputSchema.required);
    const params = new Set(Object.keys(inputSchema.properties).map(key => required.has(key) ? key : `${key}?`));
    errors.push(...inventoryDrift(`architecture.html MCP ${name} parameters`, documented.get(name), params));
  }
  assert.ok(!errors.length, errors.join('\n'));
});

test('homepage harness order, IDs, and capability tiers match bundled agent manifests', () => {
  const harnesses = new Map(manifests.filter(manifest => manifest.kind === 'agent-harness').map(manifest => [manifest.id, manifest]));
  assert.ok(harnesses.size, 'Missing agent-harness manifests');
  const cards = elementsWith(homepage, 'class', (classes, tag) => tag === 'div' && classes?.split(/\s+/).includes('harness-card'));
  const documented = new Map();
  for (const [, card] of cards) {
    const link = card.match(/<a\b([^>]*)>/)?.[1];
    assert.ok(link, 'index.html: harness card missing guide link');
    const target = new URL(attributes(link).href, publishedSite);
    const id = decodeURIComponent(target.hash.slice(1));
    assert.ok(isPublished(target) && sitePath(target) === 'docs/guide.html' && anchorIds.get('docs/guide.html').has(id),
      `index.html: invalid harness guide link ${target}`);
    assert.ok(!documented.has(id), `index.html: duplicate harness ${id}`);
    documented.set(id, {
      label: decodeHtml(card.match(/<h3 class="harness-name">([^<]+)<\/h3>/)?.[1] ?? ''),
      tier: card.match(/<span class="harness-tag">Agent App · ([^<]+)<\/span>/)?.[1].trim().toLowerCase()
    });
  }
  const errors = inventoryDrift('index.html harness IDs', new Set(documented.keys()), new Set(harnesses.keys()));
  const orderedIds = [...harnesses.values()].sort((a, b) => a.order - b.order).map(({id}) => id);
  assert.deepEqual([...documented.keys()], orderedIds, 'index.html: harness card order');
  for (const [id, {label, tier}] of documented) {
    const manifest = harnesses.get(id);
    if (!manifest) continue;
    if (label !== manifest.displayName) errors.push(`index.html ${id}: expected name ${manifest.displayName}, found ${label}`);
    if (tier !== (manifest.tier ?? 'stable')) errors.push(`index.html ${id}: expected tier ${manifest.tier ?? 'stable'}, found ${tier}`);
  }
  assert.ok(!errors.length, errors.join('\n'));
});

test('README published Pages URLs resolve to existing pages and anchors', () => {
  const links = [...readme.matchAll(/https:\/\/tefx\.github\.io\/cito\/[^\s<>"'`\])]*/g)]
    .map(([link]) => decodeHtml(link));
  assert.ok(links.length, 'README.md: no published Pages links');
  const errors = [];
  for (const link of new Set(links)) {
    const target = new URL(link);
    const ids = isPublished(target) && anchorIds.get(sitePath(target));
    const fragment = decodeURIComponent(target.hash.slice(1));
    if (!ids) errors.push(`README.md: missing page ${link}`);
    else if (fragment && !ids.has(fragment)) errors.push(`README.md: missing anchor ${link}`);
  }
  assert.ok(!errors.length, errors.join('\n'));
});
