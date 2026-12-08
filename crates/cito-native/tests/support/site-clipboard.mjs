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
const architecture = documents.get('docs/architecture.html');
const hosting = documents.get('docs/hosting.html');
const deployment = readFileSync(new URL('../deploy/hub/README.md', site), 'utf8');
const readme = readFileSync(new URL('../README.md', site), 'utf8');

assert.doesNotMatch(deployment, /^\|.*`CITO_|^#{2,} .*Environment Variable/im, 'Quickstart must not duplicate the environment reference');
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

test('all published pages carry the canonical URL, social metadata, and static release footer', () => {
  const card = new URL('assets/og-card.png', publishedSite).href;
  for (const [page, html] of documents) {
    const metadata = new Map([...html.matchAll(/<meta\b([^>]*)>/gi)].map(([, attrs]) => {
      const {name, property, content} = attributes(attrs);
      return [property ?? name, content];
    }));
    const canonical = new URL(page === 'index.html' ? './' : page, publishedSite).href;
    assert.ok([...html.matchAll(/<link\b([^>]*)>/g)].some(([, attrs]) => {
      const {rel, href} = attributes(attrs);
      return rel === 'canonical' && href === canonical;
    }), page);
    assert.equal(metadata.get('og:url'), canonical, page);
    assert.equal(metadata.get('og:type'), page === 'index.html' ? 'website' : 'article', page);
    assert.equal(metadata.get('og:image'), card, page);
    assert.equal(metadata.get('twitter:card'), 'summary_large_image', page);
    for (const key of ['title', 'description', 'image']) {
      assert.ok(metadata.get(`og:${key}`), `${page}: missing og:${key}`);
      assert.equal(metadata.get(`twitter:${key}`), metadata.get(`og:${key}`), page);
    }
    const version = metadata.get('application-version');
    assert.ok(readme.includes(`# -> cito v${version}`), page);
    assert.match(html, new RegExp(`<footer\\b[^>]*>\\s*<strong>Cito v${version.replaceAll('.', '\\.')}</strong>`), page);
    assert.doesNotMatch(html, /<[a-z][^>]*\sstyle\s*=/i, page);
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
  for (const [, markup] of html.matchAll(/<[a-z][\w-]*\b([^>]*)>/gi)) {
    const src = attributes(markup).src;
    if (src === undefined) continue;
    const target = new URL(decodeHtml(src), new URL(page, publishedSite));
    if (isPublished(target)) assertSiteFile(target, `${page}: src ${src}`);
    else assert.match(src, /^(?:https?:|data:|\/\/)/i, `${page}: src escapes site root: ${src}`);
  }
  for (const [, markup] of html.matchAll(/<source\b([^>]*)>/gi)) {
    const {srcset} = attributes(markup);
    if (srcset === undefined) continue;
    // Published source sets use site-local URLs, optionally with a size descriptor.
    for (const candidate of decodeHtml(srcset).split(',')) {
      const src = candidate.trim().split(/\s+/)[0];
      const target = new URL(src, new URL(page, publishedSite));
      assert.ok(src && isPublished(target), `${page}: invalid source srcset URL: ${src}`);
      assertSiteFile(target, `${page}: srcset ${src}`);
    }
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
test('hosting examples agree on OIDC callback and guard the SQLite backup source', () => {
  const oidc = hostingExamples.join('\n').match(/(?:^|\n).*\bcito hub .* --auth oidc [^\n]+/)?.[0];
  assert.ok(oidc, 'Missing standalone OIDC command');
  const [, client] = oidc.match(/--client-id\s+(\S+)/) ?? [];
  const [, port] = oidc.match(/--redirect-port\s+(\d+)/) ?? [];
  assert.ok(client, 'OIDC command needs a client ID');
  assert.equal(port, '8400');
  const settings = hostingExamples.map(example => {
    if (example.startsWith('{')) return JSON.parse(example);
    return null;
  }).find(value => value?.hubs?.work)?.hubs.work;
  assert.equal(settings?.clientId, client);
  assert.equal(settings?.redirectPort, Number(port));
  const backup = hostingExamples.find(example => example.includes('.backup '));
  assert.match(backup ?? '', /^test -s (\S+) &&\n\s+sqlite3 'file:\1\?mode=rw' .*\.backup /);
});

test('homepage install buttons copy the canonical Homebrew command', async () => {
  const homepageCopy = [...homepage.matchAll(/<button\b([^>]*)>([\s\S]*?)<\/button>/g)]
    .filter(([, attrs]) => attributes(attrs).class?.split(/\s+/).includes('copy-command-pill'));
  assert.ok(homepageCopy.length > 0, 'index.html: missing install copy control');
  for (const [, attrs, label] of homepageCopy) {
    assert.doesNotMatch(attrs, /\bdata-copy-command\b/, 'index.html: install text must come from the visible code');
    const visible = decodeHtml(label.match(/<code\b[^>]*>([^<]+)<\/code>/)?.[1] ?? '');
    assert.equal(visible, installCommand, 'index.html: incorrect visible install command');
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

test('responsive topology reserves each SVG aspect ratio and exposes accessible labels', () => {
  const picture = architecture.match(/<picture>\s*<source\b([^>]*)>\s*<img\b([^>]*)>\s*<\/picture>/);
  assert.ok(picture, 'Topology: missing responsive picture');
  const mobile = attributes(picture[1]);
  const desktop = attributes(picture[2]);
  assert.equal(mobile.media, '(max-width: 760px)');
  assert.equal(mobile.srcset, '../assets/art/architecture-topology-mobile.svg');
  assert.equal(desktop.src, '../assets/art/architecture-topology.svg');
  assert.ok(desktop.alt?.trim(), 'Topology: missing image alternative text');
  for (const {src, srcset, width, height} of [mobile, desktop]) {
    const path = src ?? srcset;
    const diagram = readFileSync(new URL(path, new URL('docs/architecture.html', site)), 'utf8');
    const svg = diagram.match(/<svg\b([^>]*)>/);
    assert.ok(svg, `${path}: missing SVG root`);
    const attrs = attributes(svg[1]);
    assert.ok(Number(width) > 0 && Number(height) > 0, `${path}: missing image dimensions`);
    assert.equal(attrs.width, width, path);
    assert.equal(attrs.height, height, path);
    assert.equal(attrs.viewBox, `0 0 ${width} ${height}`, path);
    const ids = [];
    for (const tag of ['title', 'desc']) {
      const label = diagram.match(new RegExp(`<${tag}\\b([^>]*)>([^<]+)</${tag}>`));
      assert.ok(label?.[2].trim(), `${path}: missing ${tag}`);
      const {id} = attributes(label[1]);
      assert.ok(id, `${path}: ${tag} is missing its ID`);
      ids.push(id);
    }
    assert.notEqual(ids[0], ids[1], `${path}: duplicate label IDs`);
    assert.deepEqual(attrs['aria-labelledby']?.split(/\s+/), ids, path);
  }
});
const css = readFileSync(new URL('styles/main.css', site), 'utf8');

test('first-signal stages have native controls and reachable panels without JavaScript', () => {
  const controls = [...homepage.matchAll(/<input\b([^>]*)>/g)].map(([, markup]) => attributes(markup));
  const steps = controls.filter(control => control.type === 'radio' && control.name === 'first-signal');
  assert.equal(steps.length, 3);
  for (const {id, 'aria-controls': panel} of steps) {
    assert.match(homepage, new RegExp(`<label for="${id}">[^<]+</label>`));
    assert.ok(anchorIds.get('index.html').has(panel));
    assert.match(css, new RegExp(`#${id}:checked\\s*~\\s*#${panel}[^{}]*[\\s\\S]*?\\{\\s*visibility: visible;`));
  }
  assert.doesNotMatch(css, /(?:html|body)\s*\{[^}]*overflow(?:-x)?:\s*(?:hidden|clip)/, 'Do not hide page overflow');
});

test('docs expose complete page outlines at all widths and honor legacy fragments', () => {
  assert.match(css, /\.toc-desktop\b[^{}]*\{[^}]*position:\s*sticky/);
  for (const [page, html] of documents) {
    if (!page.startsWith('docs/')) continue;
    const headingIds = [...html.matchAll(/<h[23] id="([^"]+)">/g)].map(([, id]) => id);
    const compact = html.match(/<details class="toc-compact">\s*<summary>On this page<\/summary>([\s\S]+?)<\/details>/)?.[1];
    const desktop = html.match(/<nav class="toc-desktop"[^>]*>([\s\S]+?)<\/nav>/)?.[1];
    for (const outline of [compact, desktop]) {
      assert.ok(outline, `${page}: missing page outline`);
      assert.deepEqual([...outline.matchAll(/href="#([^"]+)"/g)].map(([, id]) => id), headingIds, page);
    }
    for (const id of headingIds) assert.ok(html.includes(`class="heading-anchor" href="#${id}"`), `${page}#${id}`);
    for (const direction of ['prev', 'next']) assert.ok(html.includes(`rel="${direction}"`), page);
  }
  const legacy = {
    'index.html': ['workflows-heading', 'harnesses-heading', 'channel-heading', 'cta-heading',
      ...['01-enroll', '01-discover', '03-apps', '03-channels', '03-hubs'].flatMap(step => [`moment-${step}`, `moment-${step}-tab`])],
    'docs/guide.html': ['installation', 'agent-apps', 'settings-walkthrough', 'telegram-pairing', 'lan-and-team-hubs', 'pi', 'codex', 'antigravity', 'claude'],
    'docs/hosting.html': ['standalone', 'docker', 'systemd', 'reverse-proxy', 'oidc', 'telegram', 'backup', 'environment'],
    'docs/plugins.html': ['overview', 'agent-plugins', 'human-plugins', 'two-scope-fields'],
    'docs/architecture.html': ['ontology', 'addressing', 'read-sync', 'three-layers', 'mcp-tools', 'cli-commands'],
  };
  for (const [page, ids] of Object.entries(legacy)) {
    for (const id of ids) assert.ok(anchorIds.get(page).has(id), `Missing legacy fragment ${page}#${id}`);
  }
});

test('published screenshots expose alternative text and reserve their natural aspect ratio', () => {
  for (const [page, html] of documents) {
    for (const [, markup] of html.matchAll(/<img\b([^>]*src="[^" ]*\/screenshots\/[^" ]+"[^>]*)>/g)) {
      const {src, alt, width, height} = attributes(markup);
      assert.ok(alt?.trim(), `${page}: missing alternative text for ${src}`);
      const png = readFileSync(new URL(src, new URL(page, site)));
      assert.equal(Number(width), png.readUInt32BE(16));
      assert.equal(Number(height), png.readUInt32BE(20));
    }
  }
});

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
        /\b(?:env::var(?:_os)?|env_value|env_path|config_home|resolve_cli_binary)\(\s*(?:&?req,\s*)?"(CITO_[A-Z0-9_]+)"|\bprocess\.env\.(CITO_[A-Z0-9_]+)\b|\b(?:process\.env|processInfo\.environment)\[\s*["'](CITO_[A-Z0-9_]+)["']\s*\]/g
      )) expected.add(rust ?? member ?? indexed);
      // Signing tries a literal list of fallback keys. Require the closure to read its own iterator item.
      for (const [, keys] of text.matchAll(
        /\[\s*((?:"[A-Z][A-Z0-9_]*"\s*,\s*)*"[A-Z][A-Z0-9_]*")\s*,?\s*\]\s*\.into_iter\(\)\s*\.find_map\(\s*\|([a-z_]\w*)\|\s*env::var\(\s*\2\s*\)/g
      )) {
        for (const [, name] of keys.matchAll(/"(CITO_[A-Z0-9_]+)"/g)) expected.add(name);
      }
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

test('architecture CLI synopsis flags match Rust usage', () => {
  const cli = coreSource('cli.rs');
  const mainUsage = usage(cli);
  const commandSection = mainUsage.match(/\nCommands:\n([\s\S]+?)\n\n/)?.[1];
  assert.ok(commandSection, 'cli.rs USAGE: missing commands');
  const commands = new Set([...commandSection.matchAll(/^\s+([\w-]+)\s+/gm)].map(([, name]) => name));
  const commandUsage = cli.match(/\bfn command_usage\([^\n]*\{([\s\S]*?)\n}/)?.[1];
  assert.ok(commandUsage, 'cli.rs: missing command_usage');
  const expected = synopses(mainUsage);
  const selectorSynopsis = new Map();
  const normalize = text => text.trim().replace(/\s+/g, ' ');
  // The root USAGE mentions `help` separately from the command inventory.
  expected.delete('help');
  for (const [, name, literal] of commandUsage.matchAll(/"([\w-]+)"\s*=>\s*(?:\{\s*)?"((?:[^"\\]|\\.)*)"/g)) {
    const forms = synopses(literal.replaceAll('\\n', '\n'));
    assert.ok(forms.size, `cli.rs command_usage: missing synopsis for ${name}`);
    for (const [key, value] of forms) expected.set(key, value);
    if (name === 'inbox' || name === 'send') {
      selectorSynopsis.set(name, normalize(literal.split(/\n(?=[A-Z])/)[0].replace(/^Usage: /, '')));
    }
  }
  for (const name of ['hub', 'setup']) expected.set(name, flags(usage(coreSource(`${name}.rs`))));
  const sourceCommands = new Set([...expected.keys()].filter(key => key !== 'cito').map(key => key.split(' ')[0]));
  assert.deepEqual(inventoryDrift('cli.rs USAGE vs command usage', commands, sourceCommands), []);

  const cliReference = codeBlocks(sectionFrom(architecture, 'cli-commands')).map(([, , , code]) => decodeHtml(code));
  const design = readFileSync(new URL('docs/DESIGN.md', root), 'utf8');
  const designSelectorBlock = design.match(/#### Send and inbox CLI synopsis\s+```text\n([\s\S]+?)\n```/)?.[1];
  assert.ok(designSelectorBlock, 'DESIGN.md: missing send and inbox synopsis');
  const designForms = designSelectorBlock.split(/\n(?=cito send|cito inbox \[--hub)/);
  for (const [name, synopsis] of selectorSynopsis) {
    assert.equal(normalize(cliReference.find(example => example.startsWith(`cito ${name} `)) ?? ''), synopsis, `architecture.html #cmd-${name}`);
    assert.equal(normalize(designForms.find(example => example.startsWith(`cito ${name} `)) ?? ''), synopsis, `DESIGN.md cito ${name}`);
  }
  const setupForms = cliReference.filter(example => example.startsWith('cito setup ')).join('\n').split('\n');
  assert.deepEqual(setupForms.filter(line => line.includes('--open-app')), ['cito setup --open-app']);
  const setupUsage = usage(coreSource('setup.rs'));
  assert.match(setupUsage, /Auth mode 'none' means No Auth\./);
  assert.match(sectionFrom(architecture, 'cli-commands'), /Auth mode <code>none<\/code> means <strong>No Auth<\/strong>/);
  const documented = synopses(cliReference.join('\n'));
  const errors = inventoryDrift('architecture.html CLI forms', new Set(documented.keys()), new Set(expected.keys()));
  for (const [key, expectedFlags] of expected) {
    if (documented.has(key)) errors.push(...inventoryDrift(`architecture.html cito${key === 'cito' ? '' : ` ${key}`}`, documented.get(key), expectedFlags));
  }
  assert.ok(!errors.length, errors.join('\n'));
});

test('architecture MCP reference cards match published tool schemas', () => {
  // Pages runs on Linux; use the same bundled document the native handler serves.
  // The native distribution test supplies the live MCP response instead.
  const {tools} = JSON.parse(process.env.CITO_MCP_TOOLS_JSON ?? coreSource('daemon/tools.json'));
  assert.ok(Array.isArray(tools) && tools.length, 'Missing MCP schemas');
  assert.equal(new Set(tools.map(tool => tool.name)).size, tools.length, 'Duplicate MCP tool');
  const documented = new Map();
  const reference = sectionFrom(architecture, 'mcp-tools');
  for (const [, id, name, signature] of reference.matchAll(/<h4 id="([^"]+)"><code>([^<]+)<\/code>.*?<\/h4>\s*<code class="reference-signature">([^<]+)<\/code>/g)) {
    assert.equal(id, name, 'MCP tool needs a direct fragment');
    const parameters = decodeHtml(signature);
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

test('homepage compatibility rows match bundled agent manifests', () => {
  const harnesses = manifests.filter(manifest => manifest.kind === 'agent-harness').sort((a, b) => a.order - b.order);
  const matrix = homepage.match(/<table[^>]*aria-labelledby="harnesses-heading"[^>]*>([\s\S]+?)<\/table>/)?.[1];
  assert.ok(matrix, 'Missing compatibility matrix');
  const rows = tableRows(matrix);
  assert.ok(harnesses.length > 0);
  assert.equal(rows.length, harnesses.length);
  const surfaces = value => value.split(/ · |, /).filter(part => part !== '—');
  for (const [i, manifest] of harnesses.entries()) {
    const [label, terminal, desktop] = rows[i];
    const tier = manifest.tier ?? 'stable';
    assert.equal(label, `${manifest.displayName}${tier === 'experimental' ? ' Experimental' : ''}`);
    assert.deepEqual([...surfaces(terminal), ...surfaces(desktop)], surfaces(manifest.surfaces));
    assert.ok(matrix.includes(`./docs/guide.html#${manifest.id}"`));
  }
});

// This repo uses inline Markdown links, ATX headings, and occasional HTML asset links.
const markdown = ['README.md', ...readdirSync(new URL('docs/', root)).filter(name => name.endsWith('.md')).map(name => `docs/${name}`)];
const unfenced = text => text.replace(/^```[^\n]*\n[\s\S]*?^```[ \t]*$/gm, '');
function markdownAnchors(text) {
  const ids = new Set();
  for (const [, heading] of unfenced(text).matchAll(/^#{1,6}\s+(.+)$/gm)) {
    const base = heading.trim().toLowerCase().replace(/[^\p{L}\p{N}_ -]/gu, '').replaceAll(' ', '-');
    let id = base;
    for (let i = 1; ids.has(id); i++) id = `${base}-${i}`;
    ids.add(id);
  }
  for (const [, id] of text.matchAll(/<a (?:id|name)="([^"]+)"/g)) ids.add(id);
  return ids;
}

test('docs align on No Auth and Two-Tier Hub Trust terminology', () => {
  const guide = documents.get('docs/guide.html');
  const design = readFileSync(new URL('../docs/DESIGN.md', site), 'utf8');
  for (const [label, text] of [
    ['docs/DESIGN.md', design],
    ['site/docs/guide.html', guide],
    ['site/docs/hosting.html', hosting],
    ['site/docs/architecture.html', architecture],
  ]) {
    assert.doesNotMatch(text, /\bAccess:\s*Trusted\b|\bTrusted sharing\b|\bTrusted \(<code>none<\/code>\)|\btrusted-network\b/i,
      `${label}: replace ambiguous Trusted auth terminology with No Auth`);
    assert.match(text, /\bNo Auth\b/, `${label}: missing No Auth terminology`);
    assert.match(text, /\b(?:HubTrust|Hub Trust)\b/, `${label}: missing HubTrust / Hub Trust documentation`);
    assert.match(text, /\buntrusted\b/i, `${label}: missing untrusted trust-tier documentation`);
  }
  assert.match(design, /\bremote_ingress\b.*\bcard_trust\b.*\bbatch_submitted\b/s,
    'docs/DESIGN.md: missing v7 additive local_signals columns');
});

test('README and repo docs link to existing files and fragments', () => {
  for (const page of markdown) {
    const location = new URL(page, root);
    const prose = unfenced(readFileSync(location, 'utf8'));
    const links = [
      ...[...prose.matchAll(/\[[^\]\n]+\]\(([^\s)]+)(?:\s+"[^"]*")?\)/g)].map(([, href]) => href),
      ...[...prose.matchAll(/<(?:a|img|source)\b([^>]*)>/gi)].map(([, attrs]) => {
        const {href, src, srcset} = attributes(attrs);
        return href ?? src ?? srcset;
      }).filter(Boolean),
    ];
    for (const link of links) {
      const target = new URL(decodeHtml(link), location);
      const fragment = decodeURIComponent(target.hash.slice(1));
      if (isPublished(target)) {
        assertSiteFile(target, `${page}: ${link}`);
        if (fragment) assert.ok(anchorIds.get(sitePath(target))?.has(fragment), `${page}: missing anchor ${link}`);
      } else if (target.protocol === 'file:') {
        assert.ok(existsSync(target), `${page}: broken link ${link}`);
        if (fragment && target.pathname.endsWith('.md')) {
          assert.ok(markdownAnchors(readFileSync(target, 'utf8')).has(fragment), `${page}: missing anchor ${link}`);
        } else if (fragment && target.href.startsWith(site.href)) {
          const path = decodeURIComponent(target.pathname.slice(site.pathname.length));
          assert.ok(anchorIds.get(path)?.has(fragment), `${page}: missing anchor ${link}`);
        }
      }
    }
  }
});
