import assert from "node:assert/strict";
import test from "node:test";
import { translateHistory, translateHistoryBody, translatePreview } from "../src/features/tools/git_translation.js";

const commit = { hash: "abc123456", subject: "Improve preview", body: "Keep the original.\n\nCo-authored-by: Demo <demo@example.invalid>" };
const preview = (changes = {}) => ({ branch: "main", commits: [commit], ...changes });

function mockServices(t, published = commit, translate = () => ({ responseStatus: 200, responseData: { translatedText: "한글 번역" } })) {
  const requests = [];
  t.mock.method(globalThis, "fetch", async (url, options) => {
    assert.equal(options.credentials, "omit");
    assert.equal(options.referrerPolicy, "no-referrer");
    assert.equal(options.redirect, "error");
    requests.push(url);
    const { origin, searchParams } = new URL(url);
    if (origin === "https://api.github.com") {
      return Response.json([{ sha: published.hash.padEnd(40, "0"), commit: { message: published.subject + "\n\n" + published.body } }]);
    }
    assert.equal(origin, "https://api.mymemory.translated.net");
    assert.equal(searchParams.get("langpair"), "en|ko");
    return Response.json(translate(searchParams.get("q")));
  });
  return requests;
}

test("only matching public English title and body are sent, never author trailers", async t => {
  const requests = mockServices(t);
  const changes = [];
  await translatePreview(preview(), 0, () => true, (...args) => changes.push(args));
  assert.deepEqual(requests.slice(1).map(url => new URL(url).searchParams.get("q")), ["Improve preview", "Keep the original."]);
  assert.deepEqual(changes, [[0, "subject", "한글 번역"], [0, "body", "한글 번역\n\nCo-authored-by: Demo <demo@example.invalid>"]]);
  await translatePreview(preview(), 0, () => true, () => {});
  assert.equal(requests.filter(url => url.includes("mymemory")).length, 2);
});

test("skip Korean, other branches, unpublished and modified messages", async t => {
  const requests = mockServices(t);
  const changes = [];
  const translate = data => translatePreview(data, 0, () => true, (...args) => changes.push(args));
  await translate(preview({ branch: "other" }));
  await translate(preview({ commits: [{ ...commit, subject: "UI 수정", body: "Git 변경" }] }));
  assert.equal(requests.length, 0);
  await translate(preview({ commits: [{ ...commit, hash: "deafbeef" }, { ...commit, body: "Private text" }] }));
  assert.equal(requests.length, 1);
  assert.deepEqual(changes, []);
  assert.equal(requests[0], "https://api.github.com/repos/ssikssik/ssikssik-pilot/commits?sha=main&per_page=30&page=1");
});

test("long paragraphs respect the byte limit and keep URLs out of the translator", async t => {
  const long = { ...commit, subject: "긴 메시지", body: "Allow ← and → ".repeat(70).trim() + "\n\nSee https://example.org" };
  const requests = mockServices(t, long);
  const changes = [];
  await translatePreview(preview({ commits: [long] }), 0, () => true, (...args) => changes.push(args));
  const chunks = requests.slice(1).map(url => new URL(url).searchParams.get("q"));
  assert.ok(chunks.length > 1);
  assert.ok(chunks.every(chunk => Buffer.byteLength(chunk) <= 500));
  assert.equal(chunks.join(" "), long.body.split("\n")[0]);
  assert.ok(changes[0][2].endsWith("See https://example.org"));
});

test("offline, quota errors and stale dialogs leave originals intact", async t => {
  const data = { ...commit, subject: "Another update" };
  const requests = mockServices(t, data, () => ({ responseStatus: 429, quotaFinished: true }));
  const changes = [];
  const run = active => translatePreview(preview({ commits: [data] }), 0, active, (...args) => changes.push(args));
  await run(() => true);
  assert.equal(requests.length, 2);
  await run(() => false);
  assert.equal(requests.filter(url => url.includes("mymemory")).length, 1);
  globalThis.fetch.mock.mockImplementation(() => { throw new Error("offline"); });
  await run(() => true);
  assert.deepEqual(changes, []);
});

test("an untranslated identifier does not block the English description", async t => {
  const message = { ...commit, subject: "Jetlink", body: "Improve model switching." };
  mockServices(t, message, q => ({ responseStatus: 200, responseData: { translatedText: q === "Jetlink" ? q : "모델 전환 개선" } }));
  const changes = [];
  await translatePreview(preview({ commits: [message] }), 0, () => true, (...args) => changes.push(args));
  assert.deepEqual(changes, [[0, "body", "모델 전환 개선"]]);
});

test("history translates only the matching public subject even if the commit has a body", async t => {
  const published = { ...commit, subject: "Improve the history picker" };
  const requests = mockServices(t, published);
  const rows = [
    { hash: "deafbeef", message: "Private commit" },
    { hash: published.hash, message: "Changed local title" },
    { hash: published.hash, message: published.subject },
  ];
  const changes = [];
  await translateHistory(rows, { branch: "main", behind: 29 }, () => true, (...args) => changes.push(args));
  assert.deepEqual(changes, [[2, "subject", "한글 번역"]]);
  assert.deepEqual(requests.slice(0, 2).map(url => new URL(url).searchParams.get("page")), ["1", "2"]);
  assert.deepEqual(requests.slice(2).map(url => new URL(url).searchParams.get("q")), [published.subject]);
  assert.equal(rows[2].message, published.subject);
});

test("history uses the installed revision offset and stops when the picker closes", async t => {
  const requests = mockServices(t);
  const rows = [{ hash: commit.hash, message: commit.subject }];
  const changes = [];
  const update = (...args) => changes.push(args);
  await translateHistory(rows, { branch: "local" }, () => true, update);
  assert.equal(requests.length, 0);
  await translateHistory(rows, { branch: "main", behind: 63 }, () => false, update);
  assert.equal(requests.length, 1);
  assert.equal(new URL(requests[0]).searchParams.get("page"), "3");
  assert.deepEqual(changes, []);
});

test("history shares the public lookup but translates only the selected and verified body", async t => {
  const entry = { ...commit, subject: "Review commits", body: "Preserve the list position." };
  const requests = mockServices(t, entry);
  const pages = new Map();
  const repo = { branch: "main", behind: 29 };
  const changes = [];
  await translateHistory([{ hash: "1111", message: "수정" }, { hash: entry.hash, message: entry.subject }],
    repo, () => true, () => {}, pages);
  const translate = (message, active = () => true) =>
    translateHistoryBody(message, 1, repo, active, text => changes.push(text), pages);
  await translate({ ...entry, body: "Private local description" });
  await translate(entry, () => false);
  assert.deepEqual(changes, []);
  await translate(entry);
  assert.deepEqual(changes, ["한글 번역"]);
  assert.equal(requests.filter(url => url.includes("api.github.com")).length, 2);
  assert.deepEqual(requests.filter(url => url.includes("mymemory")).map(url => new URL(url).searchParams.get("q")),
    [entry.subject, entry.body]);
});

test("history keeps bullet points separate and joins wrapped descriptions", async t => {
  const entry = { ...commit, subject: "변경 내역", body: "- Update the\n  list layout.\n- Show the details." };
  const requests = mockServices(t, entry);
  const changes = [];
  await translateHistoryBody(entry, 0, { branch: "main" }, () => true, text => changes.push(text));
  assert.deepEqual(changes, ["- 한글 번역\n- 한글 번역"]);
  assert.deepEqual(requests.slice(1).map(url => new URL(url).searchParams.get("q")), ["Update the list layout.", "Show the details."]);
});

test("ssikssik-rust translates matching public commits against the ssikssik-rust feed without leaking other branches", async t => {
  const entry = { hash: "def456789", subject: "Fix boot spinner", body: "Preserve recovery fallback." };
  const requests = mockServices(t, entry);
  const previewChanges = [];
  await translatePreview(preview({ branch: "ssikssik-rust", commits: [entry] }), 0, () => true, (...args) => previewChanges.push(args));
  assert.equal(requests[0], "https://api.github.com/repos/ssikssik/ssikssik-pilot/commits?sha=ssikssik-rust&per_page=30&page=1");
  assert.deepEqual(previewChanges, [[0, "subject", "한글 번역"], [0, "body", "한글 번역"]]);

  const historyChanges = [];
  const pages = new Map();
  await translateHistory([{ hash: entry.hash, message: entry.subject }], { branch: "ssikssik-rust", behind: 0 }, () => true, (...args) => historyChanges.push(args), pages);
  assert.deepEqual(historyChanges, [[0, "subject", "한글 번역"]]);
  // Reusing the same page cache across branches must not mix main and ssikssik-rust feeds.
  await translateHistory([{ hash: entry.hash, message: entry.subject }], { branch: "main", behind: 0 }, () => true, () => {}, pages);
  assert.equal(requests.filter(url => url.includes("sha=ssikssik-rust")).length, 2);
  assert.equal(requests.filter(url => url.includes("sha=main")).length, 1);

  const beforeSkip = requests.length;
  await translatePreview(preview({ branch: "ssikssik-rust-sub", commits: [entry] }), 0, () => true, () => {});
  assert.equal(requests.length, beforeSkip);
});
