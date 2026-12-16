"use strict";

import { getWebSettingByKey } from "./state.js";

// Registry for compound preference controls. Generic bool/enum rows remain in
// The generic renderer handles bool/enum rows; multi-key controls register here independently.
globalThis.WebSettingsComponents = (() => {
  const components = new Map();

  function register(name, definition) {
    const key = String(name || "").trim();
    if (!key || !definition || typeof definition.render !== "function") {
      throw new TypeError("WebSettingsComponents.register requires a renderable component");
    }
    if (components.has(key)) throw new Error(`Web settings component already registered: ${key}`);
    components.set(key, Object.freeze({ ...definition }));
  }

  function definition(name) {
    return components.get(String(name || "")) || null;
  }

  function isVisible(name, fields, item = null) {
    const component = definition(name);
    if (!component) return false;
    if (typeof component.isVisible === "function") {
      return component.isVisible(item, fields) === true;
    }
    return (component.settingKeys || []).every((key) => Boolean(fields[key]));
  }

  function render(name, item) {
    return definition(name)?.render(item) || "";
  }

  function bind(root = document) {
    for (const component of components.values()) component.bind?.(root);
  }

  return Object.freeze({ register, isVisible, render, bind });
})();

// This device-only switch never enters the shared settings or backup schema.
async function automaticUpload(enabled) {
  const options = { method: "GET", mode: "same-origin", cache: "no-store", redirect: "error", signal: AbortSignal.timeout?.(8000) };
  if (enabled !== undefined) {
    options.method = "POST";
    options.headers = { "Content-Type": "application/json" };
    options.body = JSON.stringify({ enabled });
  }
  const response = await fetch("/api/dashcam/upload/automatic", options);
  if (response.status === 404) return null;
  if (response.status !== 200) throw new Error("Automatic upload unavailable");
  const payload = await response.json();
  if (payload?.ok !== true || typeof payload.enabled !== "boolean") throw new Error("Invalid automatic upload state");
  return payload.enabled;
}

async function bindAutomaticUpload(container) {
  let committed = await automaticUpload().catch(() => null);
  if (committed === null || !container.isConnected) return;

  const row = container.ownerDocument.createElement("label");
  row.className = "web-settings-row web-settings-row--toggle";
  row.innerHTML = `
    <span class="web-settings-row__copy">
      <span class="web-settings-row__title" id="auto-upload-title">${escapeHtml(getUIText("web_upload_automatic", "Automatically upload drive logs"))}</span>
      <span class="web-settings-row__desc" id="auto-upload-desc">${escapeHtml(getUIText("web_upload_automatic_desc"))}</span>
    </span>
    <span class="c-switch c-switch--sm">
      <input class="c-switch__input" type="checkbox" role="switch" aria-labelledby="auto-upload-title" aria-describedby="auto-upload-desc" />
      <span class="c-switch__track" aria-hidden="true"></span>
    </span>`;
  const input = row.querySelector("input");
  input.checked = committed;
  input.addEventListener("change", async () => {
    if (input.disabled) return;
    const next = input.checked;
    input.disabled = true;
    try {
      const saved = await automaticUpload(next);
      if (saved === null) return row.remove();
      if (saved !== next) throw new Error("Automatic upload change not confirmed");
      committed = saved;
    } catch {
      if (container.isConnected) {
        globalThis.showAppToast?.(getUIText("web_upload_automatic_failed", "Could not save automatic upload settings."), { tone: "error" });
      }
    } finally {
      input.checked = committed;
      input.disabled = false;
    }
  });
  container.append(row);
}

globalThis.WebSettingsComponents.register("web-upload", {
  settingKeys: ["web_upload_url"],
  render() {
    const text = (key, fallback) => getUIText(key) || fallback;
    const url = String(getWebSettingByKey("web_upload_url", "") || "");
    return `
      <div class="web-upload-settings">
        <label class="web-settings-row web-settings-row--field">
          <span class="web-settings-row__copy">
            <span class="web-settings-row__title">${escapeHtml(text("web_upload_url", "Upload server"))}</span>
            <span class="web-settings-row__desc">${escapeHtml(text("web_upload_url_desc", "HTTPS API base URL"))}</span>
          </span>
          <input class="web-settings-text" data-web-upload-field="web_upload_url" type="url" readonly value="${escapeHtml(url)}" />
        </label>
        <div class="web-upload-settings__actions">
          <button class="btn btn-secondary web-upload-settings__test" type="button">${escapeHtml(text("web_upload_test", "Test connection"))}</button>
          <span class="web-upload-settings__status" aria-live="polite"></span>
        </div>
      </div>`;
  },
  bind(root = document) {
    const container = root.querySelector(".web-upload-settings");
    if (!container || container.dataset.bound === "1") return;
    container.dataset.bound = "1";
    const status = container.querySelector(".web-upload-settings__status");
    const button = container.querySelector(".web-upload-settings__test");
    button?.addEventListener("click", async () => {
      button.disabled = true;
      if (status) status.textContent = getUIText("web_upload_testing") || "Testing...";
      try {
        const response = await fetch("/api/dashcam/upload/test", { method: "POST" });
        const payload = await response.json();
        if (!response.ok || payload?.ok === false) throw new Error(payload?.error || `HTTP ${response.status}`);
        if (status) status.textContent = getUIText("web_upload_test_ok") || "Connection OK";
      } catch (err) {
        if (status) status.textContent = `${getUIText("web_upload_test_failed") || "Connection failed"}: ${err?.message || err}`;
      } finally {
        button.disabled = false;
      }
    });
    return bindAutomaticUpload(container);
  },
});
