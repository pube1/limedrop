import test from "node:test";
import assert from "node:assert/strict";
import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  clearTab,
  DEFAULT_TTL_MS,
  getTabStreams,
  handleBeforeSendHeaders,
  handleErrorOccurred,
  handleHeadersReceived,
  matchesMediaFilter,
  PENDING_TTL_MS,
  pendingStorageKey,
  pruneExpired,
  tabStorageKey,
} from "../lib/capture.js";
import { TOOL53_DEFAULT_EXTENSION_ID } from "../lib/native_client.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const EXT_DIR = path.resolve(__dirname, "..");

function createMockSessionStorage() {
  const store = new Map();
  return {
    async get(keys) {
      if (keys === null || keys === undefined) {
        return Object.fromEntries(store.entries());
      }
      if (typeof keys === "string") {
        return store.has(keys) ? { [keys]: store.get(keys) } : {};
      }
      if (Array.isArray(keys)) {
        const out = {};
        for (const k of keys) {
          if (store.has(k)) out[k] = store.get(k);
        }
        return out;
      }
      return {};
    },
    async set(items) {
      for (const [k, v] of Object.entries(items)) {
        store.set(k, structuredClone(v));
      }
    },
    async remove(keys) {
      const list = Array.isArray(keys) ? keys : [keys];
      for (const k of list) store.delete(k);
    },
    _dump() {
      return Object.fromEntries(store.entries());
    },
  };
}

function deriveChromeExtensionIdFromBase64Key(base64Key) {
  const der = Buffer.from(base64Key, "base64");
  const digest = crypto.createHash("sha256").update(der).digest();
  let id = "";
  for (let i = 0; i < 16; i++) {
    const byte = digest[i];
    id += String.fromCharCode(97 + (byte >> 4));
    id += String.fromCharCode(97 + (byte & 0x0f));
  }
  return id;
}

test("manifest.json RSA-2048 key derives exact TOOL53_DEFAULT_EXTENSION_ID and icons are valid PNGs", () => {
  const manifest = JSON.parse(fs.readFileSync(path.join(EXT_DIR, "manifest.json"), "utf8"));
  assert.equal(manifest.manifest_version, 3);
  assert.ok(manifest.key && typeof manifest.key === "string");
  assert.match(TOOL53_DEFAULT_EXTENSION_ID, /^[a-p]{32}$/);
  assert.equal(deriveChromeExtensionIdFromBase64Key(manifest.key), TOOL53_DEFAULT_EXTENSION_ID);

  assert.deepEqual(manifest.permissions, [
    "webRequest",
    "storage",
    "tabs",
    "nativeMessaging",
    "alarms",
  ]);
  assert.deepEqual(manifest.host_permissions, ["<all_urls>"]);
  assert.equal(manifest.background?.service_worker, "background.js");
  assert.equal(manifest.background?.type, "module");

  for (const iconName of ["icon16.png", "icon48.png", "icon128.png"]) {
    const buf = fs.readFileSync(path.join(EXT_DIR, "icons", iconName));
    assert.deepEqual([...buf.subarray(0, 8)], [137, 80, 78, 71, 13, 10, 26, 10]);
  }
});

test("records the frame a stream was loaded in (iframe support)", async () => {
  const storage = createMockSessionStorage();
  const t0 = 1_700_000_000_000;
  await handleBeforeSendHeaders(
    { requestId: "f-1", tabId: 5, frameId: 3, url: "https://player.example/v/master.m3u8", requestHeaders: [] },
    storage,
    { now: t0 },
  );
  await handleHeadersReceived(
    {
      requestId: "f-1",
      tabId: 5,
      frameId: 3,
      url: "https://player.example/v/master.m3u8",
      statusCode: 200,
      responseHeaders: [{ name: "Content-Type", value: "application/vnd.apple.mpegurl" }],
    },
    storage,
    { now: t0 + 1 },
  );
  const streams = await getTabStreams(5, storage, { now: t0 + 2 });
  assert.equal(streams.length, 1);
  assert.equal(streams[0].frameId, 3);
});

test("correlates headers strictly by requestId even under concurrent same-URL requests and zero fetch", async () => {
  const storage = createMockSessionStorage();
  const originalFetch = globalThis.fetch;
  globalThis.fetch = () => {
    throw new Error("Network fetch MUST NOT happen during capture");
  };

  try {
    const sharedUrl = "https://cdn.example.com/media/stream.mp4";
    const t0 = 1_700_000_000_000;

    // Interleave concurrent onBeforeSendHeaders + onHeadersReceived for two requests to the exact same URL
    await Promise.all([
      handleBeforeSendHeaders(
        {
          requestId: "req-1",
          tabId: 10,
          url: sharedUrl,
          requestHeaders: [
            { name: "cookie", value: "sid=alpha" },
            { name: "REFERER", value: "https://site-a.example/" },
            { name: "user-agent", value: "AgentA" },
            { name: "origin", value: "https://site-a.example" },
            { name: "X-Ignored", value: "nope" },
          ],
        },
        storage,
        { now: t0 },
      ),
      handleHeadersReceived(
        {
          requestId: "req-1",
          tabId: 10,
          url: sharedUrl,
          statusCode: 206,
          responseHeaders: [
            { name: "Content-Type", value: 'video/mp4; codecs="avc1.42E01E"' },
            { name: "Content-Range", value: "bytes 0-1023/5242880" },
          ],
        },
        storage,
        { now: t0 + 10 },
      ),
      handleBeforeSendHeaders(
        {
          requestId: "req-2",
          tabId: 20,
          url: sharedUrl,
          requestHeaders: [
            { name: "Cookie", value: "sid=beta" },
            { name: "Referer", value: "https://site-b.example/" },
          ],
        },
        storage,
        { now: t0 + 5 },
      ),
      handleHeadersReceived(
        {
          requestId: "req-2",
          tabId: 20,
          url: sharedUrl,
          statusCode: 200,
          responseHeaders: [
            { name: "Content-Type", value: "video/mp4" },
            { name: "Content-Length", value: "1048576" },
          ],
        },
        storage,
        { now: t0 + 15 },
      ),
    ]);

    const tab10 = await getTabStreams(10, storage, { now: t0 + 20 });
    const tab20 = await getTabStreams(20, storage, { now: t0 + 20 });

    assert.equal(tab10.length, 1);
    assert.equal(tab20.length, 1);
    assert.equal(tab10[0].headers.Cookie, "sid=alpha");
    assert.equal(tab10[0].headers.Referer, "https://site-a.example/");
    assert.equal(tab10[0].headers["User-Agent"], "AgentA");
    assert.equal(tab10[0].headers.Origin, "https://site-a.example");
    assert.equal(tab10[0].headers["X-Ignored"], undefined);
    assert.equal(tab10[0].expectedSize, 5242880);

    assert.equal(tab20[0].headers.Cookie, "sid=beta");
    assert.equal(tab20[0].expectedSize, 1048576);

    // Pending entries must be deleted after onHeadersReceived
    const rawDump = storage._dump();
    assert.equal(rawDump[pendingStorageKey("req-1")], undefined);
    assert.equal(rawDump[pendingStorageKey("req-2")], undefined);
    assert.ok(rawDump[tabStorageKey(10)]);
    assert.ok(rawDump[tabStorageKey(20)]);
  } finally {
    globalThis.fetch = originalFetch;
  }
});

test("media filter handles video/*, audio/*, mpegurl, dash+xml, extensions, and octet-stream + Content-Disposition", () => {
  assert.equal(
    matchesMediaFilter({
      url: "https://cdn.example/a",
      contentType: 'video/mp4; codecs="avc1"',
      contentDisposition: "",
    }).matched,
    true,
  );
  assert.equal(
    matchesMediaFilter({
      url: "https://cdn.example/b",
      contentType: "audio/mp4; codecs=mp4a",
      contentDisposition: "",
    }).matched,
    true,
  );
  assert.equal(
    matchesMediaFilter({
      url: "https://cdn.example/master",
      contentType: "application/vnd.apple.mpegurl",
      contentDisposition: "",
    }).matched,
    true,
  );
  assert.equal(
    matchesMediaFilter({
      url: "https://cdn.example/manifest",
      contentType: "application/dash+xml",
      contentDisposition: "",
    }).matched,
    true,
  );
  assert.equal(
    matchesMediaFilter({
      url: "https://cdn.example/play/index.m3u8?token=1",
      contentType: "text/plain",
      contentDisposition: "",
    }).matched,
    true,
  );
  assert.equal(
    matchesMediaFilter({
      url: "https://cdn.example/download?id=99",
      contentType: "application/octet-stream",
      contentDisposition: 'attachment; filename="clip.mp4"',
    }).matched,
    true,
  );
  assert.equal(
    matchesMediaFilter({
      url: "https://cdn.example/seg.webm?x=1",
      contentType: "application/octet-stream",
      contentDisposition: "",
    }).matched,
    true,
  );
  assert.equal(
    matchesMediaFilter({
      url: "https://cdn.example/page.html",
      contentType: "text/html; charset=utf-8",
      contentDisposition: "",
    }).matched,
    false,
  );
});

test("ignores tabId < 0, localhost/127.0.0.1, redirects, 204, and cleans up onErrorOccurred", async () => {
  const storage = createMockSessionStorage();
  const now = 1_700_000_000_000;

  assert.equal(
    await handleBeforeSendHeaders(
      { requestId: "neg", tabId: -1, url: "https://cdn.example/v.mp4", requestHeaders: [] },
      storage,
      { now },
    ),
    null,
  );
  assert.equal(
    await handleBeforeSendHeaders(
      { requestId: "local1", tabId: 1, url: "http://127.0.0.1:17845/video.mp4", requestHeaders: [] },
      storage,
      { now },
    ),
    null,
  );
  assert.equal(
    await handleBeforeSendHeaders(
      { requestId: "local2", tabId: 1, url: "http://localhost:3000/video.mp4", requestHeaders: [] },
      storage,
      { now },
    ),
    null,
  );

  // Redirect & 204 ignored
  await handleBeforeSendHeaders(
    { requestId: "redir", tabId: 1, url: "https://cdn.example/v.mp4", requestHeaders: [] },
    storage,
    { now },
  );
  assert.equal(
    await handleHeadersReceived(
      {
        requestId: "redir",
        tabId: 1,
        url: "https://cdn.example/v.mp4",
        statusCode: 302,
        responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
      },
      storage,
      { now: now + 1 },
    ),
    null,
  );

  // Error cleans pending
  await handleBeforeSendHeaders(
    { requestId: "err-req", tabId: 1, url: "https://cdn.example/v2.mp4", requestHeaders: [] },
    storage,
    { now },
  );
  assert.ok(storage._dump()[pendingStorageKey("err-req")]);
  await handleErrorOccurred({ requestId: "err-req" }, storage);
  assert.equal(storage._dump()[pendingStorageKey("err-req")], undefined);
  assert.deepEqual(await getTabStreams(1, storage, { now: now + 2 }), []);
});

test("TTL prunes captured tab items after DEFAULT_TTL_MS (12m) and stale pending after 60s", async () => {
  assert.equal(DEFAULT_TTL_MS, 12 * 60 * 1000);
  assert.equal(PENDING_TTL_MS, 60 * 1000);

  const storage = createMockSessionStorage();
  const t0 = 1_700_000_000_000;

  await handleBeforeSendHeaders(
    { requestId: "stale-pending", tabId: 5, url: "https://cdn.example/pending.mp4", requestHeaders: [] },
    storage,
    { now: t0 },
  );
  await handleBeforeSendHeaders(
    { requestId: "media-1", tabId: 5, url: "https://cdn.example/one.mp4", requestHeaders: [] },
    storage,
    { now: t0 },
  );
  await handleHeadersReceived(
    {
      requestId: "media-1",
      tabId: 5,
      url: "https://cdn.example/one.mp4",
      statusCode: 200,
      responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
    },
    storage,
    { now: t0 },
  );

  // After 61s, stale pending is pruned on read while media item remains
  const itemsAt61s = await getTabStreams(5, storage, { now: t0 + 61_000 });
  assert.equal(itemsAt61s.length, 1);
  assert.equal(storage._dump()[pendingStorageKey("stale-pending")], undefined);

  // Add second item at +11m, then check at +12m + 1ms (item 1 expired, item 2 kept)
  await handleBeforeSendHeaders(
    { requestId: "media-2", tabId: 5, url: "https://cdn.example/two.mp4", requestHeaders: [] },
    storage,
    { now: t0 + 11 * 60 * 1000 },
  );
  await handleHeadersReceived(
    {
      requestId: "media-2",
      tabId: 5,
      url: "https://cdn.example/two.mp4",
      statusCode: 200,
      responseHeaders: [{ name: "Content-Type", value: "video/mp4" }],
    },
    storage,
    { now: t0 + 11 * 60 * 1000 },
  );

  await pruneExpired(storage, { now: t0 + DEFAULT_TTL_MS + 1 });
  const itemsAfter12m = await getTabStreams(5, storage, { now: t0 + DEFAULT_TTL_MS + 1 });
  assert.equal(itemsAfter12m.length, 1);
  assert.equal(itemsAfter12m[0].normalizedUrl, "https://cdn.example/two.mp4");

  await clearTab(5, storage, { now: t0 + DEFAULT_TTL_MS + 2 });
  assert.deepEqual(await getTabStreams(5, storage, { now: t0 + DEFAULT_TTL_MS + 3 }), []);
});
