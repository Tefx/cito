// Exercise the shipped browser script without requiring a browser or installed packages.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {runInNewContext} from 'node:vm';

const source = readFileSync(new URL('../../../../site/scripts/site-ui.js', import.meta.url), 'utf8');
const tocSelector = '.docs-toc a[href^="#"], .toc-compact a[href^="#"]';

class Element extends EventTarget {
  attributes = new Map();
  dataset = {};
  hidden = true;
  children = {};
  textContent = '';

  querySelector(selector) { return this.children[selector] ?? null; }
  querySelectorAll(selector) { return this.children[selector] ?? []; }
  setAttribute(name, value) { this.attributes.set(name, value); }
  removeAttribute(name) { this.attributes.delete(name); }
  getAttribute(name) { return this.attributes.get(name) ?? null; }
}

function fixture() {
  const root = Object.assign(new Element(), {clientHeight: 600, scrollHeight: 1500});
  const window = new EventTarget();
  const scheme = Object.assign(new EventTarget(), {matches: false});
  const location = {hash: ''};
  const pushes = [];
  const saved = new Map();
  const globals = {window, location, scrollY: 0,
    getComputedStyle: () => ({scrollPaddingTop: '80px'}),
    matchMedia: query => {
      assert.equal(query, '(prefers-color-scheme: dark)');
      return scheme;
    },
    localStorage: {getItem: key => saved.get(key) ?? null, setItem: (key, value) => saved.set(key, value)},
    history: {pushState: (_state, _title, hash) => { pushes.push(hash); location.hash = hash; }},
  };
  const ids = new Map();
  const document = Object.assign(new Element(), {documentElement: root, getElementById: id => ids.get(id) ?? null});
  return {root, window, scheme, location, pushes, saved, globals, document, ids,
    start: () => runInNewContext(source, {...globals, document, get scrollY() { return globals.scrollY; }}, {filename: 'site-ui.js'}),
  };
}

function click(element, modifiers = {}) {
  const event = Object.assign(new Event('click', {cancelable: true}), {button: 0, ...modifiers});
  element.dispatchEvent(event);
  return event.defaultPrevented;
}

const linkTo = (id, fields) => Object.assign(new Element(), {hash: `#${id}`, ...fields});

test('theme follows the system until explicitly toggled, and restores an explicit choice', () => {
  const f = fixture();
  const toggle = f.document.children['[data-theme-toggle]'] = new Element();
  f.start();
  assert.equal(toggle.hidden, false);
  assert.equal(toggle.textContent, 'Dark mode');
  assert.equal(f.root.dataset.theme, undefined);
  f.scheme.matches = true;
  f.scheme.dispatchEvent(new Event('change'));
  assert.equal(toggle.textContent, 'Light mode');
  click(toggle);
  assert.equal(f.root.dataset.theme, 'light');
  assert.equal(f.saved.get('cito-theme'), 'light');
  f.scheme.matches = false;
  f.scheme.dispatchEvent(new Event('change'));
  click(toggle);
  assert.equal(toggle.textContent, 'Light mode');
  assert.equal(f.saved.get('cito-theme'), 'dark');

  const reloaded = fixture();
  reloaded.saved.set('cito-theme', f.saved.get('cito-theme'));
  const nextToggle = reloaded.document.children['[data-theme-toggle]'] = new Element();
  reloaded.start();
  assert.equal(reloaded.root.dataset.theme, 'dark');
  assert.equal(nextToggle.textContent, 'Light mode');
});

test('workflow selects all three panels through links, continuation, and back navigation', () => {
  const f = fixture();
  const stepper = f.document.children['[data-workflow]'] = new Element();
  const steps = ['send', 'arrive', 'reply'];
  let focused;
  const panels = steps.map(step => {
    const id = `stage-${step}`;
    const panel = Object.assign(new Element(), {id, dataset: {workflowStep: step}, focus() { focused = id; }});
    f.ids.set(id, panel);
    return panel;
  });
  const links = stepper.children['.signal-nav a'] = panels.map((panel, i) => linkTo(panel.id, {id: `step-${steps[i]}`}));
  const actions = stepper.children['.step-next'] = panels.map((_, i) => linkTo(panels[(i + 1) % 3].id));
  const nodes = stepper.children['.node-card'] = steps.map(() => Object.assign(new Element(), {children: {
    '.node-badge': new Element(), '.msg-subnote': new Element(),
  }}));
  f.location.hash = '#step-send';
  f.start();

  function expectStep(selected, badges) {
    assert.equal(stepper.dataset.step, steps[selected]);
    links.forEach((link, i) => {
      assert.equal(link.getAttribute('aria-current'), i === selected ? 'step' : null);
      assert.equal(panels[i].getAttribute('aria-hidden'), i === selected ? null : 'true');
      assert.equal(actions[i].hidden, i !== selected);
    });
    assert.deepEqual(nodes.map(node => node.children['.node-badge'].textContent), badges);
    assert.ok(nodes.every(node => node.children['.msg-subnote'].textContent));
  }
  expectStep(0, ['Sending', 'Woken', 'Standing by']);
  assert.equal(click(links[1], {metaKey: true}), false);
  assert.deepEqual(f.pushes, []);
  assert.equal(click(links[1]), true);
  expectStep(1, ['Waiting', 'Asking @alice', 'New question']);
  assert.equal(focused, undefined, 'Direct navigation does not move focus');
  assert.equal(click(actions[1]), true);
  expectStep(2, ['Subscribed', 'Woken', 'Replied']);
  assert.equal(focused, panels[2].id);
  assert.deepEqual(f.pushes, ['#stage-arrive', '#stage-reply']);
  f.location.hash = '#stage-arrive';
  f.window.dispatchEvent(new Event('popstate'));
  expectStep(1, ['Waiting', 'Asking @alice', 'New question']);
  f.location.hash = '#unrelated';
  f.window.dispatchEvent(new Event('hashchange'));
  expectStep(0, ['Sending', 'Woken', 'Standing by']);
});

test('reply simulation announces delivery and can reset to its original status', () => {
  const f = fixture();
  const demo = f.document.children['[data-reply-demo]'] = new Element();
  const button = demo.children['[data-demo-reply]'] = new Element();
  const status = demo.children['[data-demo-status]'] = new Element();
  const waiting = status.textContent = 'Example reply · No messages are sent.';
  f.start();
  assert.equal(button.hidden, false);
  click(button);
  assert.equal(demo.dataset.reply, 'sent');
  assert.equal(button.textContent, 'Replay demo');
  assert.equal(status.textContent, 'Demo: Reply delivered. The original Pi session woke.');
  click(button);
  assert.equal(demo.dataset.reply, 'ready');
  assert.equal(button.textContent, 'Reply & Wake');
  assert.equal(status.textContent, waiting);
});

test('docs scrollspy keeps both outlines in sync without changing the fragment', () => {
  const f = fixture();
  const compact = {open: true};
  const headings = ['start', 'middle', 'end'];
  const offsets = [120, 390, 1400];
  headings.forEach((id, i) => f.ids.set(id, {id, getBoundingClientRect: () => ({top: offsets[i] - f.globals.scrollY})}));
  const desktopLinks = headings.map(id => linkTo(id, {closest: () => null}));
  const compactLinks = headings.map(id => linkTo(id, {closest: selector => selector === '.toc-compact' ? compact : null}));
  const links = f.document.children[tocSelector] = [...desktopLinks, ...compactLinks];
  f.location.hash = '#start';
  f.start();

  function expectMarker(hash) {
    assert.deepEqual(links.map(link => link.getAttribute('aria-current')), links.map(link => link.hash === hash ? 'location' : null));
    assert.equal(f.location.hash, '#start');
    assert.deepEqual(f.pushes, []);
  }
  expectMarker('#start');
  for (const [y, marker] of [[308, '#start'], [309, '#middle'], [900, '#end'], [0, '#start']]) {
    f.globals.scrollY = y;
    f.window.dispatchEvent(new Event('scroll'));
    expectMarker(marker);
  }
  assert.equal(click(compactLinks[1], {ctrlKey: true}), false);
  assert.equal(compact.open, true);
  assert.equal(click(compactLinks[1]), false, 'Leave native fragment navigation intact');
  assert.equal(compact.open, false);
  assert.equal(f.ids.get('middle').tabIndex, -1);
});
