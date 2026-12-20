import test from "node:test";
import assert from "node:assert/strict";

import {
  applyDownloadsSnapshot,
  applySettings,
  createInitialState,
  extensionGateState,
  formatBytes,
  formatEta,
  formatSpeed,
  groupDisplayItems,
  LINK_EXPIRED_MESSAGE,
  reduceQueueEvent,
} from "../state.js";

import {
  createApiClient,
  createSseParser,
  parseSseFrameToEvent,
  resolveConnectionInfo,
} from "../api.js";

test("state.js: snapshot, settings, and formatters", () => {
  let state = createInitialState();
  assert.equal(state.downloads.length, 0);
  assert.equal(state.activeTab, "downloads");

  state = applyDownloadsSnapshot(state, [
    {
      id: "d1",
      title: "Older",
      kind: "video",
      status: "completed",
      total_bytes: 1024,
      downloaded_bytes: 1024,
      created_at: 1000,
    },
    {
      id: "d2",
      title: "Newer",
      kind: "hls",
      status: "downloading",
      total_bytes: 2048,
      downloaded_bytes: 512,
      speed_bps: 1024,
      created_at: 2000,
    },
  ]);

  assert.equal(state.downloads.length, 2);
  assert.equal(state.downloads[0].id, "d2");
  assert.equal(state.downloads[1].id, "d1");

  state = applySettings(state, {
    download_dir: "C:\\Downloads\\Tool53",
    max_concurrent_downloads: 3,
    parts_per_download: 8,
    ffmpeg_path: null,
    server_port: 17845,
    allowed_extension_ids: ["mojnecnfeaohphnjpmliegnkgcjggjeg"],
    max_retries_per_part: 4,
  });
  assert.equal(state.settings.server_port, 17845);

  assert.equal(formatBytes(0), "0 B");
  assert.equal(formatBytes(1536), "1.5 KB");
  assert.equal(formatBytes(1048576), "1.0 MB");
  assert.equal(formatBytes(null), "Unknown");
  assert.equal(formatSpeed(0), "—");
  assert.equal(formatSpeed(2097152), "2.0 MB/s");
  assert.equal(formatEta(125 * 1024, 1024), "2m 05s");
  assert.equal(formatEta(100, 0), "—");
});

test("state.js: reduceQueueEvent handles progress, part_split, link_expired, and delete", () => {
  let state = createInitialState();
  state = reduceQueueEvent(state, {
    type: "download_created",
    download: {
      id: "dl-1",
      title: "Sample Reel",
      kind: "video",
      status: "queued",
      total_bytes: 10000,
      downloaded_bytes: 0,
      created_at: 5000,
    },
  });

  state = reduceQueueEvent(state, {
    type: "progress",
    download_id: "dl-1",
    downloaded_bytes: 4000,
    total_bytes: 10000,
    speed_bps: 2000,
  });
  assert.equal(state.downloadsById["dl-1"].status, "downloading");
  assert.equal(state.downloadsById["dl-1"].downloaded_bytes, 4000);
  assert.equal(state.downloadsById["dl-1"].speed_bps, 2000);

  state = reduceQueueEvent(state, {
    type: "part_split",
    download_id: "dl-1",
    victim_part: 0,
    new_part: 8,
    active_parts: 9,
  });
  assert.equal(state.downloadsById["dl-1"].part_splits, 1);
  assert.equal(state.downloadsById["dl-1"].active_parts, 9);

  state = reduceQueueEvent(state, {
    type: "link_expired",
    download_id: "dl-1",
  });
  assert.equal(state.downloadsById["dl-1"].status, "expired");
  assert.equal(state.downloadsById["dl-1"].error_code, "LINK_EXPIRED");
  assert.equal(state.downloadsById["dl-1"].error_message, LINK_EXPIRED_MESSAGE);

  const groupedExpired = groupDisplayItems(state.downloads);
  assert.equal(groupedExpired.length, 1);
  assert.equal(groupedExpired[0].errorMessage, "videoyu sayfada tekrar oynat");

  state = reduceQueueEvent(state, {
    type: "download_deleted",
    download_id: "dl-1",
  });
  assert.equal(state.downloads.length, 0);
});

test("state.js: paired tracks mux_started -> mux_completed merges into .mp4 display", () => {
  let state = createInitialState();
  state = applyDownloadsSnapshot(state, [
    {
      id: "vid-1",
      title: "YouTube 1080p",
      kind: "video",
      pair_id: "pair-abc",
      pair_role: "video",
      pair_total: 2,
      quality: "1080p",
      status: "downloading",
      total_bytes: 8000,
      downloaded_bytes: 4000,
      speed_bps: 1000,
      file_path: "C:\\Downloads\\Tool53\\YouTube 1080p.video.mp4",
      created_at: 100,
    },
    {
      id: "aud-1",
      title: "YouTube 1080p",
      kind: "audio",
      pair_id: "pair-abc",
      pair_role: "audio",
      pair_total: 2,
      status: "downloading",
      total_bytes: 2000,
      downloaded_bytes: 1000,
      speed_bps: 500,
      file_path: "C:\\Downloads\\Tool53\\YouTube 1080p.audio.m4a",
      created_at: 101,
    },
  ]);

  let items = groupDisplayItems(state.downloads);
  assert.equal(items.length, 1);
  assert.equal(items[0].type, "pair");
  assert.equal(items[0].status, "downloading");
  assert.equal(items[0].downloadedBytes, 5000);
  assert.equal(items[0].totalBytes, 10000);
  assert.equal(items[0].speedBps, 1500);
  assert.equal(items[0].progressPct, 50);
  assert.equal(items[0].isMuxed, false);

  state = reduceQueueEvent(state, { type: "download_completed", download_id: "vid-1" });
  state = reduceQueueEvent(state, { type: "download_completed", download_id: "aud-1" });
  state = reduceQueueEvent(state, {
    type: "mux_started",
    download_id: "vid-1",
    pair_id: "pair-abc",
  });

  items = groupDisplayItems(state.downloads);
  assert.equal(items[0].status, "muxing");
  assert.equal(items[0].progressPct, 100);

  state = reduceQueueEvent(state, {
    type: "mux_completed",
    download_id: "vid-1",
    pair_id: "pair-abc",
    file_path: "C:\\Downloads\\Tool53\\YouTube 1080p.mp4",
    total_bytes: 9850,
  });

  items = groupDisplayItems(state.downloads);
  assert.equal(items.length, 1);
  assert.equal(items[0].status, "completed");
  assert.equal(items[0].isMuxed, true);
  assert.equal(items[0].filePath, "C:\\Downloads\\Tool53\\YouTube 1080p.mp4");
  assert.equal(items[0].totalBytes, 9850);
  assert.equal(items[0].downloadedBytes, 9850);
});

test("api.js: resolveConnectionInfo uses test override and Tauri IPC invoke", async () => {
  const fromOverride = await resolveConnectionInfo({
    testConfig: {
      base_url: "http://127.0.0.1:17845/",
      port: 17845,
      token: "secret-abc",
    },
  });
  assert.equal(fromOverride.baseUrl, "http://127.0.0.1:17845");
  assert.equal(fromOverride.port, 17845);
  assert.equal(fromOverride.token, "secret-abc");

  let calledCmd = null;
  const fromInvoke = await resolveConnectionInfo({
    invoke: async (cmd) => {
      calledCmd = cmd;
      return { base_url: "http://127.0.0.1:19000", port: 19000, token: "ipc-token" };
    },
  });
  assert.equal(calledCmd, "get_connection_info");
  assert.equal(fromInvoke.baseUrl, "http://127.0.0.1:19000");
  assert.equal(fromInvoke.token, "ipc-token");
});

test("api.js: REST helpers send X-Auth-Token and Tauri IPC wrappers forward commands", async () => {
  const calls = [];
  const ipcCalls = [];

  const api = createApiClient({
    invoke: async (cmd, args) => {
      ipcCalls.push({ cmd, args });
      if (cmd === "get_connection_info") {
        return { base_url: "http://127.0.0.1:17845", port: 17845, token: "tok-123" };
      }
      return "ok";
    },
    fetchImpl: async (url, init) => {
      calls.push({ url, init });
      if (url.endsWith("/downloads") && init.method === "GET") {
        return new Response(JSON.stringify({ downloads: [{ id: "1" }] }), { status: 200 });
      }
      if (url.endsWith("/downloads/1/pause")) {
        return new Response(JSON.stringify({ download: { id: "1", status: "paused" } }), { status: 200 });
      }
      if (url.endsWith("/downloads/1/resume")) {
        return new Response(JSON.stringify({ download: { id: "1", status: "queued" } }), { status: 200 });
      }
      if (url.includes("/downloads/1?delete_file=true")) {
        return new Response(JSON.stringify({ deleted: true }), { status: 200 });
      }
      if (url.endsWith("/settings") && init.method === "GET") {
        return new Response(JSON.stringify({ settings: { server_port: 17845 } }), { status: 200 });
      }
      if (url.endsWith("/settings") && init.method === "PUT") {
        return new Response(JSON.stringify({ settings: { server_port: 18000 } }), { status: 200 });
      }
      return new Response("{}", { status: 404 });
    },
  });

  const list = await api.listDownloads();
  assert.equal(list.length, 1);
  const paused = await api.pauseDownload("1");
  assert.equal(paused.status, "paused");
  const resumed = await api.resumeDownload("1");
  assert.equal(resumed.status, "queued");
  const deleted = await api.deleteDownload("1", true);
  assert.equal(deleted.deleted, true);
  const settings = await api.getSettings();
  assert.equal(settings.server_port, 17845);
  const updated = await api.updateSettings({ server_port: 18000 });
  assert.equal(updated.server_port, 18000);

  for (const c of calls) {
    assert.equal(c.init.headers["X-Auth-Token"], "tok-123");
  }

  await api.openDownloadFolder("C:\\Downloads\\Tool53\\video.mp4");
  await api.registerNativeHost();
  await api.prepareExtensionInstall("edge");
  assert.deepEqual(ipcCalls.slice(1), [
    { cmd: "open_download_folder", args: { path: "C:\\Downloads\\Tool53\\video.mp4" } },
    { cmd: "register_native_host", args: undefined },
    { cmd: "prepare_extension_install", args: { browser: "edge" } },
  ]);
});

test("api.js: SSE parser handles fragmented event:/data: frames", () => {
  const frames = [];
  const parser = createSseParser((f) => frames.push(f));

  parser.push(": keepalive\n\nevent: progress\ndata: {\"download_id\":\"a1\",");
  assert.equal(frames.length, 0);
  parser.push("\"downloaded_bytes\":50}\r\n\r\n");
  assert.equal(frames.length, 1);

  const evt = parseSseFrameToEvent(frames[0]);
  assert.equal(evt.type, "progress");
  assert.equal(evt.download_id, "a1");
  assert.equal(evt.downloaded_bytes, 50);
});

test("api.js: connectLiveEvents connects via WebSocket subprotocol and falls back to SSE when WS fails", async () => {
  // Part A: WebSocket works
  let capturedWsUrl = null;
  let capturedProtocols = null;

  class MockWsSuccess {
    constructor(url, protocols) {
      capturedWsUrl = url;
      capturedProtocols = protocols;
      this.listeners = new Map();
      queueMicrotask(() => {
        this.emit("open", {});
        this.emit("message", {
          data: JSON.stringify({ type: "progress", download_id: "ws-1", downloaded_bytes: 77 }),
        });
      });
    }
    addEventListener(type, fn) {
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(fn);
    }
    emit(type, evt) {
      for (const fn of this.listeners.get(type) || []) fn(evt);
    }
    close() {}
  }

  const wsEvents = [];
  const wsStatuses = [];
  const wsClient = createApiClient({
    connectionInfo: { base_url: "http://127.0.0.1:17845", port: 17845, token: "ws-tok" },
    WebSocketImpl: MockWsSuccess,
    fetchImpl: async () => {
      throw new Error("Should not hit SSE when WS succeeds");
    },
  });

  const wsHandle = wsClient.connectLiveEvents({
    onEvent: (e) => wsEvents.push(e),
    onStatusChange: (s) => wsStatuses.push(s),
  });

  await new Promise((r) => setTimeout(r, 20));
  wsHandle.close();

  assert.equal(capturedWsUrl, "ws://127.0.0.1:17845/ws");
  assert.deepEqual(capturedProtocols, ["tool53-auth.ws-tok"]);
  assert.equal(wsEvents.length, 1);
  assert.equal(wsEvents[0].download_id, "ws-1");
  assert.ok(wsStatuses.some((s) => s.mode === "ws" && s.state === "connected"));

  // Part B: WebSocket fails -> automatic SSE fallback
  class MockWsFail {
    constructor() {
      this.listeners = new Map();
      queueMicrotask(() => {
        this.emit("error", new Error("ws rejected"));
        this.emit("close", {});
      });
    }
    addEventListener(type, fn) {
      if (!this.listeners.has(type)) this.listeners.set(type, []);
      this.listeners.get(type).push(fn);
    }
    emit(type, evt) {
      for (const fn of this.listeners.get(type) || []) fn(evt);
    }
    close() {}
  }

  let sseHeaders = null;
  let sseUrl = null;
  const sseEvents = [];
  const sseStatuses = [];

  const sseClient = createApiClient({
    connectionInfo: { base_url: "http://127.0.0.1:17845", port: 17845, token: "sse-tok" },
    WebSocketImpl: MockWsFail,
    fetchImpl: async (url, init) => {
      sseUrl = url;
      sseHeaders = init.headers;
      const encoder = new TextEncoder();
      const chunks = [
        encoder.encode("event: progress\n"),
        encoder.encode('data: {"download_id":"sse-1","downloaded_bytes":120}\n\n'),
        encoder.encode('event: mux_completed\ndata: {"download_id":"sse-1","file_path":"out.mp4"}\n\n'),
      ];
      let idx = 0;
      const stream = new ReadableStream({
        pull(controller) {
          if (idx < chunks.length) {
            controller.enqueue(chunks[idx++]);
          } else {
            controller.close();
          }
        },
      });
      return new Response(stream, {
        status: 200,
        headers: { "Content-Type": "text/event-stream" },
      });
    },
  });

  const sseHandle = sseClient.connectLiveEvents(
    {
      onEvent: (e) => sseEvents.push(e),
      onStatusChange: (s) => sseStatuses.push(s),
    },
    { baseBackoffMs: 5000 },
  );

  await new Promise((r) => setTimeout(r, 30));
  sseHandle.close();

  assert.equal(sseUrl, "http://127.0.0.1:17845/events");
  assert.equal(sseHeaders["X-Auth-Token"], "sse-tok");
  assert.equal(sseEvents.length, 2);
  assert.equal(sseEvents[0].type, "progress");
  assert.equal(sseEvents[0].download_id, "sse-1");
  assert.equal(sseEvents[1].type, "mux_completed");
  assert.equal(sseEvents[1].file_path, "out.mp4");
  assert.ok(sseStatuses.some((s) => s.mode === "sse" && s.state === "connected"));
});

test("state.js: crates/queue events.rs exact wire payloads (download_paused, download_expired, download_failed, settings_updated, mux_completed with {download})", () => {
  let state = createInitialState();

  state = reduceQueueEvent(state, {
    type: "download_queued",
    download: {
      id: "q-1",
      title: "Queue Item",
      kind: "video",
      status: "queued",
      total_bytes: 5000,
      downloaded_bytes: 0,
      speed_bps: 0,
      created_at: 1000,
    },
  });
  assert.equal(state.downloadsById["q-1"].status, "queued");

  state = reduceQueueEvent(state, {
    type: "download_progress",
    id: "q-1",
    status: "downloading",
    downloaded_bytes: 2500,
    total_bytes: 5000,
    speed_bps: 1250,
  });
  assert.equal(state.downloadsById["q-1"].status, "downloading");
  assert.equal(state.downloadsById["q-1"].downloaded_bytes, 2500);
  assert.equal(state.downloadsById["q-1"].speed_bps, 1250);

  state = reduceQueueEvent(state, {
    type: "download_paused",
    download: {
      id: "q-1",
      title: "Queue Item",
      kind: "video",
      status: "paused",
      total_bytes: 5000,
      downloaded_bytes: 2500,
      speed_bps: 999,
      created_at: 1000,
    },
  });
  assert.equal(state.downloadsById["q-1"].status, "paused");
  assert.equal(state.downloadsById["q-1"].speed_bps, 0);

  state = reduceQueueEvent(state, {
    type: "download_failed",
    download: {
      id: "q-1",
      title: "Queue Item",
      kind: "video",
      status: "failed",
      total_bytes: 5000,
      downloaded_bytes: 2500,
      error_code: "HTTP_500",
      error_message: "Upstream error",
      created_at: 1000,
    },
  });
  assert.equal(state.downloadsById["q-1"].status, "failed");
  assert.equal(state.downloadsById["q-1"].error_code, "HTTP_500");
  assert.equal(state.downloadsById["q-1"].error_message, "Upstream error");

  state = reduceQueueEvent(state, {
    type: "download_expired",
    download: {
      id: "q-1",
      title: "Queue Item",
      kind: "video",
      status: "expired",
      total_bytes: 5000,
      downloaded_bytes: 2500,
      error_code: "LINK_EXPIRED",
      error_message: "videoyu sayfada tekrar oynat",
      created_at: 1000,
    },
  });
  assert.equal(state.downloadsById["q-1"].status, "expired");
  assert.equal(state.downloadsById["q-1"].error_code, "LINK_EXPIRED");
  assert.equal(state.downloadsById["q-1"].error_message, LINK_EXPIRED_MESSAGE);

  // Also test mux_completed carrying `{ download, pair_id }` from crates/queue/src/events.rs
  state = applyDownloadsSnapshot(state, [
    {
      id: "p-v",
      title: "Paired",
      kind: "video",
      pair_id: "pair-xyz",
      pair_role: "video",
      status: "completed",
      total_bytes: 4000,
      downloaded_bytes: 4000,
      file_path: "C:\\temp\\v.mp4",
      created_at: 2000,
    },
    {
      id: "p-a",
      title: "Paired",
      kind: "audio",
      pair_id: "pair-xyz",
      pair_role: "audio",
      status: "completed",
      total_bytes: 1000,
      downloaded_bytes: 1000,
      file_path: "C:\\temp\\a.m4a",
      created_at: 2001,
    },
  ]);

  state = reduceQueueEvent(state, {
    type: "mux_started",
    pair_id: "pair-xyz",
    download: {
      id: "p-v",
      pair_id: "pair-xyz",
      status: "muxing",
    },
  });
  assert.equal(state.downloadsById["p-v"].status, "muxing");

  state = reduceQueueEvent(state, {
    type: "mux_completed",
    pair_id: "pair-xyz",
    download: {
      id: "p-v",
      pair_id: "pair-xyz",
      status: "completed",
      file_path: "C:\\Downloads\\Tool53\\Paired.mp4",
      total_bytes: 4950,
      downloaded_bytes: 4950,
    },
  });
  const grouped = groupDisplayItems(state.downloads);
  assert.equal(grouped.length, 1);
  assert.equal(grouped[0].isMuxed, true);
  assert.equal(grouped[0].filePath, "C:\\Downloads\\Tool53\\Paired.mp4");
  assert.equal(grouped[0].totalBytes, 4950);

  state = reduceQueueEvent(state, {
    type: "settings_updated",
    settings: {
      download_dir: "D:\\Videos\\Tool53",
      max_concurrent_downloads: 4,
      parts_per_download: 8,
      ffmpeg_path: "C:\\ffmpeg\\bin\\ffmpeg.exe",
      server_port: 17845,
      allowed_extension_ids: ["mojnecnfeaohphnjpmliegnkgcjggjeg"],
      max_retries_per_part: 5,
    },
  });
  assert.equal(state.settings.download_dir, "D:\\Videos\\Tool53");
  assert.equal(state.settings.max_concurrent_downloads, 4);
  assert.equal(state.settings.max_retries_per_part, 5);
});

test("extensionGateState locks the app only when the extension is definitely missing", () => {
  assert.deepEqual(extensionGateState(null), { block: false, reason: null });
  assert.deepEqual(extensionGateState({ installed: true, connected: false, ever_seen: true }), {
    block: false,
    reason: null,
  });
  assert.deepEqual(extensionGateState({ installed: false, ever_seen: false }), {
    block: true,
    reason: "missing",
  });
  assert.deepEqual(extensionGateState({ installed: false, ever_seen: true }), {
    block: true,
    reason: "stale",
  });
});
