import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import {
  __MESSAGES_FOR_TESTS as MESSAGES,
  detectLanguage,
  resolveLanguage,
  setLanguage,
  t,
} from "../i18n.js";

test("resolveLanguage: Turkish only for tr locales, English for everything else", () => {
  assert.equal(resolveLanguage("tr"), "tr");
  assert.equal(resolveLanguage("tr-TR"), "tr");
  assert.equal(resolveLanguage("TR_tr"), "tr");
  assert.equal(resolveLanguage("en-US"), "en");
  assert.equal(resolveLanguage("de-DE"), "en");
  assert.equal(resolveLanguage(""), "en");
  assert.equal(resolveLanguage(undefined), "en");
});

test("detectLanguage prefers the Windows language from the desktop app", async () => {
  assert.equal(await detectLanguage(async (cmd) => (cmd === "get_system_language" ? "tr" : null)), "tr");
  assert.equal(await detectLanguage(async () => "en"), "en");
  // IPC failure falls back to the WebView language without throwing.
  const lang = await detectLanguage(async () => {
    throw new Error("no ipc");
  });
  assert.ok(lang === "en" || lang === "tr");
});

test("t() translates, fills placeholders and falls back to English", () => {
  setLanguage("tr");
  assert.equal(t("card.pause"), "Duraklat");
  assert.equal(t("stats.active", { n: 3 }), "3 aktif");
  assert.equal(t("no.such.key"), "no.such.key");
  setLanguage("xx");
  assert.equal(t("card.pause"), "Pause");
  setLanguage("en");
});

test("both languages define the same keys and every HTML key exists", () => {
  const en = Object.keys(MESSAGES.en).sort();
  const tr = Object.keys(MESSAGES.tr).sort();
  assert.deepEqual(tr, en);

  const html = readFileSync(new URL("../index.html", import.meta.url), "utf8");
  const used = [...html.matchAll(/data-i18n(?:-[a-z-]+)?="([^"]+)"/g)].map((m) => m[1]);
  assert.ok(used.length > 20);
  for (const key of used) {
    assert.ok(MESSAGES.en[key], `index.html uses missing key ${key}`);
  }

  const app = readFileSync(new URL("../app.js", import.meta.url), "utf8");
  for (const m of app.matchAll(/\bt\("([a-zA-Z.]+)"/g)) {
    assert.ok(MESSAGES.en[m[1]], `app.js uses missing key ${m[1]}`);
  }
});
