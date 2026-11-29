// purpose: execute shipped clipboard and workflow controls using the actual page markup.
// usage: node site-clipboard.mjs (invoked by the Rust integration suite).
// effects: none outside VM contexts.
// requires: Node.js standard library only.
import assert from 'node:assert/strict';
import {existsSync, readFileSync, readdirSync} from 'node:fs';
import {runInNewContext} from 'node:vm';
const site = new URL('../../../../site/', import.meta.url);
const source = readFileSync(new URL('scripts/hero-preview.js', site), 'utf8');

function fixture(writeText, command = 'brew install --cask tefx/tap/cito', code = null) {
  const badge = {textContent: 'Copy', setAttribute() {}};
  let click, now = 0, nextTimer = 0;
  const timers = new Map();
  const button = {
    disabled: false, getAttribute: () => command, querySelector: () => badge,
    hasAttribute: name => name === 'data-copy-code' && code !== null,
    closest: selector => {
      assert.equal(selector, '.code-block');
      return {querySelector: selector => {
        assert.equal(selector, 'pre code');
        return {textContent: code};
      }};
    },
    addEventListener: (_event, handler) => { click = handler; }
  };
  runInNewContext(source, {
    document: {querySelectorAll: selector => selector === '[data-copy-command], [data-copy-code]' ? [button] : [], querySelector: () => null},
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
let resolve;
const writes = [];
const f = fixture(command => { writes.push(command); return new Promise(r => { resolve = r; }); });
const pending = f.click();
assert.equal(f.badge.textContent, 'Copy');
assert.equal(f.button.disabled, true);
await f.click();
assert.deepEqual(writes, ['brew install --cask tefx/tap/cito']);
resolve();
await pending;
assert.equal(f.badge.textContent, 'Copied ✓');
assert.equal(f.button.disabled, false);
f.advance(1999);
assert.equal(f.badge.textContent, 'Copied ✓');
f.advance(1);
assert.equal(f.badge.textContent, 'Copy');
const fallback = fixture(async command => assert.equal(command, 'brew install --cask tefx/tap/cito'), null);
await fallback.click();
assert.equal(fallback.badge.textContent, 'Copied ✓');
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

const pages = readdirSync(site, {recursive: true}).filter(name => name.endsWith('.html')).sort();
for (const required of ['index.html', 'docs/guide.html', 'docs/hosting.html', 'docs/plugins.html', 'docs/architecture.html']) {
  assert.ok(pages.includes(required), `Missing required page: ${required}`);
}
const documents = new Map(pages.map(page => [page, readFileSync(new URL(page, site), 'utf8')]));
const homepage = documents.get('index.html');
const hosting = documents.get('docs/hosting.html');
const deployment = readFileSync(new URL('../deploy/hub/README.md', site), 'utf8');
const readme = readFileSync(new URL('../README.md', site), 'utf8');

// The operator page owns the reference. Check the required inventory in its tables,
// not duplicated prose or environment-variable mentions in examples.
const environment = hosting.slice(hosting.indexOf('<h2 id="environment">'));
for (const [section, keys] of Object.entries({
  'Hub Server': `HUB_PORT HUB_NAME HUB_BIND HUB_DATA_DIR AUTH_MODE HUB_TOKEN OIDC_ISSUER
    OIDC_CLIENT_ID OIDC_REDIRECT_PORT OIDC_ADMIN_USERS JWKS_COOLDOWN_MS PLUGIN_<ID>_<KEY>`,
  'Client & Daemon': `STATE_DIR CONFIG_PATH HUB HUB_URL NATS_URL USER HOST_NAME DAEMON_PORT
    OIDC_REDIRECT_PORT BROWSER_BIN TAILSCALE_HOST DISABLE_TAILSCALE_PROBE DISABLE_UI UI_BINARY
    UI_HEADLESS CODESIGN_IDENTITY`,
  'Agent & Channel Plugins': `PLUGIN_PATH PLUGIN_DIR BUILTIN_PLUGINS_DIR PI_HOME CODEX_HOME
    CLAUDE_HOME ANTIGRAVITY_HOME CODEX_BIN OPEN_BIN CLAUDE_CHANNEL ENDPOINT_PID
    PI_PROCESS_DISCOVERY PI_REQUIRE_BRIDGE PI_ALLOW_HEADLESS_DISCOVERY`
})) {
  const heading = section.replaceAll('&', '&amp;');
  const table = environment.match(new RegExp(`<h3>${heading}</h3>\\s*<div\\b[^>]*><table\\b[^>]*>([\\s\\S]*?)</table>`));
  assert.ok(table, `hosting.html: missing ${section} table`);
  const rows = [...table[1].matchAll(/<tr>\s*<td><code>(CITO_[^<]+)<\/code><\/td>\s*<td>(.*?)<\/td>\s*<\/tr>/gs)];
  const names = new Set(rows.map(([, name]) => decodeHtml(name)));
  assert.equal(names.size, rows.length, `${section}: duplicate variable`);
  for (const key of keys.split(/\s+/)) assert.ok(names.has(`CITO_${key}`), `${section}: missing CITO_${key}`);
  for (const [, name, description] of rows) assert.ok(description.trim(), `${name}: missing behavior`);
}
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

const attributes = markup => Object.fromEntries([...markup.matchAll(/(?:^|\s)([\w-]+)="([^"]*)"/g)].map(match => [match[1], match[2]]));
const publishedSite = new URL('.', homepage.match(/<link rel="canonical" href="([^"]+)"/)[1]);
const anchorIds = new Map();
for (const [page, html] of documents) {
  const ids = [...html.matchAll(/<[a-z][\w-]*\b([^>]*)>/gi)]
    .map(([, attrs]) => attributes(attrs).id).filter(id => id !== undefined).map(decodeHtml);
  assert.equal(new Set(ids).size, ids.length, `${page}: duplicate IDs`);
  anchorIds.set(page, new Set(ids));
}
const download = 'https://github.com/Tefx/cito/releases/latest/download/Cito-macos-arm64.zip';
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
  for (const [, anchor, label, link] of html.matchAll(/<a\b([^>]*)>([\s\S]*?)<\/a>|<link\b([^>]*)>/g)) {
    const attrs = attributes(anchor ?? link);
    assert.ok(attrs.href, `${page}: ${anchor === undefined ? 'link' : 'a'} missing href`);
    const href = decodeHtml(attrs.href);
    const target = new URL(href, new URL(page, publishedSite));
    if (target.origin === publishedSite.origin && target.pathname.startsWith(publishedSite.pathname)) {
      const path = target.pathname.slice(publishedSite.pathname.length).replace(/(^|\/)$/, '$1index.html');
      const fragment = decodeURIComponent(target.hash.slice(1));
      assert.ok(existsSync(new URL(path, site)), `${page}: broken link ${href}`);
      if (fragment) {
        assert.ok(anchorIds.get(decodeURIComponent(path))?.has(fragment), `${page}: missing anchor ${href}`);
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
  return html.replace(/&(#x[0-9a-f]+|#\d+|amp|lt|gt|quot|apos);/gi, (_match, entity) => {
    const named = {amp: '&', lt: '<', gt: '>', quot: '"', apos: "'"};
    if (entity.startsWith('#')) return String.fromCodePoint(entity[1].toLowerCase() === 'x' ? parseInt(entity.slice(2), 16) : Number(entity.slice(1)));
    return named[entity];
  });
}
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
  const examples = [];
  examplesByPage.set(page, examples);
  const blocks = [...html.matchAll(/<div class="code-block">\s*<button\b([^>]*)>([\s\S]*?)<\/button>\s*<pre\b[^>]*><code(?: [^>]*)?>([\s\S]*?)<\/code><\/pre>\s*<\/div>/g)];
  assert.equal(blocks.length, pres.length, `${page}: every pre needs a copy control`);
  assert.ok(blocks.length > 0, `${page}: no code examples`);
  for (const [, attrs, label, code] of blocks) {
    assert.match(attrs, /\bdata-copy-code\b/);
    assert.match(attrs, /type="button"/);
    assert.match(attrs, /aria-label="Copy code block"/);
    assert.match(label, /<span data-copy-badge>Copy<\/span>/);
    const expected = decodeHtml(code);
    const writes = [];
    const block = fixture(async text => writes.push(text), null, expected);
    await block.click();
    assert.deepEqual(writes, [expected], page);
    assert.equal(block.badge.textContent, 'Copied ✓');
    block.advance(1999);
    assert.equal(block.badge.textContent, 'Copied ✓');
    block.advance(1);
    assert.equal(block.badge.textContent, 'Copy');
    examples.push(writes[0]);
  }
}
const cli = examplesByPage.get('docs/architecture.html').find(example => example.startsWith('cito status'));
assert.ok(cli, 'architecture.html: missing copyable CLI reference');
assert.match(cli, /^cito status \[--hub <hub>\] \[--json\]$/m);
const inboxPolicy = cli.match(/^cito inbox \[pause\|resume\].*\n +\[--scope .*\]$/m)?.[0];
assert.ok(inboxPolicy, 'architecture.html: missing inbox policy synopsis');
for (const alias of ['--only-me', '--everyone', '--self', '--workspace']) {
  assert.ok(inboxPolicy.includes(` ${alias} `), `architecture.html: missing inbox policy alias ${alias}`);
}
const hostingExamples = examplesByPage.get('docs/hosting.html');
const nginx = hostingExamples.find(example => example.startsWith('location / {'));
assert.ok(nginx, 'hosting.html: missing Nginx location example');
assert.match(nginx, /^\s*client_max_body_size 8m;$/m);
for (const command of ['cito hub --port', 'docker compose -f deploy/hub/docker-compose.yml up',
  'sudo systemctl enable --now cito-hub', 'reverse_proxy 127.0.0.1:4291', 'PRAGMA integrity_check;']) {
  assert.ok(hostingExamples.some(example => example.includes(command)), `hosting.html: missing copyable example for ${command}`);
}
const installCommand = 'brew install --cask tefx/tap/cito';
const homepageCopy = [...homepage.matchAll(/<button\b([^>]*)>([\s\S]*?)<\/button>/g)]
  .filter(([, attrs]) => Object.hasOwn(attributes(attrs), 'data-copy-command'));
assert.ok(homepageCopy.length > 0, 'index.html: missing install copy control');
for (const [, attrs, label] of homepageCopy) {
  const command = decodeHtml(attributes(attrs)['data-copy-command']);
  assert.equal(command, installCommand);
  assert.match(label, /\bdata-copy-badge\b/);
  const control = fixture(async text => assert.equal(text, installCommand), command);
  await control.click();
  assert.equal(control.badge.textContent, 'Copied ✓');
}
const exact = '<tag key="value"> & text\n  indented\n';
let finishCode;
const codeWrites = [];
const code = fixture(text => { codeWrites.push(text); return new Promise(resolve => { finishCode = resolve; }); }, null, exact);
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
const codeRetry = fixture(async () => { throw Error('Permission denied'); }, null, exact);
await codeRetry.click();
assert.equal(codeRetry.badge.textContent, 'Copy failed');
assert.equal(codeRetry.button.disabled, false);
codeRetry.advance(2000);
assert.equal(codeRetry.badge.textContent, 'Copy');

const diagram = readFileSync(new URL('assets/art/architecture-topology.svg', site), 'utf8');
const diagramLabels = attributes(diagram.match(/<svg\b([^>]*)>/)[1])['aria-labelledby']?.split(/\s+/);
for (const tag of ['title', 'desc']) {
  const label = diagram.match(new RegExp(`<${tag}\\b([^>]*)>([^<]+)</${tag}>`));
  assert.ok(label?.[2].trim(), `Topology: missing ${tag}`);
  const id = attributes(label[1]).id;
  assert.ok(id && diagramLabels?.includes(id), `Topology: ${tag} is not referenced by aria-labelledby`);
}
// Find the bounds of the elements bound by the runtime, independent of layout classes.
function elementsWith(html, attribute) {
  const starts = [...html.matchAll(new RegExp(`<([a-z][\\w-]*)\\b([^>]*\\s${attribute}(?=[\\s=>])[^>]*)>`, 'g'))];
  return starts.map(([start, tag, attrs], i) => {
    let depth = 1;
    const content = html.slice(starts[i].index + start.length);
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
    getAttribute: name => attrs[name],
    setAttribute: (name, value) => { attrs[name] = value; },
    removeAttribute: name => { delete attrs[name]; },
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
  const logical = image.getAttribute('style');
  if (logical?.includes('--logical-w') || logical?.includes('--logical-h')) {
    assert.match(logical, new RegExp(`--logical-w:\\s*${width / 2}\\s*(?:;|$)`));
    assert.match(logical, new RegExp(`--logical-h:\\s*${height / 2}\\s*(?:;|$)`));
  }
}
const screenshotTags = html => [...html.matchAll(/<img\b([^>]*src="[^"]*\/screenshots\/[^"]+"[^>]*)>/g)];
const groups = elementsWith(homepage, 'data-surface-preview');
assert.ok(groups.length > 0, 'index.html: missing interactive workflow previews');
const previews = groups.map(([, html]) => {
  const tabs = elementsWith(html, 'data-preview-tab').map(([attrs]) => element(attrs));
  const panels = elementsWith(html, 'data-preview-panel').map(([attrs, content]) => {
    assert.ok(content.trim(), 'index.html: empty preview panel');
    return element(attrs);
  });
  assert.ok(tabs.length > 0, 'index.html: missing preview tabs');
  assert.equal(tabs.length, panels.length);
  assert.equal(new Set(panels.map(panel => panel.getAttribute('data-preview-panel'))).size, panels.length);
  for (const [i, tab] of tabs.entries()) {
    assert.equal(tab.getAttribute('aria-controls'), panels[i].getAttribute('id'));
    assert.equal(panels[i].getAttribute('aria-labelledby'), tab.getAttribute('id'));
    assert.equal(tab.getAttribute('data-preview-tab'), panels[i].getAttribute('data-preview-panel'));
    assert.equal(tab.getAttribute('aria-selected'), String(i === 0));
    assert.equal(panels[i].hidden, i !== 0);
  }
  return {tabs, panels, querySelectorAll: selector => selector === '[data-preview-tab]' ? tabs : panels};
});
assert.ok(screenshotTags(homepage).length > 0, 'index.html: missing workflow screenshots');
for (const [, attrs] of screenshotTags(homepage)) proportionalImage(attrs, 'index.html');
runInNewContext(source, {
  document: {
    querySelectorAll: selector => ({
      '[data-surface-preview]': previews
    }[selector] || []),
    querySelector: () => null
  }, navigator: {}
});
function active(preview, index) {
  for (const [i, tab] of preview.tabs.entries()) {
    assert.equal(tab.getAttribute('aria-selected'), String(i === index));
    assert.equal(tab.tabIndex, i === index ? 0 : -1);
    assert.equal(preview.panels[i].hidden, i !== index);
  }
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
