import test from 'node:test';
import assert from 'node:assert/strict';

test('Tools commands are bounded, hidden pages do not execute, local credentials never leave the origin, retries do not re-run', async () => {
  const stored = new Map([['carrot-assistant-tools-v1', 'private-local-grant']]);
  globalThis.localStorage = { getItem: key => stored.get(key), setItem: (key, value) => stored.set(key, value), removeItem: key => stored.delete(key) };
  globalThis.document = { hidden: true };
  const calls = [];
  globalThis.fetch = async (url, options) => {
    calls.push({ url, options });
    return { ok: true, json: async () => ({ ok: true, status: 'running', action: 'git_pull', job_id: 'a'.repeat(12) }) };
  };
  globalThis.SsikssikToolsRuntime = { logNotice() { throw Error('Unrelated UI failure'); } };
  const module = await import('../src/features/tools/assistant_tools.js');
  const command = { id: 'c'.repeat(43), operation: 'commit', proposal_id: 'p'.repeat(43), expires_at: Date.now() + 20000 };
  assert.equal(module.validToolsCommand({ ...command, operation: 'shell' }), false);
  assert.equal(module.validToolsCommand({ ...command, expires_at: Date.now() - 1 }), false);
  assert.equal(module.validToolsCommand({ ...command, expires_at: Date.now() + 60000 }), false);
  assert.equal(await module.executeToolsCommand(command), null);
  document.hidden = false;
  const result = await module.executeToolsCommand(command);
  assert.equal(result.result.status, 'running');
  assert.deepEqual(await module.executeToolsCommand(command), result);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, '/api/assistant/tools/execute');
  assert.equal(calls[0].options.headers.Authorization, 'Bearer private-local-grant');
  assert.equal(JSON.stringify(result).includes('private-local-grant'), false);
  await module.revokeToolsAccess();
  assert.equal((await module.executeToolsCommand({ ...command, id: 'd'.repeat(43) })).result.status, 'failed');
  assert.equal(calls.length, 2);
});

function mockGlobal(t, key, value) {
  const before = Object.getOwnPropertyDescriptor(globalThis, key);
  Object.defineProperty(globalThis, key, { configurable: true, writable: true, value });
  t.after(() => { if (before) Object.defineProperty(globalThis, key, before); else delete globalThis[key]; });
}

for (const [scenario, delay, expected] of [
  ['just before expiry', 999, 'opened'],
  ['at expiry', 1000, 'failed'],
  ['after expiry', 1001, 'failed'],
  ['tab hidden', 10, 'failed'],
  ['dialog opened', 10, 'failed'],
  ['expired during focus', 10, 'failed'],
  ['manual panel', 10, 'needs_input'],
  ['already running', 1001, 'running'],
]) {
  test(`Tools response after waiting: ${scenario}`, async t => {
    const start = 1_750_000_000_000;
    let now = start, requests = 0, pages = 0, clicks = 0, dialog = false;
    t.mock.method(Date, 'now', () => now);
    const running = scenario === 'already running';
    const action = running ? 'git_pull' : scenario === 'manual panel' ? 'copy_settings' : 'bluetooth';
    const command = { id: 'q'.repeat(43), operation: running ? 'commit' : 'open', action, expires_at: start + 1000 };
    const button = {
      hidden: false, disabled: false, closest: () => null, scrollIntoView() {},
      focus() { if (scenario === 'expired during focus') now = command.expires_at; },
      click() { clicks++; dialog = true; },
    };
    const doc = {
      hidden: false, querySelector: () => dialog ? {} : null,
      getElementById: id => id === 'pageTools' ? { hidden: false } : button,
    };
    mockGlobal(t, 'document', doc);
    mockGlobal(t, 'localStorage', { getItem: () => 'test-only' });
    mockGlobal(t, 'showPage', () => { pages++; });
    mockGlobal(t, 'fetch', async () => {
      requests++;
      return { ok: true, json: async () => {
        now += delay;
        doc.hidden = scenario === 'tab hidden';
        dialog = scenario === 'dialog opened';
        return { ok: true, status: running ? 'running' : 'open_requested', action };
      } };
    });
    const { executeToolsCommand } = await import(`../src/features/tools/assistant_tools.js?case=${scenario}`);
    const first = executeToolsCommand(command);
    const duplicate = !running && executeToolsCommand(command);
    const result = await first;
    assert.equal(result.result.status, expected);
    if (duplicate) assert.deepEqual(await duplicate, result);
    if (expected === 'opened') assert.deepEqual(await executeToolsCommand(command), result);
    assert.equal(requests, 1);
    assert.equal(pages, Number(['just before expiry', 'manual panel', 'expired during focus'].includes(scenario)));
    assert.equal(clicks, Number(expected === 'opened'));
  });
}

for (const scenario of ['interleaved panel requests', 'revoked while waiting']) {
  test(`Tools ignores duplicate or obsolete panel opens: ${scenario}`, async t => {
    let opens = 0, calls = 0, release;
    mockGlobal(t, 'document', { hidden: false, querySelector: () => null, getElementById: () => ({ hidden: false }) });
    mockGlobal(t, 'localStorage', { getItem: () => 'test-only', removeItem() {} });
    mockGlobal(t, 'showPage', () => { opens++; });
    mockGlobal(t, 'fetch', async url => {
      if (url.endsWith('/disable')) return { ok: true, json: async () => ({ ok: true }) };
      calls++;
      if (scenario === 'revoked while waiting') await new Promise(resolve => { release = resolve; });
      return { ok: true, json: async () => ({ ok: true, status: 'open_requested', action: 'tools' }) };
    });
    const { executeToolsCommand, revokeToolsAccess } = await import(`../src/features/tools/assistant_tools.js?case=${scenario}`);
    const a = { id: 'a'.repeat(43), operation: 'open', action: 'tools', expires_at: Date.now() + 20000 };
    const first = executeToolsCommand(a);
    if (scenario === 'revoked while waiting') {
      await revokeToolsAccess();
      release();
      assert.equal((await first).result.status, 'failed');
      assert.equal(opens, 0);
      assert.equal(calls, 1);
    } else {
      const result = await first;
      assert.equal(result.result.status, 'opened');
      await executeToolsCommand({ ...a, id: 'b'.repeat(43) });
      assert.deepEqual(await executeToolsCommand(a), result);
      assert.equal(calls, 2);
      assert.equal(opens, 2);
    }
  });
}

test('manual-only panels do not synthesize destructive clicks and an unrelated open dialog is preserved', async () => {
  const module = await import('../src/features/tools/assistant_tools.js');
  let clicks = 0, existing = false;
  const button = { hidden: false, disabled: false, closest: () => null, scrollIntoView() {}, focus() {}, click() { clicks++; } };
  globalThis.document = { hidden: false, querySelector: () => existing ? {} : null,
    getElementById: id => id === 'pageTools' ? { hidden: false } : button };
  globalThis.showPage = () => {};
  for (const action of ['git_reset_repo', 'restore_settings', 'copy_settings', 'qr_restore_settings']) {
    assert.equal(await module.openToolPanel(action), 'needs_input');
  }
  assert.equal(clicks, 0);
  assert.equal(await module.openToolPanel('tools'), 'opened');
  existing = true;
  await assert.rejects(module.openToolPanel('bluetooth'), /Close the current dialog/);
  assert.equal(clicks, 0);
});

test('Naver Map launches only for the Android wrapper and reports the matching native result', async () => {
  globalThis.localStorage = { getItem: () => 'local-grant' };
  globalThis.document = { hidden: false };
  globalThis.fetch = async () => ({ ok: true, json: async () => ({ ok: true, status: 'open_requested', action: 'naver_map' }) });
  const module = await import('../src/features/tools/assistant_tools.js?phone');
  const command = id => ({ id: id.repeat(43), operation: 'open', action: 'naver_map', expires_at: Date.now() + 20000 });
  const browser = await module.executeToolsCommand(command('a'));
  assert.equal(browser.result.status, 'failed');
  Object.defineProperty(globalThis, 'navigator', { configurable: true, value: { userAgent: 'CarrotAssistPhone/1' } });
  globalThis.window = new EventTarget();
  let launches = 0, outcome = 'requested';
  window.location = { assign(value) {
    launches++;
    const url = new URL(value);
    assert.equal(url.protocol, 'carrotassist:');
    assert.equal(url.hostname, 'phone');
    const id = url.pathname.split('/')[2];
    for (const key of ['unrelated', id]) window.dispatchEvent(new CustomEvent('carrot-phone-result', { detail: { id: key, status: outcome } }));
  } };
  const request = command('b');
  const result = await module.executeToolsCommand(request);
  assert.equal(result.result.status, 'requested');
  assert.deepEqual(await module.executeToolsCommand(request), result);
  assert.equal(launches, 1);
  outcome = 'not_installed';
  assert.match((await module.executeToolsCommand(command('c'))).result.error, /not installed/);
});


test('model panel opens the model dialog through the compact change button', async () => {
  const module = await import('../src/features/tools/assistant_tools.js');
  let open = false;
  const button = { hidden: false, closest: () => null, scrollIntoView() {}, focus() {}, click() { open = true; } };
  globalThis.document = { hidden: false, querySelector: () => open ? {} : null,
    getElementById: id => id === 'pageTools' ? { hidden: false } : id === 'btnChangeModel' ? button : null };
  globalThis.showPage = () => {};
  assert.equal(await module.openToolPanel('egpu'), 'opened');
  assert.equal(open, true);
});
