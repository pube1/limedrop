import test from "node:test";
import assert from "node:assert/strict";

import {
  buildDownloadPayload,
  downloadEntry,
  LINK_EXPIRED_MESSAGE,
  sendDownload,
  sendHeartbeat,
} from "../lib/api_client.js";
import { ensurePaired, NATIVE_HOST_NAME } from "../lib/native_client.js";

function createMockLocalStorage(initial = {}) {
  const map = new Map(Object.entries(initial));
  return {
    async get(key) {
      if (typeof key === "string") {
        return map.has(key) ? { [key]: structuredClone(map.get(key)) } : {};
      }
      return Object.fromEntries(map.entries());
    },
    async set(obj) {
      for (const [k, v] of Object.entries(obj)) {
        map.set(k, structuredClone(v));
      }
    },
    async remove(key) {
      map.delete(key);
    },
  };
}

test("ensurePaired invokes Native Messaging host and caches authConfig in storage.local", async () => {
  const storageLocal = createMockLocalStorage();
  let calls = 0;
  const runtime = {
    async sendNativeMessage(host, msg) {
      calls += 1;
      assert.equal(host, NATIVE_HOST_NAME);
      assert.deepEqual(msg, { type: "pair" });
      return {
        ok: true,
        token: "tok-123",
        port: 17845,
        base_url: "http://127.0.0.1:17845",
      };
    },
  };

  const first = await ensurePaired({ runtime, storageLocal });
  const second = await ensurePaired({ runtime, storageLocal });

  assert.equal(calls, 1);
  assert.deepEqual(first, {
    token: "tok-123",
    port: 17845,
    baseUrl: "http://127.0.0.1:17845",
  });
  assert.deepEqual(second, first);

  const refreshed = await ensurePaired({ runtime, storageLocal, forceRefresh: true });
  assert.equal(calls, 2);
  assert.equal(refreshed.token, "tok-123");
});

test("buildDownloadPayload maps fallbackUrl -> fallback_url and pair metadata", () => {
  const payload = buildDownloadPayload(
    {
      normalizedUrl: "https://rr1.googlevideo.com/videoplayback?id=abc",
      fallbackUrl: "https://rr1.googlevideo.com/videoplayback?id=abc&range=0-999",
      headers: { Cookie: "a=b", Referer: "https://www.youtube.com/" },
      title: "My Video",
      kind: "video",
      pageUrl: "https://www.youtube.com/watch?v=abc",
      videoId: "abc",
      expectedSize: 1000,
      quality: "1080p",
    },
    { pairId: "550e8400-e29b-41d4-a716-446655440000", pairRole: "video", pairTotal: 2 },
  );

  assert.equal(payload.fallback_url, "https://rr1.googlevideo.com/videoplayback?id=abc&range=0-999");
  assert.equal(payload.pair_id, "550e8400-e29b-41d4-a716-446655440000");
  assert.equal(payload.pair_role, "video");
  assert.equal(payload.pair_total, 2);
  assert.equal(payload.expected_size, 1000);
});

test("sendDownload auto-repairs on 401 and on connection refused, and sends paired tracks", async () => {
  const storageLocal = createMockLocalStorage({
    authConfig: {
      token: "stale-token",
      port: 17845,
      baseUrl: "http://127.0.0.1:17845",
    },
  });

  let pairCalls = 0;
  const runtime = {
    async sendNativeMessage() {
      pairCalls += 1;
      if (pairCalls === 1) {
        return { ok: true, token: "fresh-token", port: 17845, base_url: "http://127.0.0.1:17845" };
      }
      return { ok: true, token: "new-port-token", port: 17846, base_url: "http://127.0.0.1:17846" };
    },
  };

  const requests = [];
  const fetch401ThenOk = async (url, init) => {
    requests.push({ url, token: init.headers["X-Auth-Token"], body: JSON.parse(init.body) });
    if (init.headers["X-Auth-Token"] === "stale-token") {
      return new Response(JSON.stringify({ error: "unauthorized" }), { status: 401 });
    }
    return new Response(JSON.stringify({ id: "dl-1", reattached: false }), { status: 201 });
  };

  const res1 = await sendDownload({
    stream: {
      normalizedUrl: "https://cdn.example/v.mp4",
      headers: { Referer: "https://example.com/" },
      title: "Test",
      kind: "video",
    },
    runtime,
    storageLocal,
    fetchImpl: fetch401ThenOk,
  });

  assert.equal(res1.id, "dl-1");
  assert.equal(pairCalls, 1);
  assert.equal(requests.length, 2);
  assert.equal(requests[1].token, "fresh-token");

  // Simulate backend restart on new port (17845 throws TypeError -> re-pairs to 17846)
  const pairRequests = [];
  const fetchConnErrThenPair = async (url, init) => {
    pairRequests.push({ url, token: init.headers["X-Auth-Token"], body: JSON.parse(init.body) });
    if (url.startsWith("http://127.0.0.1:17845")) {
      throw new TypeError("fetch failed: ECONNREFUSED");
    }
    return new Response(JSON.stringify({ id: "dl-pair", reattached: false }), { status: 201 });
  };

  const pairRes = await downloadEntry(
    {
      type: "pair",
      pairId: "550e8400-e29b-41d4-a716-446655440000",
      video: {
        normalizedUrl: "https://cdn.example/v.mp4",
        kind: "video",
        title: "PairVideo",
        headers: {},
      },
      audio: {
        normalizedUrl: "https://cdn.example/a.mp4",
        kind: "audio",
        title: "PairVideo",
        headers: {},
      },
    },
    {
      runtime,
      storageLocal,
      fetchImpl: fetchConnErrThenPair,
    },
  );

  assert.equal(pairRes.type, "pair");
  assert.equal(pairCalls, 2);
  const postedBodies = pairRequests.filter((r) => r.url.startsWith("http://127.0.0.1:17846"));
  assert.equal(postedBodies.length, 2);
  assert.deepEqual(
    postedBodies.map((r) => r.body.pair_role),
    ["video", "audio"],
  );
  assert.equal(postedBodies[0].body.pair_total, 2);
});

test("sendDownload surfaces 'videoyu sayfada tekrar oynat' on 403/410 or LINK_EXPIRED", async () => {
  const storageLocal = createMockLocalStorage({
    authConfig: {
      token: "tok",
      port: 17845,
      baseUrl: "http://127.0.0.1:17845",
    },
  });

  await assert.rejects(
    () =>
      sendDownload({
        stream: { normalizedUrl: "https://cdn.example/v.mp4", kind: "video", title: "Expired" },
        storageLocal,
        fetchImpl: async () => new Response(JSON.stringify({ error: "Forbidden" }), { status: 403 }),
      }),
    (err) => {
      assert.equal(err.code, "LINK_EXPIRED");
      assert.ok(err.message.includes(LINK_EXPIRED_MESSAGE));
      return true;
    },
  );

  await assert.rejects(
    () =>
      sendDownload({
        stream: { normalizedUrl: "https://cdn.example/v.mp4", kind: "video", title: "Gone" },
        storageLocal,
        fetchImpl: async () =>
          new Response(JSON.stringify({ error_code: "LINK_EXPIRED" }), { status: 410 }),
      }),
    (err) => {
      assert.equal(err.code, "LINK_EXPIRED");
      assert.ok(err.message.includes(LINK_EXPIRED_MESSAGE));
      return true;
    },
  );
});

test("sendHeartbeat reports the extension version to the desktop app", async () => {
  const storageLocal = createMockLocalStorage({
    authConfig: { token: "tok-hb", port: 17845, baseUrl: "http://127.0.0.1:17845" },
  });
  const calls = [];
  const fetchImpl = async (url, init) => {
    calls.push({ url, init });
    return new Response(JSON.stringify({ installed: true, connected: true }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  };

  const res = await sendHeartbeat({ version: "0.1.0", storageLocal, fetchImpl, runtime: {} });

  assert.equal(res.installed, true);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, "http://127.0.0.1:17845/extension/heartbeat");
  assert.equal(calls[0].init.method, "POST");
  assert.equal(calls[0].init.headers["X-Auth-Token"], "tok-hb");
  assert.deepEqual(JSON.parse(calls[0].init.body), { version: "0.1.0" });
});
