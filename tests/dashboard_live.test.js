const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'src/dashboard.rs'), 'utf8');
const script = source.match(/const LIVE_SCRIPT: &str = r#"([\s\S]*?)"#;/)[1];

function harness() {
  const timers = new Map();
  let nextTimer = 1;
  const requests = [];
  const handlers = {};
  const rows = new Map();
  const fleet = () => ({ ok: true, status: 200, json: async () => ({ counts: {}, fleet: null, fleet_usage: {}, instance_usage: [], collected_unix: 0, age_ms: 0, collection_ms: 0, stale: false }) });
  const fetch = (url, options) => new Promise((resolve) => requests.push({ url, options, resolve }));
  const button = { disabled: false, dataset: { operation: 'start', avd: 'A' }, closest: () => row };
  const row = {
    dataset: {},
    querySelector: () => ({ textContent: '' }),
    querySelectorAll: () => [button],
  };
  const document = {
    body: { dataset: { csrf: 'token' }, classList: { add() {}, toggle() {} } },
    querySelector: (selector) => selector === '[data-live-error]' ? { hidden: true, textContent: '' } : null,
    querySelectorAll: (selector) => selector === 'tr[data-pending][data-operation-id]' && row.dataset.pending ? [row] : [],
    addEventListener: (name, handler) => { handlers[name] = handler; },
  };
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
    resolveFleet() { requests.shift().resolve(fleet()); },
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
  await flush(); await flush();
  assert.equal(h.requests.filter((r) => r.url === '/api/fleet').length, 1);
  h.resolveFleet();
  await flush(); await flush();
  for (const request of h.requests.filter((request) => request.url.startsWith('/api/operations/'))) {
    request.resolve(response(503));
  }
  await flush(); await flush();
  assert.equal(h.timers.size, 1);
});

test('expired result releases pending state and stale result cannot settle a newer operation', async () => {
  const h = harness();
  h.resolveFleet();
  await flush(); await flush();
  h.handlers.click({ target: { closest: () => h.button } });
  h.resolve('/api/instances/A/operations', response(202, { operation_id: 'old' }));
  await flush(); await flush();
  h.resolveFleet();
  await flush(); await flush();
  h.row.dataset.operationId = 'new';
  h.resolve('/api/operations/old', response(200, { state: 'succeeded' }));
  await flush(); await flush();
  assert.equal(h.row.dataset.pending, '1');
  assert.equal(h.row.dataset.operationId, 'new');
  h.row.dataset.operationId = 'old';
  h.button.disabled = true;
  h.tick();
  h.resolveFleet();
  await flush(); await flush();
  h.resolve('/api/operations/old', response(503));
  await flush(); await flush();
  assert.equal(h.row.dataset.pending, '1');
  h.tick();
  h.resolveFleet();
  await flush(); await flush();
  h.resolve('/api/operations/old', response(404, { error: 'unknown operation' }));
  await flush(); await flush();
  assert.equal(h.row.dataset.pending, undefined);
  assert.equal(h.row.dataset.operationId, undefined);
  assert.equal(h.button.disabled, true);
});
