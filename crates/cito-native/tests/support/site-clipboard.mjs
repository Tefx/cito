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
function fixture(writeText, {block = installCommand, sibling} = {}) {
  let now = 0, nextTimer = 0;
  const timers = new Map();
  const controls = (sibling === undefined ? [block] : [block, sibling]).map(textContent => {
    const badge = {textContent: 'Copy'};
    const mounted = [];
    let click;
    const button = {
      attributes: {},
      hidden: true,
      setAttribute(name, value) { this.attributes[name] = value; },
      removeAttribute(name) { delete this.attributes[name]; },
      querySelector: selector => selector === '[data-copy-badge]' ? badge : null,
      closest: selector => {
        assert.equal(selector, '.code-block');
        return {append: element => mounted.push(element), querySelector: selector => {
          assert.equal(selector, 'pre code');
          return {textContent};
        }};
      },
      addEventListener: (_event, handler) => { click = handler; }
    };
    return {badge, mounted, button, click: () => click()};
  });
  runInNewContext(source, {
    document: {
      querySelectorAll: selector => {
        assert.equal(selector, '[data-copy-code]');
        return controls.map(({button}) => button);
      },
      createElement: tag => ({tag, textContent: '', attributes: {}, setAttribute(name, value) { this.attributes[name] = value; }}),
    },
    navigator: {clipboard: writeText ? {writeText} : undefined},
    setTimeout: (callback, delay) => { timers.set(++nextTimer, {at: now + delay, callback}); return nextTimer; },
    clearTimeout: timer => timers.delete(timer)
  });
  for (const control of controls) {
    assert.equal(control.button.hidden, false, 'Reveal only enhanced copy controls');
    assert.equal(control.mounted.length, 1, 'Mount the live region before the first action');
    [control.status] = control.mounted;
  }
  return {...controls[0], sibling: controls[1], advance(ms) {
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
  const f = fixture(command => { writes.push(command); return new Promise(r => { resolve = r; }); }, {sibling: 'cito status'});
  assert.equal(f.status.textContent, '');
  assert.deepEqual(f.status.attributes, {'aria-live': 'polite', 'aria-atomic': 'true'});
  const pending = f.click();
  assert.equal(f.badge.textContent, 'Copy');
  assert.equal(f.button.attributes['aria-disabled'], 'true');
  await f.click();
  assert.equal(f.sibling.button.attributes['aria-disabled'], 'true');
  await f.sibling.click();
  assert.deepEqual(writes, [installCommand]);
  resolve();
  await pending;
  assert.equal(f.badge.textContent, 'Copied ✓');
  assert.equal(f.button.attributes['aria-disabled'], undefined);
  assert.equal(f.sibling.button.attributes['aria-disabled'], undefined);
  f.advance(1999);
  assert.equal(f.badge.textContent, 'Copied ✓');
  f.advance(1);
  assert.equal(f.badge.textContent, 'Copy');
  let attempt = 0;
  const retry = fixture(async () => { if (++attempt === 1) throw Error('Permission denied'); });
  await retry.click();
  assert.equal(retry.badge.textContent, 'Copy failed');
  assert.equal(retry.status.textContent, 'Select the text and copy it manually.');
  assert.equal(retry.button.attributes['aria-disabled'], undefined);
  await retry.click();
  assert.equal(retry.badge.textContent, 'Copied ✓');
  assert.equal(retry.status.textContent, 'Copied to clipboard.');
  assert.deepEqual(retry.mounted, [retry.status]);
  const missing = fixture();
  await missing.click();
  assert.equal(missing.badge.textContent, 'Copy failed');
  assert.equal(missing.button.attributes['aria-disabled'], undefined);
  missing.advance(2000);
  assert.equal(missing.badge.textContent, 'Copy');
  assert.equal(missing.status.textContent, 'Select the text and copy it manually.');
  assert.deepEqual(missing.mounted, [missing.status]);
});

const pages = readdirSync(site, {recursive: true}).filter(name => name.endsWith('.html')).sort();
const documents = new Map(pages.map(page => [page, readFileSync(new URL(page, site), 'utf8')]));
const homepage = documents.get('index.html');
const architecture = documents.get('docs/architecture.html');
const hosting = documents.get('docs/hosting.html');
const deployment = readFileSync(new URL('../deploy/hub/README.md', site), 'utf8');
const readme = readFileSync(new URL('../README.md', site), 'utf8');

assert.doesNotMatch(deployment, /^\|.*`CITO_|^#{2,} .*Environment Variable/im, 'Quickstart must not duplicate the environment reference');
assert.match(hosting, /Linux, use kernel 5\.3 or newer with <code>pidfd_open<\/code>/);
assert.match(hosting, /<code>libsqlite3-dev<\/code> and <code>pkg-config<\/code> for source builds and <code>libsqlite3-0<\/code> on the runtime host/);

const attributes = (markup, html = false) => Object.fromEntries(
  [...markup.matchAll(/([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g)].map(([, name, double, single, unquoted]) => {
    const value = double ?? single ?? unquoted ?? '';
    return html ? [name.toLowerCase(), decodeHtml(value)] : [name, value];
  }));
const publishedSite = new URL('https://cito.tefx.one/');
const sitePath = target => decodeURIComponent(target.pathname.slice(publishedSite.pathname.length)).replace(/(^|\/)$/, '$1index.html');
const isPublished = target => target.origin === publishedSite.origin && target.pathname.startsWith(publishedSite.pathname);
const siteRoot = realpathSync(site) + sep;
function assertSiteFile(target, label) {
  const file = new URL(sitePath(target), site);
  assert.ok(existsSync(file), `${label}: broken reference`);
  assert.ok(realpathSync(file).startsWith(siteRoot), `${label}: reference escapes the site directory`);
}
const guidePage = 'docs/guide.html';
const downloadOption = 'option-2-download-cito-app-for-macos';
function scanPage(html) {
  const tags = /<!--[\s\S]*?(?:-->|$)|<(\/?)([a-z][\w:-]*)(?=[\s/>])(?:[^>"']|"[^"]*"|'[^']*')*>/gi;
  const ids = [], links = [], meta = [], controls = [], sources = [], headings = [], open = [];
  let start = 0, depth = 0, tag;
  while ((tag = tags.exec(html))) {
    if (!depth && tag.index > start) {
      for (const parent of open) {
        if (parent.text !== undefined) parent.text += decodeHtml(html.slice(start, tag.index));
      }
    }
    const [token, closing, spelling] = tag;
    const name = spelling?.toLowerCase();
    start = tags.lastIndex;
    if (!name) continue; // Comment.
    const rawText = !closing && /^(script|style|noscript|textarea|title)$/.test(name);
    if (rawText) {
      // Even inside a template, only the matching end tag ends raw text.
      const end = new RegExp(`</${name}\\s*>`, 'gi');
      end.lastIndex = start;
      start = tags.lastIndex = end.exec(html) ? end.lastIndex : html.length;
    }
    if (name === 'template') {
      depth = closing ? Math.max(0, depth - 1) : depth + 1;
      continue;
    }
    if (depth) continue;
    if (closing) {
      const i = open.findLastIndex(parent => parent.name === name);
      if (i < 0) continue;
      const {attrs} = open[i];
      open.length = i;
      // The guide uses a heading-defined subsection, not a wrapping <section>.
      if (/^h[23]$/.test(name) && attrs.id === downloadOption && open.length) open.at(-1).optionHeading = name;
      continue;
    }
    const attrs = attributes(token.slice(1 + spelling.length, -1), true);
    const element = {name, attrs};
    if (attrs.src !== undefined || (name === 'source' && attrs.srcset !== undefined)) sources.push(element);
    if (attrs.id !== undefined) ids.push(attrs.id);
    if (rawText) continue;
    if (/^h[1-6]$/.test(name)) {
      headings.push(Number(name[1]));
      for (const parent of open) if (parent.optionHeading && name <= parent.optionHeading) delete parent.optionHeading;
    }
    if ((name === 'header' || name === 'footer') && (attrs.class ?? '').split(/\s+/).includes(`site-${name}`)) element.slot = name;
    if (name === 'section' && attrs['aria-labelledby'] === 'hero-heading') element.slot = 'hero';
    if (name === 'section' && attrs.id === downloadOption) element.slot = 'installation';
    if (name === 'a' || name === 'button') {
      element.text = '';
      controls.push(element);
    }
    if (name === 'a') {
      element.slots = open.map(parent => parent.slot).filter(Boolean);
      if (open.some(parent => parent.optionHeading)) element.slots.push('installation');
    }
    if (name === 'a' || name === 'link') links.push(element);
    if (name === 'meta') meta.push(attrs);
    if (!/^(area|base|br|col|embed|hr|img|input|link|meta|param|source|track|wbr)$/.test(name)) open.push(element);
  }
  return {ids, links, meta, controls, sources, headings};
}
const scanPages = documents => new Map(Array.from(documents, ([page, html]) => [page, scanPage(html)]));
const publishedPages = scanPages(documents);
function uniqueAnchorIds(page, ids) {
  const unique = new Set(ids);
  assert.equal(unique.size, ids.length, `${page}: duplicate IDs`);
  return unique;
}
const anchorIds = new Map(Array.from(publishedPages, ([page, {ids}]) => [page, uniqueAnchorIds(page, ids)]));
const downloadCounts = new Map([
  ['index.html', 3], [guidePage, 3], ['docs/hosting.html', 2],
  ['docs/plugins.html', 2], ['docs/architecture.html', 2],
]);
const downloadPrefix = 'https://github.com/Tefx/cito/releases/latest/download/';
const zipAsset = 'Cito-macos-arm64.zip';
const dmgAsset = 'Cito-macos-arm64.dmg';
const dmgCTA = 'Download Cito for macOS';
const isLatestDownload = href => href.includes('/releases/latest/download/');

// Validate the supplied repository text without reading files or changing the input.
export function validateDownloadCutover(documents, readme) {
  for (const page of downloadCounts.keys()) assert.ok(documents.has(page), `Missing required page: ${page}`);
  const pages = scanPages(documents);
  const versionOf = (page, {meta}) => {
    const versions = meta.filter(({name}) => name === 'application-version');
    assert.equal(versions.length, 1, `${page}: expected one application-version`);
    return versions[0].content;
  };
  const version = versionOf('index.html', pages.get('index.html'));
  const parts = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(version);
  assert.ok(parts, 'index.html: application-version must be MAJOR.MINOR.PATCH');
  const download = downloadPrefix + dmgAsset;

  for (const [page, parsed] of pages) {
    assert.equal(versionOf(page, parsed), version, `${page}: application-version differs from index.html`);
    const links = parsed.links.filter(({name, attrs}) => name === 'a' && isLatestDownload(attrs.href ?? ''));
    assert.equal(links.length, downloadCounts.get(page) ?? 0, `${page}: latest release download anchor count`);
    for (const {attrs, text} of links) assert.equal(attrs.href, download, `${page}: ${text} must link to ${download}`);
    const raw = documents.get(page);
    assert.ok(!decodeHtml(raw).includes(zipAsset), `${page}: leftover ${zipAsset} reference`);
    if (!downloadCounts.has(page)) continue;
    const assertSlot = (slot, expected) => {
      const matches = links.filter(({slots}) => slots.includes(slot));
      assert.equal(matches.length, 1, `${page} ${slot}: expected one latest release download anchor`);
      if (expected !== undefined) assert.equal(matches[0].text.trim().replace(/\s+/g, ' '), expected, `${page} ${slot}: expected ${expected}`);
    };
    assertSlot('header', 'Download');
    assertSlot('footer', dmgCTA);
    if (page === 'index.html') assertSlot('hero', dmgCTA);
    if (page === guidePage) {
      for (const id of ['installation', downloadOption]) assert.ok(parsed.ids.includes(id), `${page}: missing #${id}`);
      assertSlot('installation');
    }
    for (const {slots} of links) assert.equal(slots.length, 1, `${page}: each download anchor must occupy exactly one slot`);
  }
  const readmeLinks = markdownLinks(readme).map(decodeHtml).filter(isLatestDownload);
  assert.ok(readmeLinks.length, 'README.md: missing latest release download link');
  for (const href of readmeLinks) assert.equal(href, download, `README.md: must link to ${download}`);
  assert.ok(!decodeHtml(readme).includes(zipAsset), `README.md: leftover ${zipAsset} reference`);
}

test('published downloads use the DMG across all site pages and README', () => {
  validateDownloadCutover(documents, readme);
});

function downloadFixture(version = '1.2.3') {
  return {
    pages: new Map([...documents].map(([page, html]) => [page, html
      .replace(/(name="application-version" content=")[^"]+/, (_, prefix) => prefix + version)])),
    readme,
  };
}

test('download validation requires stable SemVer', () => {
  const stable = downloadFixture();
  validateDownloadCutover(stable.pages, stable.readme);
  const invalid = downloadFixture('1.02.3');
  assert.throws(() => validateDownloadCutover(invalid.pages, invalid.readme), /MAJOR\.MINOR\.PATCH/);
});

test('download validation rejects stale links, incorrect CTA text, and lost fragments', () => {
  const cases = [
    ['docs/plugins.html', dmgAsset, zipAsset, /plugins\.html: Download must link/],
    [guidePage, `class="text-link" href="${downloadPrefix + dmgAsset}`, `class="text-link" href="${downloadPrefix + zipAsset}`, /guide\.html: .*must link/],
    ['README.md', dmgAsset, zipAsset, /README\.md: must link/],
    ['README.md', downloadPrefix + dmgAsset, `${downloadPrefix + dmgAsset}) and [old](https://github.com/Tefx/cito/releases/download/v1.2.2/${zipAsset}`, /README\.md: leftover/],
    ['index.html', `>${dmgCTA}</a>`, '>Get the installer</a>', /index\.html hero: expected/],
    ['docs/architecture.html', `>${dmgCTA}</a>`, '>Get the installer</a>', /architecture\.html footer: expected/],
    ['docs/hosting.html', '>Download</a>', `>${dmgCTA}</a>`, /hosting\.html header: expected Download/],
    [guidePage, 'id="installation"', `data-example=' id="installation"'`, /guide\.html: missing #installation/],
    [guidePage, '<ol>\n        <li>Download', '<h3>Next option</h3><ol>\n        <li>Download', /guide\.html installation: expected one/],
    ['docs/plugins.html', /<header\b[^>]*>([\s\S]*?)<\/header>/, '<div data-open="<header>">$1<span data-close="</header>"></span></div>', /plugins\.html header: expected one/],
    ['docs/plugins.html', /<footer\b[^>]*>([\s\S]*?)<\/footer>/, '<div data-open="<footer>">$1<span data-close="</footer>"></span></div>', /plugins\.html footer: expected one/],
    ['docs/plugins.html', /<meta name="application-version"[^>]*>/, "<span data-example='$&'></span>", /plugins\.html: expected one application-version/],
    [guidePage, `id="${downloadOption}"`, 'id="manual-download"', /guide\.html: missing #option-2-download-cito-app-for-macos/],
    ['docs/plugins.html', downloadPrefix + dmgAsset, 'https://github.com/Tefx/cito/releases', /plugins\.html: latest release download anchor count/],
    ['docs/hosting.html', 'content="1.2.3"', 'content="1.2.4"', /hosting\.html: application-version differs/],
  ];
  for (const [page, from, to, error] of cases) {
    const fixture = downloadFixture();
    const original = page === 'README.md' ? fixture.readme : fixture.pages.get(page);
    const changed = original.replace(from, to);
    assert.notEqual(changed, original, `${page}: negative control must change the fixture`);
    if (page === 'README.md') fixture.readme = changed;
    else fixture.pages.set(page, changed);
    assert.throws(() => validateDownloadCutover(fixture.pages, fixture.readme), error);
  }
});

test('guide download slots cannot share an anchor', () => {
  const {pages, readme} = downloadFixture();
  const html = pages.get(guidePage);
  const link = `<a href="${downloadPrefix + dmgAsset}">Download</a>`;
  for (const [attrs, error] of [['', /guide\.html header: expected one/], [' class="site-header"', /exactly one slot/]]) {
    pages.set(guidePage, html.replace(/<a\b[^>]*>Download<\/a>/, '').replace('</header>', `</header>${link}`)
      .replace(/<a class="text-link"[^>]*><code>Cito-macos-arm64\.dmg<\/code><\/a>/, `<header${attrs}>${link}</header>`));
    assert.throws(() => validateDownloadCutover(pages, readme), error);
  }
});

test('commented README download does not count', () => {
  const {pages, readme} = downloadFixture();
  const commented = readme.replace(/\[[^\]\n]+\]\([^)]*\/releases\/latest\/download\/[^)]+\)/g, '<!-- $& -->');
  assert.throws(() => validateDownloadCutover(pages, commented), /README\.md: missing latest release download link/);
});

test('inert plugins header downloads do not count', () => {
  const fixture = downloadFixture();
  const page = 'docs/plugins.html';
  const html = fixture.pages.get(page);
  const headerLink = /<a\b[^>]*>Download<\/a>/;
  for (const inert of ["<span data-example='$&'></span>", '<span data-example="$&"></span>',
    '<!--$&-->', '<template>$&</template>', '<template><template></template>$&</template>',
    ...['script', 'style', 'noscript', 'textarea', 'title'].map(tag => `<${tag}>$&</${tag}>`),
    '<template><!--</template>--><script>"</template>"</script>$&</template>']) {
    const changed = html.replace(headerLink, inert);
    assert.notEqual(changed, html);
    fixture.pages.set(page, changed);
    assert.throws(() => validateDownloadCutover(fixture.pages, fixture.readme), /plugins\.html: latest release download anchor count/);
  }
});

test('quoted and inert markup does not change active links, labels, or nested hero membership', () => {
  const page = scanPage(`<section aria-labelledby="hero-heading"><section></section>
    <a data-example='<link href="fake">' href="real"><span title="a > b">Down</span><!-- ignored -->
      <template>ignored</template><script>ignored</script>load</a></section>
    <link href="next"><a href="outside">After</a>`);
  assert.deepEqual(page.links.map(({name, attrs, slots}) => [name, attrs.href, slots]), [
    ['a', 'real', ['hero']], ['link', 'next', undefined], ['a', 'outside', []],
  ]);
  assert.equal(page.links[0].text.trim().replace(/\s+/g, ' '), 'Down load');
});

test('all published pages carry the canonical URL, social metadata, and static release footer', () => {
  const card = new URL('assets/og-card.png', publishedSite).href;
  const manifest = readFileSync(new URL('crates/cito-native/Cargo.toml', root), 'utf8');
  const releaseVersion = manifest.match(/^version\s*=\s*"(\d+\.\d+\.\d+)"/m)?.[1];
  assert.ok(releaseVersion, 'Missing native release version');
  for (const [page, html] of documents) {
    const {meta, links} = publishedPages.get(page);
    const metadata = new Map(meta.map(({name, property, content}) => [property ?? name, content]));
    const canonical = new URL(page === 'index.html' ? './' : page, publishedSite).href;
    assert.ok(links.some(({name, attrs}) => name === 'link' && attrs.rel === 'canonical' && attrs.href === canonical), page);
    assert.equal(metadata.get('og:url'), canonical, page);
    assert.equal(metadata.get('og:type'), page === 'index.html' ? 'website' : 'article', page);
    assert.equal(metadata.get('og:image'), card, page);
    assert.equal(metadata.get('og:image:width'), '1200', page);
    assert.equal(metadata.get('og:image:height'), '630', page);
    assert.ok(metadata.get('og:image:alt')?.trim(), page);
    assert.equal(metadata.get('twitter:image:alt'), metadata.get('og:image:alt'), page);
    assert.equal(metadata.get('twitter:card'), 'summary_large_image', page);
    for (const key of ['title', 'description', 'image']) {
      assert.ok(metadata.get(`og:${key}`), `${page}: missing og:${key}`);
      assert.equal(metadata.get(`twitter:${key}`), metadata.get(`og:${key}`), page);
    }
    const version = metadata.get('application-version');
    assert.equal(version, releaseVersion, page);
    assert.ok(readme.includes(`# -> cito v${releaseVersion}`), page);
    assert.match(html, new RegExp(`<footer\\b[^>]*>\\s*<strong>Cito v${version.replaceAll('.', '\\.')}</strong>`), page);
    assert.doesNotMatch(html, /<[a-z][^>]*\sstyle\s*=/i, page);
  }
  assertSiteFile(new URL(card), `Social card ${card}`);
  const png = readFileSync(new URL('assets/og-card.png', site));
  assert.equal(png.subarray(0, 8).toString('hex'), '89504e470d0a1a0a');
  assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20), png[25]], [1200, 630, 6]);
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
  'docker run -d --name cito-hub --restart unless-stopped \\',
  '  -p 127.0.0.1:4291:4291 --env-file hub.env \\',
  '  --mount type=volume,source=cito-hub-data,target=/data \\',
  '  ghcr.io/tefx/cito-hub:latest',
  'docker exec cito-hub cito hub healthcheck',
  'cito hub push list --data-dir /data',
  "cito hub push add --data-dir /data --auth token --principal '<principal-id>' \\",
  "  --session '<session-id>' --url 'https://receiver.example.com/events'",
  "cito hub push remove --data-dir /data --id '<subscription-id>'"
]);
for (const [page, {links, sources}] of publishedPages) {
  for (const {attrs: {src}} of sources) {
    if (src === undefined) continue;
    const target = new URL(src, new URL(page, publishedSite));
    if (isPublished(target)) assertSiteFile(target, `${page}: src ${src}`);
    else assert.match(src, /^(?:https?:|data:|\/\/)/i, `${page}: src escapes site root: ${src}`);
  }
  for (const {name, attrs: {srcset}} of sources) {
    if (name !== 'source' || srcset === undefined) continue;
    // Published source sets use site-local URLs, optionally with a size descriptor.
    for (const candidate of srcset.split(',')) {
      const src = candidate.trim().split(/\s+/)[0];
      const target = new URL(src, new URL(page, publishedSite));
      assert.ok(src && isPublished(target), `${page}: invalid source srcset URL: ${src}`);
      assertSiteFile(target, `${page}: srcset ${src}`);
    }
  }
  for (const {name, attrs} of links) {
    assert.ok(attrs.href, `${page}: ${name} missing href`);
    const {href} = attrs;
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
    if (name === 'a' && href.startsWith('https://github.com/Tefx/cito')) {
      assert.equal(attrs.target, '_blank', page);
      assert.ok(attrs.rel?.split(/\s+/).includes('noopener') && attrs.rel?.split(/\s+/).includes('noreferrer'), page);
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
  for (const [page, {controls}] of publishedPages) {
    for (const {text: label} of controls) {
      const text = label.replace(/^[ \t\r\n]+|[ \t\r\n]+$/g, '');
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
  const blocks = codeBlocks(html);
  examplesByPage.set(page, blocks.map(([, , , code]) => decodeHtml(code)));
  test(`${page}: every code example copies its visible text`, async () => {
    assert.equal(blocks.length, pres.length, `${page}: every pre needs a copy control`);
    assert.ok(blocks.length > 0, `${page}: no code examples`);
    for (const [, attrs, label, code] of blocks) {
      assert.match(attrs, /\bdata-copy-code\b/);
      assert.match(attrs, /type="button"/);
      assert.ok('hidden' in attributes(attrs), `${page}: hide inactive copy control without scripts`);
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
for (const command of ['cito hub --port', 'docker run -d --name cito-hub',
  'sudo systemctl enable --now cito-hub', 'reverse_proxy 127.0.0.1:4291', 'PRAGMA integrity_check;']) {
  assert.ok(hostingExamples.some(example => example.includes(command)), `hosting.html: missing copyable example for ${command}`);
}
test('hosting examples agree on OIDC callback and guard the SQLite backup source', () => {
  const oidc = hostingExamples.join('\n').match(/(?:^|\n).*\bcito hub .* --auth oidc [^\n]+/)?.[0];
  assert.ok(oidc, 'Missing standalone OIDC command');
  const subjectList = sectionFrom(hosting, 'oidc').match(/<code>CITO_OIDC_ADMIN_USERS=([^<]+)<\/code>/)?.[1];
  const subjects = subjectList?.split(',') ?? [];
  assert.equal(new Set(subjects).size, 2, 'Example must demonstrate two distinct subjects');
  for (const subject of subjects) assert.match(subject, /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/);
  assert.ok(subjects.includes(oidc.match(/CITO_OIDC_ADMIN_USERS=(\S+)/)?.[1]), 'Standalone example uses a documented subject');
  assert.match(sectionFrom(hosting, 'oidc'), /matches the verified OIDC <code>sub<\/code> claim exactly/);
  assert.match(sectionFrom(hosting, 'oidc'), /Restart the Hub service/);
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
  const image = hostingExamples.find(example => example.startsWith('docker run '));
  assert.ok(image && deployment.includes(image), 'Hosting and quickstart use the same run command');
  for (const mode of ['token', 'oidc']) {
    const env = hostingExamples.find(example => example.startsWith('CITO_HUB_NAME=') && example.includes(`CITO_AUTH_MODE=${mode}\n`));
    assert.ok(env && deployment.includes(env), `Hosting and quickstart use the same ${mode} environment`);
    assert.match(env, /^CITO_HUB_PUBLIC_URL=https:\/\/hub\.example\.com$/m);
    if (mode === 'oidc') assert.ok(env.includes(`CITO_OIDC_REDIRECT_PORT=${port}\n`));
  }
  const backup = hostingExamples.find(example => example.includes('.backup '));
  assert.match(backup ?? '', /^test -s (\S+) &&\n\s+sqlite3 'file:\1\?mode=rw' .*\.backup /);
});

test('destructive CLI examples each have their own copy control', () => {
  const examples = [...hostingExamples, ...examplesByPage.get('docs/architecture.html')];
  for (const command of ['cito hub push remove', 'cito setup --disconnect-all', 'cito setup --uninstall']) {
    const matches = examples.filter(example => example.includes(command));
    assert.ok(matches.length, command);
    for (const example of matches) {
      assert.equal(example.split('\n').filter(line => line.startsWith('cito ')).length, 1, example);
      assert.ok(example.startsWith(command), example);
    }
  }
});

test('shared bot instructions distinguish roles, testing, and manifest-driven bootstrap', () => {
  const telegram = manifests.find(manifest => manifest.id === 'telegram');
  assert.ok(telegram?.supportsOutboundOnly && telegram.inboundModeEnv);
  const design = readFileSync(new URL('../docs/DESIGN.md', site), 'utf8');
  for (const doc of [sectionFrom(documents.get(guidePage), 'telegram-pairing'), sectionFrom(hosting, 'telegram'), deployment, design]) {
    const prose = decodeHtml(doc);
    assert.ok(prose.includes('Replies & Alerts (Primary)'));
    assert.ok(prose.includes('Alerts Only (Shared Bot)'));
    assert.ok(prose.includes('Send Test'));
    assert.ok(prose.includes(`${telegram.inboundModeEnv}=outbound_only`));
  }
});

test('homepage offers the canonical Homebrew command as selectable code', () => {
  assert.deepEqual(examplesByPage.get('index.html'), [installCommand]);
  assert.doesNotMatch(homepage, /\bdata-copy-command\b/, 'Install text comes from the visible code');
});
test('code clipboard preserves whitespace and settles pending copies and badge timers', async () => {
  const exact = '<tag key="value"> & text\n  indented\n';
  let finishCode;
  const codeWrites = [];
  const code = fixture(text => { codeWrites.push(text); return new Promise(resolve => { finishCode = resolve; }); }, {block: exact});
  const copy = code.click();
  await code.click();
  assert.deepEqual(codeWrites, [exact]);
  assert.equal(code.button.attributes['aria-disabled'], 'true');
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
  assert.equal(codeRetry.button.attributes['aria-disabled'], undefined);
  codeRetry.advance(2000);
  assert.equal(codeRetry.badge.textContent, 'Copy');
  assert.equal(codeRetry.status.textContent, 'Select the text and copy it manually.');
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

test('Pi-first workflow keeps all three routes, keyboard destinations, and a real onboarding link', () => {
  assert.match(homepage, /<section\b[^>]*\bdata-workflow\s+aria-labelledby="hero-heading"/);
  assert.match(homepage, /<p class="hero-lead">Built first for Pi on macOS and Linux\b/);
  const nav = homepage.match(/<nav class="signal-nav" aria-label="Workflow steps">([\s\S]+?)<\/nav>/)?.[1];
  assert.ok(nav);
  assert.deepEqual(scanPage(nav).links.map(({attrs, text}) => [attrs.id, attrs.href, text.trim()]), [
    ['signal-send', '#stage-send', '01 Hand off between AIs'],
    ['signal-arrive', '#stage-arrive', '02 Ask you on Mac or Telegram'],
    ['signal-reply', '#stage-reply', '03 Your reply wakes the exact session'],
  ]);
  const panels = [...homepage.matchAll(/<section class="signal-panel" data-workflow-step="(\w+)" id="stage-\1" tabindex="-1">([\s\S]*?)<\/section>/g)];
  assert.deepEqual(panels.map(([, stage, body]) => [stage, body.match(/<code class="trace-route">([^<]+)<\/code>/)?.[1]]), [
    ['send', 'work:alice/mcp#a4bf → work:alice/pi#4219'],
    ['arrive', 'work:alice/pi#4219 → work:@alice'],
    ['reply', 'work:@alice → work:alice/pi#4219'],
  ]);
  const selection = panels[0][2].replace(/<[^>]*>/g, '');
  assert.match(selection, /personal[^.]*unavailable/i);
  assert.match(selection, /reachable[^.]*work/i);
  const caption = homepage.match(/<div class="walkthrough-caption" id="walkthrough-caption">([\s\S]+?)<\/section>/)?.[1];
  assert.ok(caption);
  assert.deepEqual(scanPage(caption).links.map(({attrs}) => attrs.href), [
    '#stage-arrive', '#stage-reply', '#stage-send', './docs/guide.html#first-signal',
  ]);
  assert.match(caption, /No messages are sent\./);
  assert.doesNotMatch(css, /(?:html|body)\s*\{[^}]*overflow(?:-x)?:\s*(?:hidden|clip)/, 'Do not hide page overflow');
});

test('each page has one H1 and an ordered heading hierarchy', () => {
  for (const [page, {headings}] of publishedPages) {
    assert.equal(headings[0], 1, page);
    assert.equal(headings.filter(level => level === 1).length, 1, page);
    for (const [index, level] of headings.entries()) {
      if (index) assert.ok(level <= headings[index - 1] + 1, `${page}: skipped level before heading ${index + 1}`);
    }
  }
});

test('docs expose complete page outlines at all widths and honor legacy fragments', () => {
  assert.match(css, /\.toc-compact\b[^{}]*\{[^}]*position:\s*sticky/);
  assert.match(css, /\.toc-compact :focus-visible\s*\{[^}]*outline-offset:\s*-3px/, 'Keep the outline inside the scrolling TOC');
  for (const [page, html] of documents) {
    if (!page.startsWith('docs/')) continue;
    const headingIds = [...html.matchAll(/<h[23] id="([^"]+)">/g)].map(([, id]) => id);
    const compact = html.match(/<details class="toc-compact">\s*<summary>On this page<\/summary>([\s\S]+?)<\/details>/)?.[1];
    assert.ok(compact, `${page}: missing page outline`);
    assert.deepEqual([...compact.matchAll(/href="#([^"]+)"/g)].map(([, id]) => id), headingIds, page);
    for (const id of headingIds) assert.ok(html.includes(`class="heading-anchor" href="#${id}"`), `${page}#${id}`);
    for (const direction of ['prev', 'next']) assert.ok(html.includes(`rel="${direction}"`), page);
  }
});

function assertBaselineAnchors(page, actual, required) {
  for (const id of required) assert.ok(actual.has(id), `${page}: missing anchor #${id}`);
}

test('WEB-01 permits new anchors but rejects duplicate and missing IDs', () => {
  const page = 'docs/example.html';
  const check = html => assertBaselineAnchors(page, uniqueAnchorIds(page, scanPage(html).ids), ['existing']);
  const existing = '<h2 id="existing">Existing section</h2>';
  const extra = '<h2 id="extra">New section</h2>';
  assert.doesNotThrow(() => check(existing + extra));
  assert.throws(() => check(existing + existing), /duplicate IDs/);
  assert.throws(() => check(existing + extra + extra), /duplicate IDs/);
  assert.throws(() => check(extra), /missing anchor #existing/);
});

test('published screenshots expose alternative text and reserve their natural aspect ratio', () => {
  const captures = readdirSync(new URL('assets/screenshots/', site)).filter(name => name.endsWith('.png')).sort();
  const guideCaptures = publishedPages.get(guidePage).sources
    .filter(({name, attrs}) => name === 'img' && attrs.src?.includes('/screenshots/'))
    .map(({attrs}) => attrs.src.split('/').at(-1));
  assert.deepEqual(guideCaptures.sort(), captures, 'Guide should show each native capture once');
  let directory;
  for (const [page, html] of [...documents, ['../README.md', readme]]) {
    for (const [, markup] of html.matchAll(/<img\b([^>]*src="[^" ]*\/screenshots\/[^" ]+"[^>]*)>/g)) {
      const {src, alt, width, height} = attributes(markup);
      assert.ok(alt?.trim(), `${page}: missing alternative text for ${src}`);
      const png = readFileSync(new URL(src, new URL(page, site)));
      assert.ok(Number(width) > 0 && Number(height) > 0, `${src}: missing intrinsic size`);
      assert.equal(Number(width) * png.readUInt32BE(20), Number(height) * png.readUInt32BE(16), `${src}: aspect ratio`);
      if (src.endsWith('/directory-dark.png')) {
        const caption = html.slice(html.indexOf(markup) + markup.length)
          .match(/^>\s*(?:<\/div>\s*)?(?:<figcaption[^>]*>\s*([^<]+)<\/figcaption>|\*([^*]+)\*)/)?.slice(1).find(Boolean)?.trim();
        assert.ok(caption, `${page}: missing Directory caption`);
        directory ??= {alt, caption};
        assert.deepEqual({alt, caption}, directory, page);
      }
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
  const section = html.match(new RegExp(`<h([23])\\b[^>]*\\bid="${id}"[^>]*>[\\s\\S]*?</h\\1>([\\s\\S]*?)(?=<h2\\b|<h\\1\\b|</main>)`));
  assert.ok(section, `Missing reference section #${id}`);
  return section[2];
}

test('homepage links its remote connector guides and shows both Directory shortcuts', () => {
  const overview = new Map([...homepage.matchAll(/<section\b[^>]*aria-labelledby="([^"]+)"[^>]*>([\s\S]*?)<\/section>/g)]
    .map(([, id, body]) => [id, body]));
  for (const [id, href] of [['topology-heading', './docs/hosting.html#remote-mcp'], ['harnesses-heading', './docs/guide.html#cloud-chat']]) {
    assert.ok(scanPage(overview.get(id)).links.some(link => link.attrs.href === href), `#${id}: missing ${href}`);
  }
  const differentiators = homepage.match(/<section\b[^>]*id="why-cito"[^>]*>([\s\S]*?)<\/section>/)?.[1];
  assert.ok(differentiators, 'Missing homepage differentiators');
  assert.match(differentiators, /<li><strong>Find the right session<\/strong>[^<]*<kbd>⌃⌥K<\/kbd>[^<]*<kbd>⌘K<\/kbd>/);
});

test('guide links from local setup to UI-first remote MCP onboarding', () => {
  const guide = documents.get(guidePage);
  for (const id of ['agent-apps', 'local-mcp']) {
    assert.ok(scanPage(sectionFrom(guide, id)).links.some(link => link.attrs.href === '#cloud-chat'), `#${id}: missing cloud setup link`);
  }
  const firstStep = sectionFrom(guide, 'cloud-chat').match(/<ol>\s*<li>([\s\S]*?)<\/li>/)?.[1];
  const sharing = sectionFrom(guide, 'sharing-across-your-own-macs-lan-tailscale');
  for (const [id, body] of [['cloud-chat', firstStep], ['sharing-across-your-own-macs-lan-tailscale', sharing]]) {
    assert.ok(body, `#${id}: missing copy instructions`);
    const [ui] = decodeHtml(body).split('<code>cito setup --print-mcp-url --hub work</code>');
    assert.notEqual(ui, decodeHtml(body), `#${id}: missing CLI alternative`);
  }
});

test('hosting documents stateless Events capability negotiation and a copyable subscribe request', () => {
  const eventPush = sectionFrom(hosting, 'event-push');
  const capabilityKey = 'io.modelcontextprotocol/clientCapabilities';
  const contract = decodeHtml(eventPush.match(/<p>[^\n]*stateless[^\n]*<\/p>/)?.[0] ?? '');
  assert.ok(contract.includes(`params._meta["${capabilityKey}"]`));
  assert.match(contract, /on each <code>events\/list<\/code>, <code>events\/subscribe<\/code>, and <code>events\/unsubscribe<\/code> request/);
  assert.match(contract, /<code>-32015<\/code> even after <code>initialize<\/code>/);
  for (const capability of ['{ "events": {} }', '{ "extensions": { "io.modelcontextprotocol/events": {} } }']) {
    assert.ok(contract.includes(capability), `Missing Events capability shape ${capability}`);
  }
  const example = codeBlocks(eventPush).map(([, , , code]) => decodeHtml(code)).find(code => code.trimStart().startsWith('{'));
  assert.ok(example, 'Missing JSON-RPC request example');
  const {jsonrpc, id, method, params} = JSON.parse(example);
  assert.equal(jsonrpc, '2.0');
  assert.ok(id !== undefined);
  assert.equal(method, 'events/subscribe');
  assert.deepEqual(params._meta[capabilityKey], {events: {}});
  assert.equal(params.name, 'cito.signal');
  assert.ok(params.arguments.session);
  assert.equal(params.delivery.mode, 'webhook');
  assert.equal(new URL(params.delivery.url).origin, 'https://events.example.com');
  assert.equal(params.delivery.secret, 'whsec_...');
});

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

// Internal launcher handoffs and test-only reads are not operator settings.
// Match exact names so new controls are not hidden.
const internalEnv = new Set([
  'CITO_PLUGIN_GROUP_OWNER', // Set by the plugin launcher and checked against process ancestry.
  'CITO_PROCESS_DISCOVERY_ROOT_PID', // Launcher/fixture ancestry boundary, not operator configuration.
  'CITO_CONFIG_LOCK_TEST_PATH',
  'CITO_SETUP_TEST_ARGS',
  'CITO_SETUP_TEST_LAUNCH_CONFIG',
  'CITO_SETUP_TEST_LOAD_CONFIG',
  'CITO_TEST_DETACH', // Read only by the standalone bundle detachment unit test.
  'CITO_UNINSTALL_TEST_WORKER'
]);

test('hosting environment tables match production environment reads', () => {
  const expected = new Set(manifests.flatMap(({channelEnv, inboundModeEnv}) => [channelEnv, inboundModeEnv])
    .filter(name => name?.startsWith('CITO_')));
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
  const hubCli = coreSource('hub/cli.rs');
  for (const [, name] of hubCli.matchAll(/^\s*"--[\w-]+"\s*=>\s*"(CITO_[A-Z0-9_]+)"/gm)) expected.add(name);
  // Follow the literal-key lookups through the standalone and push CLI helpers.
  for (const [, name] of hubCli.matchAll(/\b(?:policy|value)\(\s*"(CITO_[A-Z0-9_]+)"/g)) expected.add(name);
  for (const [, name] of coreSource('hub/event_push.rs').matchAll(/(?<![.\w])(?:env\(\s*|setting\(\s*"--[\w-]+",\s*)"(CITO_[A-Z0-9_]+)"/g)) expected.add(name);
  for (const name of internalEnv) expected.delete(name);

  // The dynamic family is documented once; explicit keys are only valid for
  // manifest-declared Hub-scoped fields (including the uppercase legacy alias).
  const family = 'CITO_PLUGIN_<ID>_<KEY>';
  const seedKeys = new Set();
  const worker = coreSource('hub/worker.rs');
  if (worker.includes('env_value(&format!("CITO_PLUGIN_{prefix}_{snake}"))')) {
    expected.add(family);
    for (const {id, kind, fields} of manifests) {
      if (kind !== 'human-channel') continue;
      for (const {key, scope} of fields ?? []) {
        if (scope !== 'hub') continue;
        const prefix = `CITO_PLUGIN_${id.replaceAll('-', '_').toUpperCase()}_`;
        seedKeys.add(prefix + key.replace(/(?!^)[A-Z]/g, letter => `_${letter}`).toUpperCase());
        if (worker.includes('env_value(&format!("CITO_PLUGIN_{prefix}_{}", key.to_uppercase()))')) {
          seedKeys.add(prefix + key.toUpperCase());
        }
      }
    }
  }

  const tables = [...sectionFrom(hosting, 'environment').matchAll(/<table\b[^>]*>([\s\S]*?)<\/table>/g)];
  assert.ok(tables.length, 'hosting.html #environment: missing tables');
  const documented = new Set();
  for (const [, table] of tables) {
    const rows = tableRows(table);
    assert.ok(rows.length, 'hosting.html #environment: empty variable table');
    for (const [name, description] of rows) {
      assert.ok(name?.startsWith('CITO_'), `hosting.html #environment: invalid variable row ${name}`);
      assert.ok(!documented.has(name), `hosting.html #environment: duplicate ${name}`);
      assert.ok(description, `hosting.html #environment: ${name} missing behavior`);
      documented.add(name);
    }
  }
  const errors = inventoryDrift('hosting.html #environment', documented.difference(seedKeys), expected);
  assert.ok(!errors.length, errors.join('\n'));
});

const flags = text => new Set(text.match(/(?<![\w-])-{1,2}[a-z][\w-]*/g));
const usage = (text, name = 'USAGE') => {
  const body = new RegExp(String.raw`\bconst ${name}:\s*&str\s*=\s*"([^"]+)";`).exec(text)?.[1];
  assert.ok(body, `Missing Rust ${name} literal`);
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
  const hubUsage = usage(coreSource('hub/cli.rs')).split(/\n(?=\S)/)[0].replace(/^Usage: /, '');
  const setupUsage = usage(cli, 'SETUP_USAGE');
  expected.set('hub', flags(hubUsage));
  expected.set('setup', flags(setupUsage));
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
  const printUrlUsage = setupUsage.match(/^  (--print-mcp-url .*?)\s{2,}/m)?.[1];
  assert.ok(printUrlUsage, 'setup.rs USAGE: missing MCP URL synopsis');
  assert.deepEqual(setupForms.filter(line => line.includes('--print-mcp-url')), [`cito setup ${printUrlUsage}`]);
  const hubSynopsis = hubUsage.split(/\n[ \t]*(?=cito hub)/).map(normalize);
  const hubReference = cliReference.filter(example => example.startsWith('cito hub '))
    .flatMap(example => example.split(/\n(?=cito hub)/)).map(normalize);
  assert.deepEqual(hubReference, hubSynopsis, 'architecture.html #cmd-hub');
  assert.match(setupUsage, /Auth mode 'none' means No Auth\./);
  assert.match(sectionFrom(architecture, 'cli-commands'), /Auth mode <code>none<\/code> means <strong>No Auth<\/strong>/);
  const documented = synopses(cliReference.join('\n'));
  // This documentation can land before the CLI setup changes. Check the new
  // synopsis in that checkout too, then use the native usage after integration.
  if (!commands.has('whoami')) {
    const nextSetupFlags = new Set(['--include-token', '--default-session-scope', '--auto-listen', '--no-auto-listen']);
    assert.deepEqual(documented.get('whoami'), new Set(['--hub', '--json']));
    assert.deepEqual(documented.get('setup').difference(expected.get('setup')), nextSetupFlags);
    documented.delete('whoami');
    documented.set('setup', documented.get('setup').difference(nextSetupFlags));
  }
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
  assert.ok(Array.isArray(tools), 'Missing MCP schemas');
  assert.equal(tools.length, 9, 'Expected exactly nine standard MCP tools');
  assert.equal(new Set(tools.map(tool => tool.name)).size, tools.length, 'Duplicate MCP tool');
  const documented = new Map();
  const reference = sectionFrom(architecture, 'mcp-tools');
  for (const [, id, name, signature, description] of reference.matchAll(/<h4 id="([^"]+)"><code>([^<]+)<\/code>.*?<\/h4>\s*<code class="reference-signature">([^<]+)<\/code>([\s\S]*?)<\/article>/g)) {
    assert.equal(id, name, 'MCP tool needs a direct fragment');
    assert.match(description, /<strong>Daemon stdio:<\/strong>[\s\S]*<strong>Hub \/mcp:<\/strong>/, `${name}: distinguish daemon and Hub semantics`);
    if (name === 'cito_find') {
      const [daemon, hosted] = description.split('<strong>Hub /mcp:</strong>');
      assert.match(daemon, /Daemon stdio:.*matched_count.*online_count/);
      assert.match(hosted, /\{ ok, listeners \}/);
      assert.doesNotMatch(hosted, /matched_count|online_count/);
    }
    if (name === 'cito_inbox') {
      assert.match(description, /ack_all: false/);
      assert.match(description, /content\[0\]\.text[\s\S]*structuredContent\.signals[\s\S]*before applying any acknowledgment/);
    }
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

test('hosted connector docs describe resource discovery and a read-only inbox check', () => {
  const hosted = sectionFrom(architecture, 'hub-mcp');
  assert.match(hosted, /<code>resources\/list<\/code> returns <code>\{"resources":\[\]\}<\/code>/);
  assert.match(hosted, /<code>resources\/read<\/code> returns <code>-32002<\/code>/);
  const cloudGuide = sectionFrom(documents.get(guidePage), 'cloud-chat');
  assert.match(cloudGuide, /<code>cito_inbox<\/code> using <code>\{"session":"cloud","ack_all":false\}<\/code>/);
  assert.match(cloudGuide, /omitting both acknowledgment options acknowledges the returned page/);
});

test('MCP caller validation distinguishes daemon and hosted authority', () => {
  const intro = sectionFrom(architecture, 'tool-reference').split('<article')[0];
  assert.match(intro, /Daemon stdio:.*_meta\.expected_harness.*human.*FORBIDDEN/);
  assert.match(intro, /Hosted \/mcp:.*principal.*session.*_meta\.expected_harness.*INVALID_INPUT/);
});

test('homepage compatibility is Pi-first and covers bundled harnesses, Remote MCP, and Telegram', () => {
  const harnesses = manifests.filter(manifest => manifest.kind === 'agent-harness').sort((a, b) => a.order - b.order);
  const matrix = homepage.match(/<table[^>]*aria-labelledby="harnesses-heading"[^>]*>([\s\S]+?)<\/table>/)?.[1];
  assert.ok(matrix, 'Missing compatibility matrix');
  const rows = tableRows(matrix);
  assert.equal(harnesses[0]?.id, 'pi', 'Native Pi integration must lead the matrix');
  assert.equal(rows.length, harnesses.length);
  const surfaces = value => value.split(/ · |, /).filter(part => part !== '—');
  for (const [i, manifest] of harnesses.entries()) {
    const [label, terminal, desktop] = rows[i];
    const tier = manifest.tier ?? 'stable';
    assert.equal(label, `${manifest.displayName}${tier === 'experimental' ? ' Experimental' : ''}`);
    assert.deepEqual([...surfaces(terminal), ...surfaces(desktop)], surfaces(manifest.surfaces));
    assert.ok(matrix.includes(`./docs/guide.html#${manifest.id}"`));
  }
  const harnessRows = matrix.match(/<tbody>([\s\S]*?)<\/tbody>/)?.[1];
  const piRow = harnessRows?.match(/<tr>([\s\S]*?)<\/tr>/)?.[1];
  assert.ok(piRow);
  const [pi] = scanPage(piRow).links;
  assert.equal(pi.attrs.href, './docs/guide.html#pi');
  assert.equal(pi.attrs['aria-label'], 'Pi (Primary)');
  assert.match(piRow, /data-label="Primary"/);
  assert.equal([...matrix.matchAll(/data-label="Primary"/g)].length, 1);
  const telegram = manifests.find(({id, kind}) => id === 'telegram' && kind === 'human-channel');
  assert.ok(telegram?.pairing.supported && telegram.supportsOutboundOnly);
  const channels = matrix.match(/<tfoot>([\s\S]*?)<\/tfoot>/)?.[1];
  assert.ok(channels, 'Missing connector and channel rows');
  const channelRows = [...channels.matchAll(/<tr>([\s\S]*?)<\/tr>/g)].map(([, row]) => row);
  assert.deepEqual(channelRows.map(row => scanPage(row).links.map(({attrs, text}) => [attrs.href, text.trim()])), [
    [['./docs/guide.html#cloud-chat', 'Remote MCP / Webhook']],
    [['./docs/guide.html#telegram-pairing', telegram.displayName]],
  ]);
  assert.match(channelRows[0], /HTTPS connector · Optional webhook for Events-capable clients/);
  assert.match(channelRows[1], /Alerts · Two-way replies when paired on a Primary Hub/);
});

// This repo uses inline Markdown links, ATX headings, and occasional HTML asset links.
const markdown = ['README.md', 'deploy/hub/README.md', ...readdirSync(new URL('docs/', root)).filter(name => name.endsWith('.md')).map(name => `docs/${name}`)];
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
  assert.doesNotMatch(design, /daemon\/search\.rs/, 'docs/DESIGN.md: discovery helpers moved to core/mcp_protocol.rs');
  assert.match(design, /\bremote_ingress\b.*\bcard_trust\b.*\bbatch_submitted\b/s,
    'docs/DESIGN.md: missing v7 additive local_signals columns');
});

function markdownLinks(text) {
  const prose = unfenced(text).replace(/(?<!`)(`+)(?!`)[\s\S]*?(?<!`)\1(?!`)|<!--[\s\S]*?(?:-->|$)/g, ' ');
  return [
    ...[...prose.matchAll(/\[[^\]\n]+\]\(([^\s)]+)(?:\s+"[^"]*")?\)/g)].map(([, href]) => href),
    ...[...prose.matchAll(/<(?:a|img|source)\b([^>]*)>/gi)].map(([, attrs]) => {
      const {href, src, srcset} = attributes(attrs);
      return href ?? src ?? srcset;
    }).filter(Boolean),
  ];
}

test('README and repo docs link to existing files and fragments', () => {
  assert.deepEqual(markdownLinks('`<!--` `` `<!--` [code](fake) `` [live](real) <!-- [hidden](fake) -->'), ['real']);
  for (const page of markdown) {
    const location = new URL(page, root);
    for (const link of markdownLinks(readFileSync(location, 'utf8'))) {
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
