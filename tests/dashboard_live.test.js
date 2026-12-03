const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'src/dashboard.rs'), 'utf8');
const script = source.match(/const LIVE_SCRIPT: &str = r#"([\s\S]*?)"#;/)[1];

function harness(withAdd = false) {
  const node = (tag) => ({
    tagName: tag, className: '', dataset: {}, children: [], parentElement: null, isConnected: true,
    textContent: '', disabled: false,
    append(...items) { items.forEach((item) => { item.parentElement = this; this.children.push(item); }); },
    prepend(...items) { items.reverse().forEach((item) => { item.parentElement = this; this.children.unshift(item); }); },
    replaceWith(item) { if (!this.parentElement) return; const index = this.parentElement.children.indexOf(this); item.parentElement = this.parentElement; this.parentElement.children[index] = item; },
    remove() { if (this.parentElement) this.parentElement.children = this.parentElement.children.filter((item) => item !== this); },
    removeAttribute(name) { if (name === 'disabled') this.disabled = false; },
    matches(selector) { return selector === 'code' && this.tagName === 'code'; },
    querySelector(selector) {
      const dataKey = selector.startsWith('[') ? selector.slice(1, -1).replace('data-', '').replace(/-([a-z])/g, (_, letter) => letter.toUpperCase()) : '';
      if ((selector.startsWith('.') && this.className.split(' ').includes(selector.slice(1))) ||
          (selector.startsWith('[') && this.dataset[dataKey] !== undefined)) return this;
      for (const child of this.children) { const found = child.querySelector(selector); if (found) return found; }
      return null;
    },
    querySelectorAll(selector) {
      const found = [];
      if (selector === 'button' && this.tagName === 'button') found.push(this);
      for (const child of this.children) found.push(...child.querySelectorAll(selector));
      return found;
    },
  });
  const row = node('tr');
  const first = node('td'); const avd = node('div'); avd.className = 'avd'; const tags = node('div'); tags.className = 'tags'; tags.append(node('span'), node('span')); first.append(avd, tags);
  const target = node('td'); target.append(node('code'));
  const state = node('td'); const pill = node('span'); pill.className = 'pill'; state.append(pill);
  const operation = node('td'); const controls = node('div'); controls.dataset.controls = ''; const opDisplay = node('div'); opDisplay.className = 'operation'; const status = node('div'); status.dataset.controlStatus = ''; operation.append(controls, opDisplay, status);
  row.append(first, target, state, operation, node('td'), node('td'), node('td'));
  const timers = new Map();
  let nextTimer = 1;
  const requests = [];
  const handlers = {};
  const fleet = (available = false, instances = true, lifecycle = 'stopped') => ({ counts: {}, fleet: { instances: instances ? [{ avd: 'A', ownership: 'managed', api: '35', lifecycle, operations: ['start', 'stop', 'restart', 'reset', 'clear'].map((operation) => ({ operation, available })) }] : [] }, fleet_usage: {}, instance_usage: [], collected_unix: 0, age_ms: 0, collection_ms: 0, stale: false });
  const fetch = (url, options) => new Promise((resolve) => requests.push({ url, options, resolve }));
  const button = node('button'); button.dataset = { operation: 'remove', avd: 'A' }; button.closest = () => row; controls.append(button);
  row.dataset = { instanceKey: 'managed|A' };
  const rows = { children: [row], replaceChildren(...items) { this.children.forEach((item) => { item.isConnected = false; }); this.children = items.flatMap((item) => item.tagName === 'fragment' ? item.children : [item]); this.children.forEach((item) => { item.isConnected = true; }); } };
  let initialFleet = false;
  const imageSelect = node('select');
  const document = {
    body: { dataset: { csrf: 'token' }, classList: { add() {}, toggle() {} } },
    createElement: node,
    createDocumentFragment: () => node('fragment'),
    querySelector: (selector) => selector === '[data-live-error]' ? { hidden: true, textContent: '' } : selector === '[data-live-rows]' ? rows : selector === '[data-operation-results]' ? results : withAdd && selector === '[data-add-device] select' ? imageSelect : null,
    querySelectorAll: (selector) => selector === 'tr[data-pending][data-operation-id]' && row.dataset.pending ? [row] : [],
    addEventListener: (name, handler) => { handlers[name] = handler; },
  };
  const results = node('div');
  const context = {
    console, document, fetch,
    window: {
      setTimeout: (fn, delay) => { const id = nextTimer++; timers.set(id, { fn, delay }); return id; },
      clearTimeout: (id) => timers.delete(id),
      confirm: () => true,
    },
  };
  vm.runInNewContext(script, context, { filename: 'dashboard.js' });
  return {
    requests, timers, row, button, handlers,
    tick() { const [id, timer] = timers.entries().next().value || []; if (id) { timers.delete(id); timer.fn(); } },
    resolveFleet(available = initialFleet, instances = true, lifecycle = 'stopped') { requests.shift().resolve({ ok: true, status: 200, json: async () => fleet(available, instances, lifecycle) }); initialFleet = available; },
    results, imageSelect,
    resolve(url, response) { const index = requests.findIndex((request) => request.url === url); assert.notEqual(index, -1, `missing request ${url}`); requests.splice(index, 1)[0].resolve(response); },
  };
}

const response = (status, body = {}) => ({ status, ok: status >= 200 && status < 300, json: async () => body });
const flush = () => new Promise((resolve) => setImmediate(resolve));

test('polling owns one timer, coalesces refreshes, and recovers after failure', async () => {
  const h = harness();
  assert.equal(h.requests.length, 1);
  h.handlers.click({ target: { closest: () => h.button } });
  h.resolve('/api/instances/A/operations', response(202, { operation_id: 'one' }));
  await flush();
  h.button.disabled = false;
  h.handlers.click({ target: { closest: () => h.button } });
  h.resolve('/api/instances/A/operations', response(202, { operation_id: 'two' }));
  await flush();
  assert.equal(h.requests.filter((request) => request.url === '/api/fleet').length, 1);
  h.resolve('/api/fleet', response(503));
  await flush(); await flush(); await flush(); await flush();
  assert.equal(h.requests.filter((r) => r.url === '/api/fleet').length, 1);
  h.resolveFleet(true);
  await flush(); await flush();
  for (const request of h.requests.filter((request) => request.url.startsWith('/api/operations/'))) {
    request.resolve(response(503));
  }
  await flush(); await flush();
  assert.equal(h.timers.size, 1);
});

test('live reconciliation creates the complete managed control set', async () => {
  const h = harness();
  h.resolveFleet(true);
  await flush();
  assert.equal(h.row.children[3].children[0].children.length, 6);
});

test('live reconciliation updates lifecycle pill tone classes', async () => {
  const h = harness();
  h.resolveFleet(true, true, 'ready');
  await flush();
  assert.equal(h.row.children[2].children[0].className, 'pill good');
});

test('image selector disables configured images that are not installed', async () => {
  const h = harness(true);
  h.resolve('/api/managed/images', response(200, {images: [
    {name: 'system-images;android-37;google_apis;arm64-v8a', installed: true},
    {name: 'system-images;android-38;google_apis;arm64-v8a', installed: false},
  ]}));
  h.resolveFleet();
  await flush();
  assert.equal(h.imageSelect.children.length, 2);
  assert.equal(h.imageSelect.children[0].disabled, false);
  assert.equal(h.imageSelect.children[1].disabled, true);
});

test('404 result releases pending state after the row disappears', async () => {
  const h = harness();
  h.handlers.click({ target: { closest: () => h.button } });
  h.resolve('/api/instances/A/operations', response(202, { operation_id: 'old' }));
  await flush();
  h.resolveFleet(false, false);
  await flush();
  h.resolve('/api/operations/old', response(404, { error: 'unknown operation' }));
  await flush();
  assert.match(h.results.children[0].textContent, /result unavailable/);
});

test('accepted operation remains pending through running until success', async () => {
  const h = harness();
  h.handlers.click({ target: { closest: () => h.button } });
  h.resolve('/api/instances/A/operations', response(202, { operation_id: 'accepted-1' }));
  await flush();
  h.resolveFleet();
  await flush();
  h.resolve('/api/operations/accepted-1', response(200, { state: 'running' }));
  await flush();
  assert.equal(h.results.children.length, 0);
  h.tick();
  h.resolveFleet();
  await flush();
  h.resolve('/api/operations/accepted-1', response(200, { state: 'succeeded' }));
  await flush();
  assert.match(h.results.children[0].textContent, /succeeded/);
});

test('remove result survives fleet row disappearance', async () => {
  const h = harness();
  h.handlers.click({ target: { closest: () => h.button } });
  h.resolve('/api/instances/A/operations', response(202, { operation_id: 'remove-1' }));
  await flush();
  h.resolveFleet(false, false);
  await flush();
  h.resolve('/api/operations/remove-1', response(200, { state: 'succeeded' }));
  await flush();
  assert.match(h.results.children[0].textContent, /remove A: succeeded/);
});
