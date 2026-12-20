/**
 * HTTP client for communicating with the local Limedrop Rust backend (127.0.0.1).
 */

import { ensurePaired } from "./native_client.js";

export const LINK_EXPIRED_MESSAGE = "videoyu sayfada tekrar oynat";

function isConnectionError(err) {
  if (!err) return false;
  if (err instanceof TypeError) return true;
  const msg = String(err.message || err).toLowerCase();
  const code = String(err.code || err.cause?.code || "").toUpperCase();
  return (
    code === "ECONNREFUSED" ||
    code === "ECONNRESET" ||
    msg.includes("econnrefused") ||
    msg.includes("failed to fetch") ||
    msg.includes("fetch failed") ||
    msg.includes("networkerror") ||
    msg.includes("connection refused")
  );
}

export function buildDownloadPayload(stream, options = {}) {
  const payload = {
    url: stream.normalizedUrl || stream.url,
    headers: stream.headers || {},
    title: stream.title || "video",
    kind: stream.kind || "video",
  };

  if (options.pairId) {
    payload.pair_id = options.pairId;
    payload.pair_role = options.pairRole || (stream.kind === "audio" ? "audio" : "video");
    payload.pair_total = options.pairTotal ?? 2;
  }

  if (stream.pageUrl) payload.page_url = stream.pageUrl;
  if (stream.videoId) payload.video_id = stream.videoId;
  if (typeof stream.expectedSize === "number" && stream.expectedSize > 0) {
    payload.expected_size = stream.expectedSize;
  }
  if (stream.quality) payload.quality = stream.quality;
  if (stream.fallbackUrl) payload.fallback_url = stream.fallbackUrl;

  return payload;
}

async function parseJsonSafe(resp) {
  try {
    return await resp.json();
  } catch {
    return null;
  }
}

function makeExpiredError(status, detail) {
  const err = new Error(
    detail && String(detail).includes(LINK_EXPIRED_MESSAGE)
      ? detail
      : `${LINK_EXPIRED_MESSAGE} (${status || "LINK_EXPIRED"})`,
  );
  err.code = "LINK_EXPIRED";
  err.status = status;
  return err;
}

async function fetchWithAutoRepair(path, initFactory, deps = {}) {
  const fetchImpl = deps.fetchImpl ?? globalThis.fetch;
  const runtime = deps.runtime;
  const storageLocal = deps.storageLocal;

  let auth = await ensurePaired({ runtime, storageLocal });
  let resp;
  let shouldRepair = false;

  try {
    resp = await fetchImpl(`${auth.baseUrl}${path}`, initFactory(auth));
    if (resp.status === 401) {
      shouldRepair = true;
    }
  } catch (err) {
    if (!isConnectionError(err)) throw err;
    shouldRepair = true;
  }

  if (shouldRepair) {
    auth = await ensurePaired({ runtime, storageLocal, forceRefresh: true });
    resp = await fetchImpl(`${auth.baseUrl}${path}`, initFactory(auth));
  }

  return { resp, auth };
}

export async function sendDownload(options = {}) {
  const { stream, pairId, pairRole, pairTotal, runtime, storageLocal, fetchImpl } = options;
  const payload = buildDownloadPayload(stream, { pairId, pairRole, pairTotal });
  const body = JSON.stringify(payload);

  const { resp } = await fetchWithAutoRepair(
    "/download",
    (auth) => ({
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Auth-Token": auth.token,
      },
      body,
    }),
    { runtime, storageLocal, fetchImpl },
  );

  const data = await parseJsonSafe(resp);

  if (
    resp.status === 403 ||
    resp.status === 410 ||
    data?.error === "LINK_EXPIRED" ||
    data?.error_code === "LINK_EXPIRED"
  ) {
    throw makeExpiredError(resp.status, data?.message);
  }

  if (!resp.ok) {
    const err = new Error(data?.message || data?.error || `HTTP ${resp.status}`);
    err.status = resp.status;
    err.code = data?.error_code || data?.error || "HTTP_ERROR";
    throw err;
  }

  return data;
}

export async function downloadEntry(entry, deps = {}) {
  if (!entry) throw new Error("Missing download entry");
  if (entry.type === "pair") {
    const videoRes = await sendDownload({
      ...deps,
      stream: entry.video,
      pairId: entry.pairId,
      pairRole: "video",
      pairTotal: 2,
    });
    const audioRes = await sendDownload({
      ...deps,
      stream: entry.audio,
      pairId: entry.pairId,
      pairRole: "audio",
      pairTotal: 2,
    });
    return {
      type: "pair",
      pairId: entry.pairId,
      results: [videoRes, audioRes],
    };
  }

  const result = await sendDownload({
    ...deps,
    stream: entry.stream,
  });
  return {
    type: "single",
    result,
  };
}

export async function resolveYouTube(pageUrl, deps = {}) {
  const body = JSON.stringify({ url: pageUrl });
  const { resp } = await fetchWithAutoRepair(
    "/resolve/youtube",
    (auth) => ({
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Auth-Token": auth.token,
      },
      body,
    }),
    deps,
  );

  const data = await parseJsonSafe(resp);
  if (!resp.ok) {
    const err = new Error(data?.message || data?.error || `YouTube resolve failed (HTTP ${resp.status})`);
    err.code = data?.error || "youtube_resolve_failed";
    err.videoId = data?.video_id || null;
    err.title = data?.title || null;
    throw err;
  }
  return data;
}

/**
 * Tells the desktop app that the extension is installed and running.
 * The app blocks itself until it has heard from the extension at least once.
 */
export async function sendHeartbeat(deps = {}) {
  const body = JSON.stringify({ version: deps.version || "" });
  const { resp } = await fetchWithAutoRepair(
    "/extension/heartbeat",
    (auth) => ({
      method: "POST",
      headers: {
        "Content-Type": "application/json",
        "X-Auth-Token": auth.token,
      },
      body,
    }),
    deps,
  );
  if (!resp.ok) {
    throw new Error(`Heartbeat failed: HTTP ${resp.status}`);
  }
  return parseJsonSafe(resp);
}

export async function checkBackendHealth(deps = {}) {
  const fetchImpl = deps.fetchImpl ?? globalThis.fetch;
  const auth = await ensurePaired({
    runtime: deps.runtime,
    storageLocal: deps.storageLocal,
  });
  const resp = await fetchImpl(`${auth.baseUrl}/health`, { method: "GET" });
  if (!resp.ok) {
    throw new Error(`Health check failed: HTTP ${resp.status}`);
  }
  const health = await parseJsonSafe(resp);
  return { ok: true, auth, health };
}
