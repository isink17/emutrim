const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const vm = require('node:vm');

const source = fs.readFileSync(path.join(__dirname, '..', 'src/dashboard.rs'), 'utf8');
const script = source.match(/const LIVE_SCRIPT: &str = r#"([\s\S]*?)"#;/)[1];

function harness(withAdd = false) {
  const node = (tag) => ({
    tagName: tag, className: '', dataset: {}, children: [], parentElement: null, isConnected: true, attributes: {}, listeners: {},
    textContent: '', disabled: false, value: '', open: false, returnValue: '',
    get lastChild() { return this.children.at(-1); }, get childElementCount() { return this.children.length; },
    append(...items) { items.forEach((item) => { item.parentElement = this; this.children.push(item); }); },
    prepend(...items) { items.reverse().forEach((item) => { item.parentElement = this; this.children.unshift(item); }); },
    replaceChildren(...items) { this.children.forEach((item) => { item.parentElement = null; }); this.children = []; this.append(...items.flatMap((item) => item.tagName === 'fragment' ? item.children : [item])); },
    insertBefore(item, before) { if (!before) return this.append(item); item.parentElement = this; this.children.splice(this.children.indexOf(before), 0, item); },
    replaceWith(item) { if (!this.parentElement) return; const index = this.parentElement.children.indexOf(this); item.parentElement = this.parentElement; this.parentElement.children[index] = item; },
    remove() { if (this.parentElement) this.parentElement.children = this.parentElement.children.filter((item) => item !== this); },
    removeAttribute(name) { if (name === 'disabled') this.disabled = false; },
    setAttribute(name, value) { this.attributes[name] = value; },
    addEventListener(name, fn) { this.listeners[name] = fn; },
    showModal() { this.open = true; }, close(value = '') { this.open = false; this.returnValue = value; this.listeners.close?.(); }, focus() { globalThis.lastFocus = this; },
    createTextNode(value) { const result = node('#text'); result.textContent = value; return result; },
    matches(selector) { return selector === 'code' && this.tagName === 'code'; },
    querySelector(selector) {
      const dataKey = selector.startsWith('[') ? selector.slice(1, -1).replace('data-', '').replace(/-([a-z])/g, (_, letter) => letter.toUpperCase()) : '';
      const dataMatch = selector.match(/^\[data-([\w-]+)(?:="([^"]*)")?\]$/);
      if ((selector.startsWith('.') && this.className.split(' ').includes(selector.slice(1))) ||
          (dataMatch && this.dataset[dataMatch[1].replace(/-([a-z])/g, (_, letter) => letter.toUpperCase())] !== undefined && (!dataMatch[2] || this.dataset[dataMatch[1].replace(/-([a-z])/g, (_, letter) => letter.toUpperCase())] === dataMatch[2]))) return this;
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
  const operation = node('td'); const controls = node('div'); controls.dataset.controls = ''; const secondary = node('div'); secondary.className = 'secondary-controls'; const opDisplay = node('div'); opDisplay.className = 'operation'; const status = node('div'); status.dataset.controlStatus = ''; operation.append(controls, opDisplay, status); controls.append(secondary);
  row.append(first, target, state, operation, node('td'), node('td'), node('td'));
  const timers = new Map();
  let nextTimer = 1;
  const requests = [];
  const handlers = {};
  const fleet = (available = false, instances = true, lifecycle = 'stopped') => ({ counts: {managed: 1, running: lifecycle === 'ready' ? 1 : 0, transitioning: 0, stopped: lifecycle === 'stopped' ? 1 : 0, attention: 0, external: 0, external_running: 0}, fleet: { adb_available: true, errors: [], limit: {in_use: 1, effective: 4, ceiling: 4}, instances: instances ? [{ avd: 'A', ownership: 'managed', api: '35', lifecycle, observed: lifecycle, serial: 'emulator-5554', console_port: 5554, process_pids: [], reasons: [], pending_reset: false, operations: ['start', 'stop', 'restart', 'reset', 'clear'].map((operation) => ({ operation, available })) }] : [] }, fleet_usage: {processes: 0}, instance_usage: [], collected_unix: 0, age_ms: 0, collection_ms: 0, stale: false, logical_cores: 4 });
  const fetch = (url, options) => new Promise((resolve) => requests.push({ url, options, resolve }));
  const button = node('button'); button.dataset = { operation: 'remove', avd: 'A' }; button.closest = () => row; secondary.append(button);
  row.dataset = { instanceKey: 'managed|A' };
  const rows = node('tbody'); rows.dataset.liveRows = ''; rows.append(row);
  const notices = node('div'); notices.dataset.liveNotices = '';
  const cardNodes = ['Running','Transitioning','Stopped','External','Concurrency','Fleet CPU','Host memory'].map((name) => { const card = node('div'); card.dataset.card = name; const value=node('div'); value.className='value'; const note=node('div'); note.className='note'; card.append(value,note); return card; });
  const meta = node('span'); meta.dataset.liveMeta=''; const liveError=node('p'); liveError.dataset.liveError=''; liveError.hidden=true;
  const theme = node('select'); theme.dataset.theme=''; theme.value='system'; theme.addEventListener = function(name, fn) { this.listeners[name]=fn; };
  const html = node('html'); html.dataset.theme='light';
  const dialog=node('dialog'); dialog.dataset.confirmDialog=''; const dialogText=node('p'); dialogText.dataset.confirmText=''; dialog.append(dialogText); const cancel=node('button'); cancel.dataset.dialogCancel=''; cancel.focus=()=>{}; const confirm=node('button'); confirm.dataset.dialogConfirm=''; dialog.append(cancel,confirm); dialog.querySelector=(selector)=>selector==='[data-dialog-cancel]'?cancel:selector==='[data-dialog-confirm]'?confirm:selector==='[data-confirm-text]'?dialogText:null;
  const addOpen=node('button'); addOpen.dataset.addOpen=''; const addDialog=node('dialog'); addDialog.dataset.addDialog=''; const addCancel=node('button'); addCancel.dataset.addCancel=''; addDialog.querySelector=(selector)=>selector==='[data-add-cancel]'?addCancel:selector==='input'?node('input'):null;
  let initialFleet = false;
  const imageSelect = node('select');
  const document = {
    body: { dataset: { csrf: 'token' }, classList: { add() {}, toggle() {} } }, documentElement: html,
    createElement: node,
    createTextNode: (value) => { const item = node('#text'); item.textContent = value; return item; },
    createDocumentFragment: () => node('fragment'),
    querySelector: (selector) => selector === '[data-live-error]' ? liveError : selector === '[data-live-rows]' ? rows : selector === '[data-live-notices]' ? notices : selector === '[data-live-meta]' ? meta : selector === '[data-operation-results]' ? results : selector === '[data-confirm-dialog]' ? dialog : selector === '[data-confirm-text]' ? dialogText : selector === 'select[data-theme]' ? theme : selector === '[data-theme]' ? html : selector === '[data-add-open]' ? addOpen : selector === '[data-add-dialog]' ? addDialog : (selector.match(/^\[data-card="(.+)"\] \.([\w-]+)$/) ? cardNodes.find((card) => card.dataset.card === selector.match(/^\[data-card="(.+)"\]/)[1])?.querySelector(`.${selector.match(/\.([\w-]+)$/)[1]}`) : null) || (withAdd && selector === '[data-add-device] select' ? imageSelect : null),
    querySelectorAll: (selector) => selector === 'tr[data-pending][data-operation-id]' && row.dataset.pending ? [row] : [],
    addEventListener: (name, handler) => { handlers[name] = handler; },
  };
  const results = node('div');
  const context = {
    console, document, fetch, localStorage: {getItem: () => 'light', setItem() {}, removeItem() {}},
    Date,
    window: {
      setTimeout: (fn, delay) => { const id = nextTimer++; timers.set(id, { fn, delay }); return id; },
      clearTimeout: (id) => timers.delete(id),
      confirm: () => true,
    },
  };
  vm.runInNewContext(script, context, { filename: 'dashboard.js' });
  return {
    requests, timers, row, button, handlers, dialog, dialogText, cancel, confirm, rows, notices, cards: cardNodes, liveError, theme, html,
    seedResourceMarkup() {
      const unavailableCpu = node('span'); unavailableCpu.className = 'na'; unavailableCpu.title = 'old CPU reason'; unavailableCpu.textContent = 'unavailable';
      const unavailableMemory = node('span'); unavailableMemory.className = 'na'; unavailableMemory.title = 'old memory reason'; unavailableMemory.textContent = 'unavailable';
      const oldPid = node('div'); oldPid.className = 'muted small'; oldPid.textContent = 'PID 321';
      row.children[4].append(unavailableCpu); row.children[5].append(unavailableMemory, oldPid);
    },
    confirmDialog() { confirm.listeners.click(); },
    tick() { const [id, timer] = timers.entries().next().value || []; if (id) { timers.delete(id); timer.fn(); } },
    resolveFleet(available = initialFleet, instances = true, lifecycle = 'stopped', extra = {}) { const data={...fleet(available, instances, lifecycle), ...extra}; requests.shift().resolve({ ok: true, status: 200, json: async () => data }); initialFleet = available; },
    results, imageSelect,
    resolve(url, response) { const index = requests.findIndex((request) => request.url === url); assert.notEqual(index, -1, `missing request ${url}`); requests.splice(index, 1)[0].resolve(response); },
  };
}

const response = (status, body = {}) => ({ status, ok: status >= 200 && status < 300, json: async () => body });
const flush = () => new Promise((resolve) => setImmediate(resolve));
const allText = (node) => [node.textContent, ...node.children.map(allText)].join(' ');

test('polling owns one timer, coalesces refreshes, and recovers after failure', async () => {
  const h = harness();
  assert.equal(h.requests.length, 1);
  h.handlers.click({ target: { closest: () => h.button } });
  h.confirmDialog();
  h.resolve('/api/instances/A/operations', response(202, { operation_id: 'one' }));
  await flush();
  h.button.disabled = false;
  h.handlers.click({ target: { closest: () => h.button } });
  h.confirmDialog();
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
  for (let poll = 0; poll < 3; poll += 1) {
    assert.deepEqual(h.row.querySelector('[data-controls]').querySelectorAll('button').map((button) => button.dataset.operation).sort(), ['remove', 'reset', 'restart', 'start', 'stop']);
    h.tick(); h.resolveFleet(true); await flush();
  }
});

test('live reconciliation updates lifecycle pill tone classes', async () => {
  const h = harness();
  h.resolveFleet(true, true, 'ready');
  await flush();
  assert.equal(h.row.children[2].children[0].className, 'pill good');
});

test('live reconciliation replaces server resource markup across PID and metric transitions', async () => {
  const h = harness();
  h.seedResourceMarkup();
  const snapshot = (lifecycle, pids, usage) => ({
    fleet: {instances: [{avd: 'A', ownership: 'managed', api: '35', lifecycle, observed: lifecycle, serial: 'emulator-5554', console_port: 5554, process_pids: pids, reasons: [], pending_reset: false, operations: []}]},
    instance_usage: [{avd: 'A', ownership: 'managed', usage}], fleet_usage: {}, counts: {}, collected_unix: 0, age_ms: 0, collection_ms: 0,
  });
  h.resolveFleet(false, true, 'ready', snapshot('ready', [321], {cpu_percent: null, resident_bytes: null, unavailable: ['PID 321: CPU and memory sample unavailable']}));
  await flush();
  assert.equal(h.row.children[4].children[0].textContent, 'unavailable');
  assert.equal(h.row.children[5].children[1].textContent, 'PID 321');
  h.tick(); h.resolve('/api/fleet', response(200, snapshot('ready', [654], {cpu_percent: 7.5, resident_bytes: 2 * 1048576}))); await flush();
  assert.equal(h.row.children[4].textContent, '7.5%');
  assert.equal(allText(h.row.children[5]), '2 MiB PID 654');
  h.tick(); h.resolve('/api/fleet', response(200, snapshot('stopped', [], {}))); await flush();
  assert.equal(h.row.children[4].textContent, '—');
  assert.equal(h.row.children[5].children.length, 0);
  h.tick(); h.resolve('/api/fleet', response(200, snapshot('ready', [777], {cpu_percent: null, resident_bytes: 3 * 1048576, unavailable: ['PID 777: CPU needs a second sample']}))); await flush();
  assert.equal(h.row.children[4].children[0].textContent, 'unavailable');
  assert.equal(h.row.children[5].children[0].textContent, 'PID 777');
  h.tick(); h.resolve('/api/fleet', response(200, snapshot('ready', [777], {cpu_percent: 1.5, resident_bytes: 4 * 1048576}))); await flush();
  assert.equal(h.row.children[4].textContent, '1.5%');
  assert.equal(allText(h.row.children[5]), '4 MiB PID 777');
});

test('one snapshot reconciles notes, concurrency, notices, target, attribution, reasons and reset state', async () => {
  const h = harness();
  const first = {counts: {managed: 2, running: 1, transitioning: 1, stopped: 0, attention: 1, external: 1, external_running: 1}, fleet: {adb_available: false, errors: ['process listing incomplete'], limit: {in_use: 2, effective: 3, ceiling: 4}, instances: [{avd:'A', ownership:'managed', api:'35', lifecycle:'booting', observed:'starting', serial:'emulator-5560', console_port:5560, process_pids:[321], pending_reset:true, reasons:['boot is pending'], operations:['start','stop','restart','reset','clear'].map(operation=>({operation,available:true}))},{avd:'Outside', ownership:'external', api:'35', lifecycle:'ready', observed:'ready', serial:'emulator-5570', console_port:5570, process_pids:[], pending_reset:false, reasons:[], operations:[]}]}, instance_usage:[{avd:'A',ownership:'managed',usage:{cpu_percent:2.5,resident_bytes:1048576,processes:1}}], fleet_usage:{cpu_percent:2.5,resident_bytes:1048576,processes:1}, collected_unix:20, age_ms:11000, collection_ms:8, stale:true, logical_cores:8};
  h.resolveFleet(false, true, 'stopped', first);
  await flush();
  assert.equal(h.cards[0].children[0].textContent, 1);
  assert.equal(h.cards[0].children[1].textContent, 'of 2 managed');
  assert.equal(h.cards[4].children[0].textContent, '2/3');
  assert.equal(h.cards[4].children[1].textContent, '66% of limit · ceiling 4');
  assert.equal(h.notices.children.length, 3);
  assert.equal(h.row.children[1].children[0].textContent, 'emulator-5560');
  assert.match(allText(h.row.children[2]), /observed starting/);
  assert.match(allText(h.row.children[2]), /reset pending/);
  assert.match(allText(h.row.children[2]), /boot is pending/);
  assert.equal(h.rows.children.length, 2);
  assert.match(allText(h.rows.children[1]), /external · read-only/);
  assert.equal(h.rows.children[1].querySelector('[data-controls]'), null);
  assert.equal(h.rows.children[1].querySelectorAll('button').length, 0);
  h.tick(); h.resolveFleet(true, true, 'ready', {counts:{managed:1,running:1,transitioning:0,stopped:0,attention:0,external:0,external_running:0},fleet:{adb_available:true,errors:[],limit:{in_use:1,effective:4,ceiling:4},instances:[{avd:'A',ownership:'managed',api:'35',lifecycle:'ready',observed:'ready',serial:'emulator-5554',console_port:5554,process_pids:[],pending_reset:false,reasons:[],operations:['start','stop','restart','reset','clear'].map(operation=>({operation,available:false}))}]},instance_usage:[],fleet_usage:{processes:0},collected_unix:21,age_ms:10,collection_ms:2,stale:false});
  await flush();
  assert.equal(h.notices.children.length, 0);
  assert.doesNotMatch(allText(h.row.children[2]), /reset pending|boot is pending/);
  assert.equal(h.cards[4].children[0].textContent, '1/4');
});

test('fleet error and failed polling recover without reload and clear obsolete values', async () => {
  const h = harness();
  h.resolveFleet(false, true, 'unknown', {error:'ADB unavailable', fleet:null, counts:null, fleet_usage:null, instance_usage:[], collected_unix:22,age_ms:0,collection_ms:1,stale:false}); await flush();
  assert.equal(h.notices.children.length, 1);
  h.tick(); h.resolve('/api/fleet', response(503)); await flush(); await flush(); await flush();
  assert.equal(h.liveError.hidden, false);
  h.tick();
  h.resolveFleet(true, false, 'stopped', {error:null, fleet:{adb_available:true,errors:[],limit:{in_use:0,effective:4,ceiling:4},instances:[]}, counts:{managed:0,running:0,transitioning:0,stopped:0,attention:0,external:0,external_running:0}, fleet_usage:{cpu_percent:null,resident_bytes:null,processes:0}, instance_usage:[], collected_unix:22,age_ms:0,collection_ms:1,stale:false});
  await flush();
  assert.equal(h.liveError.hidden, true);
  assert.equal(h.cards[0].children[0].textContent, 0);
  assert.equal(h.cards[5].children[0].textContent, 'unavailable');
  assert.match(allText(h.rows.children[0]), /No managed or external AVDs/);
});

test('cancel destructive confirmation sends no operation; confirmed text names exact target', async () => {
  const h = harness();
  h.button.focus = function() { this.focused = true; };
  h.handlers.click({ target: { closest: () => h.button } });
  assert.match(h.dialogText.textContent, /Remove A\?/);
  let prevented = false;
  h.dialog.listeners.cancel({ preventDefault() { prevented = true; } });
  assert.equal(prevented, true);
  h.tick();
  assert.equal(h.button.focused, true);
  assert.equal(h.dialog.open, false);
  assert.equal(h.requests.some((request) => request.url.includes('/operations')), false);
  h.handlers.click({ target: { closest: () => h.button } });
  h.confirmDialog();
  assert.ok(h.requests.some((request) => request.url === '/api/instances/A/operations'));
});

test('persisted theme preference survives reload while the selector still changes it', async () => {
  const h = harness();
  assert.equal(h.theme.value, 'light');
  h.theme.value = 'dark'; h.theme.listeners.change();
  assert.equal(h.html.dataset.theme, 'dark');
  assert.equal(h.theme.value, 'dark');
});

test('saved appearance applies to the Inventory shell without a Fleet selector', () => {
  for (const theme of ['light', 'dark']) {
    const root = {dataset: {}};
    vm.runInNewContext(script, {
      document: {querySelector: () => null, documentElement: root},
      localStorage: {getItem: () => theme},
    }, {filename: 'dashboard.js'});
    assert.equal(root.dataset.theme, theme);
  }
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
  h.confirmDialog();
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
  h.confirmDialog();
  h.resolve('/api/instances/A/operations', response(202, { operation_id: 'accepted-1' }));
  await flush();
  h.resolveFleet();
  await flush();
  h.resolve('/api/operations/accepted-1', response(200, null));
  await flush();
  assert.equal(h.results.children.length, 0);
  h.tick(); h.resolveFleet(); await flush();
  h.resolve('/api/operations/accepted-1', response(200, { state: 'running' }));
  await flush();
  assert.equal(h.results.children.length, 0);
  h.tick();
  h.resolveFleet();
  await flush();
  h.tick();
  h.resolve('/api/operations/accepted-1', response(200, { state: 'succeeded' }));
  await flush();
  assert.match(h.results.children[0].textContent, /succeeded/);
});

test('failed terminal operation is retained in bounded operation results', async () => {
  const h = harness();
  h.handlers.click({ target: { closest: () => h.button } });
  h.confirmDialog();
  h.resolve('/api/instances/A/operations', response(202, { operation_id: 'failed-1' }));
  await flush();
  h.resolveFleet(); await flush();
  h.resolve('/api/operations/failed-1', response(200, { state: 'failed', error: 'emulator exited' }));
  await flush();
  assert.match(h.results.children[0].textContent, /emulator exited/);
});

test('remove result survives fleet row disappearance', async () => {
  const h = harness();
  h.handlers.click({ target: { closest: () => h.button } });
  h.confirmDialog();
  h.resolve('/api/instances/A/operations', response(202, { operation_id: 'remove-1' }));
  await flush();
  h.resolveFleet(false, false);
  await flush();
  h.resolve('/api/operations/remove-1', response(200, { state: 'succeeded' }));
  await flush();
  assert.match(h.results.children[0].textContent, /remove A .* succeeded/);
});
