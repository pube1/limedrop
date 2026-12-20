import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";

import { __MESSAGES_FOR_TESTS as MESSAGES, resolveLanguage, setLanguage, t } from "../lib/i18n.js";

test("popup language: Turkish for tr locales, English otherwise", () => {
  assert.equal(resolveLanguage("tr"), "tr");
  assert.equal(resolveLanguage("tr-TR"), "tr");
  assert.equal(resolveLanguage("en-US"), "en");
  assert.equal(resolveLanguage("fr"), "en");
  assert.equal(resolveLanguage("trx"), "en");
});

test("popup texts exist in both languages and fill placeholders", () => {
  assert.deepEqual(Object.keys(MESSAGES.tr).sort(), Object.keys(MESSAGES.en).sort());
  setLanguage("tr");
  assert.equal(t("connectedPort", { port: 17845 }), "Bağlı :17845");
  setLanguage("en");
  assert.equal(t("streamsOther", { n: 3 }), "3 streams");

  const html = readFileSync(new URL("../popup.html", import.meta.url), "utf8");
  const js = readFileSync(new URL("../popup.js", import.meta.url), "utf8");
  const keys = [
    ...[...html.matchAll(/data-i18n="([^"]+)"/g)].map((m) => m[1]),
    ...[...js.matchAll(/\bt\("([a-zA-Z]+)"/g)].map((m) => m[1]),
  ];
  assert.ok(keys.length > 10);
  for (const key of keys) assert.ok(MESSAGES.en[key], `missing popup text ${key}`);
});
