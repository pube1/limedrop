/**
 * Media capture filter, requestId correlation, and chrome.storage.session per-tab TTL store.
 * Zero network fetches or downloads are performed during capture.
 */

import { isHostOrSubdomain, normalizeCapturedStream, stripMimeParams } from "./sites.js";

export const DEFAULT_TTL_MS = 12 * 60 * 1000;
export const PENDING_TTL_MS = 60 * 1000;

const PENDING_PREFIX = "pending:";
const TAB_PREFIX = "tab:";
const REDIRECT_STATUS_CODES = new Set([204, 301, 302, 303, 307, 308]);
const DIRECT_PATH_EXT_RE = /\.(mp4|m3u8|mpd)$/i;
const OCTET_PATH_EXT_RE = /\.(mp4|m4v|m4a|webm|ts|m3u8|mpd)$/i;
const DISPOSITION_EXT_RE = /\.(mp4|m4v|m4a|webm|m3u8|mpd)$/i;
const CAPTURED_HEADER_NAMES = new Map([
  ["cookie", "Cookie"],
  ["referer", "Referer"],
  ["user-agent", "User-Agent"],
  ["origin", "Origin"],
]);

const requestQueues = new Map();
const tabQueues = new Map();

function withKeyedLock(queuesMap, key, fn) {
  const prev = queuesMap.get(key) || Promise.resolve();
  const next = prev.then(fn, fn);
  const tail = next.then(
    () => {
      if (queuesMap.get(key) === tail) {
        queuesMap.delete(key);
      }
    },
    () => {
      if (queuesMap.get(key) === tail) {
        queuesMap.delete(key);
      }
    },
  );
  queuesMap.set(key, tail);
  return next;
}

export function withRequestLock(requestId, fn) {
  return withKeyedLock(requestQueues, String(requestId), fn);
}

export function withTabLock(tabId, fn) {
  return withKeyedLock(tabQueues, String(tabId), fn);
}

export function pendingStorageKey(requestId) {
  return `${PENDING_PREFIX}${requestId}`;
}

export function tabStorageKey(tabId) {
  return `${TAB_PREFIX}${tabId}`;
}

export function isLocalBackendUrl(urlStr) {
  try {
    const u = new URL(urlStr);
    const host = u.hostname.toLowerCase();
    return host === "127.0.0.1" || host === "localhost" || host === "::1" || host === "[::1]";
  } catch {
    return false;
  }
}

function isHttpUrl(urlStr) {
  try {
    const u = new URL(urlStr);
    return u.protocol === "http:" || u.protocol === "https:";
  } catch {
    return false;
  }
}

export function extractCapturedHeaders(requestHeaders = []) {
  const out = {};
  for (const h of requestHeaders || []) {
    if (!h || !h.name) continue;
    const canonical = CAPTURED_HEADER_NAMES.get(String(h.name).toLowerCase());
    if (!canonical) continue;
    const value = h.value ?? "";
    if (!value) continue;
    if (canonical === "Cookie" && out.Cookie) {
      out.Cookie = `${out.Cookie}; ${value}`;
    } else {
      out[canonical] = value;
    }
  }
  return out;
}

export function getHeaderCaseInsensitive(headers = [], targetName) {
  const lower = String(targetName).toLowerCase();
  for (const h of headers || []) {
    if (h && h.name && String(h.name).toLowerCase() === lower) {
      return h.value ?? "";
    }
  }
  return "";
}

export function parseContentDispositionFilename(rawValue) {
  const value = String(rawValue || "");
  if (!value) return "";

  const extMatch = value.match(/filename\*\s*=\s*(?:UTF-8''|utf-8'')([^;\r\n]+)/i);
  if (extMatch) {
    try {
      return decodeURIComponent(extMatch[1].trim().replace(/^["']|["']$/g, ""));
    } catch {
      return extMatch[1].trim().replace(/^["']|["']$/g, "");
    }
  }

  const quotedMatch = value.match(/filename\s*=\s*"([^"]+)"/i);
  if (quotedMatch) return quotedMatch[1].trim();

  const plainMatch = value.match(/filename\s*=\s*([^;\r\n]+)/i);
  if (plainMatch) return plainMatch[1].trim().replace(/^['"]|['"]$/g, "");

  return "";
}

export function parseContentLength(responseHeaders = []) {
  const raw = getHeaderCaseInsensitive(responseHeaders, "content-length");
  if (!raw || !/^\d+$/.test(raw.trim())) return null;
  const num = Number.parseInt(raw.trim(), 10);
  return Number.isFinite(num) && num > 0 ? num : null;
}

export function parseContentRangeTotal(responseHeaders = []) {
  const raw = getHeaderCaseInsensitive(responseHeaders, "content-range");
  if (!raw) return null;
  const match = raw.trim().match(/^bytes\s+\d+-\d+\/(\d+)$/i);
  if (!match) return null;
  const total = Number.parseInt(match[1], 10);
  return Number.isFinite(total) && total > 0 ? total : null;
}

export function matchesMediaFilter({ url, contentType, contentDisposition }) {
  const mime = stripMimeParams(contentType);
  let pathname = "";
  let hostname = "";
  let urlMime = "";
  try {
    const parsed = new URL(url);
    pathname = parsed.pathname;
    hostname = parsed.hostname.toLowerCase();
    urlMime = stripMimeParams(parsed.searchParams.get("mime") || "");
  } catch {
    pathname = String(url || "").split(/[?#]/)[0];
  }
  const filename = parseContentDispositionFilename(contentDisposition);

  // Skip tiny YouTube UI sound effects (e.g., voice-search chimes)
  if (isHostOrSubdomain(hostname, "youtube.com") && pathname.startsWith("/s/search/audio/")) {
    return { matched: false, mime, filename };
  }

  // Skip YouTube SABR/UMP streaming endpoints (plain GET returns 31-byte sabr.malformed_config).
  // YouTube videos are resolved directly via the Rust backend's Innertube endpoint (/resolve/youtube).
  if (
    mime === "application/vnd.yt-ump" ||
    (isHostOrSubdomain(hostname, "googlevideo.com") &&
      (url.includes("sabr=1") || url.includes("ump=1")))
  ) {
    return { matched: false, mime, filename };
  }

  if (
    mime.startsWith("video/") ||
    mime.startsWith("audio/") ||
    mime.includes("mpegurl") ||
    mime.includes("dash+xml")
  ) {
    return { matched: true, mime, filename };
  }

  // Handle YouTube/googlevideo streams where Content-Type may be application/vnd.yt-ump or octet-stream
  if (
    (isHostOrSubdomain(hostname, "googlevideo.com") && pathname.includes("/videoplayback")) ||
    ((mime === "application/octet-stream" || mime === "application/vnd.yt-ump" || mime === "") &&
      (urlMime.startsWith("video/") || urlMime.startsWith("audio/")))
  ) {
    return { matched: true, mime: urlMime || mime, filename };
  }

  if (DIRECT_PATH_EXT_RE.test(pathname)) {
    return { matched: true, mime, filename };
  }

  if (mime === "application/octet-stream" || mime === "") {
    if (OCTET_PATH_EXT_RE.test(pathname) || (filename && DISPOSITION_EXT_RE.test(filename))) {
      return { matched: true, mime, filename };
    }
  }

  return { matched: false, mime, filename };
}

async function pruneStalePending(storage, now, pendingTtlMs) {
  if (!storage || typeof storage.get !== "function") return;
  const all = await storage.get(null);
  if (!all || typeof all !== "object") return;
  const staleKeys = [];
  for (const [key, val] of Object.entries(all)) {
    if (!key.startsWith(PENDING_PREFIX)) continue;
    const ts = val?.timestamp;
    if (typeof ts !== "number" || now - ts > pendingTtlMs) {
      staleKeys.push(key);
    }
  }
  if (staleKeys.length > 0) {
    await storage.remove(staleKeys);
  }
}

export async function pruneExpired(storage, options = {}) {
  if (!storage || typeof storage.get !== "function") return;
  const now = options.now ?? Date.now();
  const ttlMs = options.ttlMs ?? DEFAULT_TTL_MS;
  const pendingTtlMs = options.pendingTtlMs ?? PENDING_TTL_MS;

  const all = await storage.get(null);
  if (!all || typeof all !== "object") return;

  const stalePendingKeys = [];
  const tabIds = [];

  for (const [key, val] of Object.entries(all)) {
    if (key.startsWith(PENDING_PREFIX)) {
      const ts = val?.timestamp;
      if (typeof ts !== "number" || now - ts > pendingTtlMs) {
        stalePendingKeys.push(key);
      }
    } else if (key.startsWith(TAB_PREFIX)) {
      const tabIdStr = key.slice(TAB_PREFIX.length);
      if (tabIdStr !== "") tabIds.push(tabIdStr);
    }
  }

  if (stalePendingKeys.length > 0) {
    await storage.remove(stalePendingKeys);
  }

  for (const tabId of tabIds) {
    await withTabLock(tabId, async () => {
      const tabKey = tabStorageKey(tabId);
      const data = await storage.get(tabKey);
      const entry = data?.[tabKey];
      if (!entry || !Array.isArray(entry.items)) return;

      const kept = entry.items.filter((item) => now - item.capturedAt <= ttlMs);
      if (kept.length === entry.items.length) return;

      if (kept.length === 0) {
        await storage.remove(tabKey);
      } else {
        await storage.set({
          [tabKey]: { updatedAt: now, items: kept },
        });
      }
    });
  }
}

export async function handleBeforeSendHeaders(details, storage, options = {}) {
  if (!details || !details.requestId) return null;
  if (typeof details.tabId !== "number" || details.tabId < 0) return null;
  if (!isHttpUrl(details.url) || isLocalBackendUrl(details.url)) return null;

  const now = options.now ?? Date.now();
  const pendingTtlMs = options.pendingTtlMs ?? PENDING_TTL_MS;

  return withRequestLock(details.requestId, async () => {
    const key = pendingStorageKey(details.requestId);
    const pendingRecord = {
      requestId: details.requestId,
      tabId: details.tabId,
      url: details.url,
      method: details.method || "GET",
      headers: extractCapturedHeaders(details.requestHeaders),
      initiator: details.initiator || details.documentUrl || "",
      timestamp: now,
    };
    await storage.set({ [key]: pendingRecord });
    await pruneStalePending(storage, now, pendingTtlMs);
    return pendingRecord;
  });
}

export async function handleHeadersReceived(details, storage, options = {}) {
  if (!details || !details.requestId) return null;

  const now = options.now ?? Date.now();
  const ttlMs = options.ttlMs ?? DEFAULT_TTL_MS;
  const pendingTtlMs = options.pendingTtlMs ?? PENDING_TTL_MS;
  const getTabInfo = options.getTabInfo;

  return withRequestLock(details.requestId, async () => {
    const key = pendingStorageKey(details.requestId);
    const stored = await storage.get(key);
    const pending = stored?.[key] || null;
    await storage.remove(key);

    const tabId = typeof pending?.tabId === "number" ? pending.tabId : details.tabId;
    if (typeof tabId !== "number" || tabId < 0) return null;
    if (!isHttpUrl(details.url) || isLocalBackendUrl(details.url)) return null;

    const status = details.statusCode;
    if (typeof status === "number") {
      if (status < 200 || status >= 400 || REDIRECT_STATUS_CODES.has(status)) {
        return null;
      }
    }

    const rawContentType = getHeaderCaseInsensitive(details.responseHeaders, "content-type");
    const contentDisposition = getHeaderCaseInsensitive(
      details.responseHeaders,
      "content-disposition",
    );

    const { matched, mime, filename } = matchesMediaFilter({
      url: details.url,
      contentType: rawContentType,
      contentDisposition,
    });
    if (!matched) return null;

    let pageUrl = details.documentUrl || pending?.headers?.Referer || pending?.initiator || "";
    let pageTitle = "";
    if (typeof getTabInfo === "function") {
      try {
        const info = await getTabInfo(tabId);
        if (info?.pageUrl) pageUrl = info.pageUrl;
        if (info?.pageTitle) pageTitle = info.pageTitle;
      } catch {
        // Ignore unavailable tab metadata
      }
    }

    const rawRecord = {
      requestId: details.requestId,
      tabId,
      // Which frame (top page = 0, iframe > 0) loaded the stream, so a click on a
      // video inside an iframe can be matched to that iframe's own streams.
      frameId: typeof details.frameId === "number" ? details.frameId : null,
      rawUrl: details.url,
      headers: pending?.headers || {},
      contentType: rawContentType,
      mime,
      contentDisposition,
      filename,
      contentLength: parseContentLength(details.responseHeaders),
      contentRangeTotal: parseContentRangeTotal(details.responseHeaders),
      pageUrl,
      pageTitle,
      capturedAt: now,
    };

    const normalized = normalizeCapturedStream(rawRecord, options);

    await withTabLock(tabId, async () => {
      const tabKey = tabStorageKey(tabId);
      const data = await storage.get(tabKey);
      const existing = Array.isArray(data?.[tabKey]?.items) ? data[tabKey].items : [];
      const active = existing.filter((item) => now - item.capturedAt <= ttlMs);

      const idx = active.findIndex(
        (item) => item.kind === normalized.kind && item.normalizedUrl === normalized.normalizedUrl,
      );
      if (idx >= 0) {
        active[idx] = {
          ...active[idx],
          ...normalized,
          headers: Object.keys(normalized.headers).length > 0
            ? normalized.headers
            : active[idx].headers,
          capturedAt: now,
        };
      } else {
        active.push(normalized);
      }

      await storage.set({
        [tabKey]: {
          updatedAt: now,
          items: active,
        },
      });
    });

    await pruneStalePending(storage, now, pendingTtlMs);
    return normalized;
  });
}

export async function handleErrorOccurred(details, storage) {
  if (!details || !details.requestId) return;
  await withRequestLock(details.requestId, async () => {
    await storage.remove(pendingStorageKey(details.requestId));
  });
}

export async function getTabStreams(tabId, storage, options = {}) {
  if (typeof tabId !== "number" || tabId < 0) return [];
  const now = options.now ?? Date.now();
  const ttlMs = options.ttlMs ?? DEFAULT_TTL_MS;
  const pendingTtlMs = options.pendingTtlMs ?? PENDING_TTL_MS;

  await pruneStalePending(storage, now, pendingTtlMs);

  return withTabLock(tabId, async () => {
    const tabKey = tabStorageKey(tabId);
    const data = await storage.get(tabKey);
    const entry = data?.[tabKey];
    if (!entry || !Array.isArray(entry.items)) return [];

    const kept = entry.items.filter((item) => now - item.capturedAt <= ttlMs);
    if (kept.length !== entry.items.length) {
      if (kept.length === 0) {
        await storage.remove(tabKey);
      } else {
        await storage.set({
          [tabKey]: { updatedAt: now, items: kept },
        });
      }
    }
    return kept;
  });
}

export async function clearTab(tabId, storage, options = {}) {
  if (typeof tabId !== "number" || tabId < 0) return;
  const now = options.now ?? Date.now();
  const pendingTtlMs = options.pendingTtlMs ?? PENDING_TTL_MS;

  await withTabLock(tabId, async () => {
    await storage.remove(tabStorageKey(tabId));
  });

  if (storage && typeof storage.get === "function") {
    const all = await storage.get(null);
    if (all && typeof all === "object") {
      const toRemove = [];
      for (const [key, val] of Object.entries(all)) {
        if (!key.startsWith(PENDING_PREFIX)) continue;
        if (val?.tabId === tabId || typeof val?.timestamp !== "number" || now - val.timestamp > pendingTtlMs) {
          toRemove.push(key);
        }
      }
      if (toRemove.length > 0) {
        await storage.remove(toRemove);
      }
    }
  }
}
