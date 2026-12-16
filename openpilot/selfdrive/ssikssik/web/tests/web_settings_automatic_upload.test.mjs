import assert from "node:assert/strict";
import test from "node:test";
import { setImmediate } from "node:timers/promises";

globalThis.window = { __CARROT_BOOTSTRAP__: {
  webSettingsSpec: [{ key: "web_upload_url", type: "str" }],
  webSettings: { web_upload_url: "https://example.invalid" },
} };
await import("../js/translations/registry.js");
for (const lang of ["ko", "en", "zh"]) await import(`../js/translations/${lang}.js`);
globalThis.getUIText = (key) => window.SsikssikTranslations.getPack("ko").strings[key];
globalThis.escapeHtml = String;
await import("../src/features/tools/web_settings/components.js");
const registry = globalThis.WebSettingsComponents;
const endpoint = "/api/dashcam/upload/automatic";
const state = (enabled) => Response.json({ ok: true, enabled });

function dialog() {
  const input = { addEventListener(name, handler) { this[name] = handler; } };
  const container = {
    isConnected: true, dataset: {}, querySelector: () => null,
    ownerDocument: {
      createElement: () => ({
        querySelector: () => input,
        remove() { delete container.row; },
      }),
    },
    append(row) { this.row = row; },
  };
  return {
    container, input,
    async bind() {
      registry.bind({ querySelector: () => container });
      await setImmediate();
    },
  };
}

test("automatic upload is absent until this device returns an explicit boolean", async (t) => {
  assert.doesNotMatch(registry.render("web-upload"), /auto-upload|주행 로그 자동 전송/);
  const fetch = t.mock.method(globalThis, "fetch");
  for (const reply of [
    new Response(null, { status: 404 }), new Response(null, { status: 500 }), new Response("not JSON"),
    Response.json({ ok: true, enabled: true }, { status: 201 }),
    Response.json({ ok: false, enabled: true }), Response.json({ enabled: true }), state("false"), state(1), state(null),
    new Error("offline"),
  ]) {
    fetch.mock.mockImplementation(async () => {
      if (reply instanceof Error) throw reply;
      return reply;
    });
    const { bind, container } = dialog();
    await bind();
    assert.equal(container.row, undefined);
  }
});

test("a closed dialog can't expose a delayed owner response on a later device", async (t) => {
  t.mock.method(globalThis, "fetch", async () => state(true));
  const { bind, container } = dialog();
  const loading = bind();
  assert.equal(container.row, undefined);
  container.isConnected = false;
  await loading;
  assert.equal(container.row, undefined);
});

test("the switch writes only the boolean to its own endpoint and keeps shared settings unchanged", async (t) => {
  const fetch = t.mock.method(globalThis, "fetch", async (_, options) => state(options.body ? JSON.parse(options.body).enabled : false));
  const { bind, input, container } = dialog();
  await bind();
  await bind();
  assert.equal(input.checked, false);
  assert.match(container.row.innerHTML, /role="switch" aria-labelledby="auto-upload-title" aria-describedby="auto-upload-desc"/);
  assert.match(container.row.innerHTML, /주행 로그 자동 전송/);
  assert.doesNotMatch(container.row.innerHTML, /data-web-setting|data-param-name/);
  for (const enabled of [true, false]) {
    input.checked = enabled;
    const pending = input.change();
    assert.equal(input.disabled, true);
    await input.change();
    await pending;
    assert.equal(input.disabled, false);
    assert.equal(input.checked, enabled);
  }
  const requests = fetch.mock.calls.map(({ arguments: [url, options] }) => {
    assert.equal(url, endpoint);
    assert.equal(options.mode, "same-origin");
    assert.equal(options.cache, "no-store");
    assert.equal(options.redirect, "error");
    if (options.body) assert.equal(options.headers["Content-Type"], "application/json");
    return [options.method, options.body && JSON.parse(options.body)];
  });
  assert.deepEqual(requests, [["GET", undefined], ["POST", { enabled: true }], ["POST", { enabled: false }]]);
  assert.deepEqual(window.SsikssikWebSettingsState, { web_upload_url: "https://example.invalid" });
});

test("an unconfirmed write restores the last saved value and a revoked registration removes the switch", async (t) => {
  const fetch = t.mock.method(globalThis, "fetch", async () => state(true));
  globalThis.showAppToast = t.mock.fn();
  t.after(() => { delete globalThis.showAppToast; });
  const { bind, input, container } = dialog();
  await bind();
  assert.equal(input.checked, true);
  fetch.mock.mockImplementation(async () => state(false));
  input.checked = false;
  await input.change();
  assert.equal(input.checked, false);
  for (const reply of [new Response(null, { status: 403 }), new Response(null, { status: 503 }), state(false), state("true")]) {
    fetch.mock.mockImplementation(async () => reply);
    input.checked = true;
    await input.change();
    assert.equal(input.checked, false);
    assert.equal(input.disabled, false);
    assert.ok(container.row);
  }
  assert.equal(globalThis.showAppToast.mock.callCount(), 4);
  fetch.mock.mockImplementation(async () => new Response(null, { status: 404 }));
  input.checked = true;
  await input.change();
  assert.equal(container.row, undefined);
});

test("every bundled language names the switch, its file retention policy, and save failures", () => {
  for (const lang of ["ko", "en", "zh"]) {
    const strings = window.SsikssikTranslations.getPack(lang).strings;
    for (const suffix of ["", "_desc", "_failed"]) assert.ok(strings["web_upload_automatic" + suffix]);
  }
});
