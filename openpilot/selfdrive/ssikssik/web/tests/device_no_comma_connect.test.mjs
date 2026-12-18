import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

test("web device settings remove Comma Connect pairing and upload wording", () => {
  const devicePage = readFileSync(new URL("../js/pages/setting_device.js", import.meta.url), "utf8");
  assert.doesNotMatch(devicePage, /btnDevicePair|pair_device|connect\.comma\.ai|comma prime/i);

  const deviceConfig = readFileSync(new URL("../js/pages/setting_device_config.js", import.meta.url), "utf8");
  assert.match(deviceConfig, /param:\s*"RecordFront"[^}]*defaultLabel:\s*"Record Driver Camera"/);
  assert.match(deviceConfig, /param:\s*"RecordAudio"[^}]*defaultLabel:\s*"Record Microphone Audio"/);
  assert.doesNotMatch(deviceConfig, /Record and Upload/);

  for (const lang of ["ko", "en", "zh"]) {
    const strings = readFileSync(new URL(`../js/translations/${lang}.js`, import.meta.url), "utf8");
    assert.doesNotMatch(strings, /\bpair_device\b|\bpair_device_desc\b|comma connect|comma prime/i, lang);
    assert.doesNotMatch(strings, /record_front:.*(Upload|업로드)/, lang);
    assert.doesNotMatch(strings, /record_audio:.*(Upload|업로드)/, lang);
  }
});
