/**
 * Chrome MV3 Service Worker:
 * - Captures media requests via webRequest using strict requestId correlation
 * - Stores records in chrome.storage.session per tabId with 12-minute TTL
 * - Performs zero network fetches during capture
 * - Auto-pairs with native messaging host on install/startup
 */

import {
  clearTab,
  getTabStreams,
  handleBeforeSendHeaders,
  handleErrorOccurred,
  handleHeadersReceived,
  pruneExpired,
} from "./lib/capture.js";
import { ensurePaired } from "./lib/native_client.js";
import { isHostOrSubdomain, normalizeCapturedStream } from "./lib/sites.js";
import { groupStreamsIntoEntries, preferEntriesFromFrame } from "./lib/pairing.js";
import { downloadEntry, resolveYouTube, sendHeartbeat } from "./lib/api_client.js";
import { matchTikTokEntry } from "./lib/tiktok_match.js";

const TTL_ALARM_NAME = "tool53-ttl-prune";
const PRESERVE_RANGE_KEY = "preserveRange";

function extractPageVideoIdHint(pageUrl) {
  try {
    const u = new URL(pageUrl);
    const host = u.hostname.toLowerCase();
    if (isHostOrSubdomain(host, "instagram.com")) {
      const m = u.pathname.match(/\/(?:reel|reels|p|tv)\/([A-Za-z0-9_-]+)/);
      if (m) return `ig_${m[1]}`;
    }
    if (isHostOrSubdomain(host, "x.com") || isHostOrSubdomain(host, "twitter.com")) {
      const m = u.pathname.match(/\/status\/(\d+)/);
      if (m) return `tw_${m[1]}`;
    }
    if (isHostOrSubdomain(host, "tiktok.com")) {
      const m = u.pathname.match(/\/video\/(\d+)/);
      if (m) return `tt_${m[1]}`;
    }
    if (isHostOrSubdomain(host, "youtube.com") || host === "youtu.be") {
      const v = u.searchParams.get("v");
      if (v) return v;
    }
  } catch {
    // Ignore invalid URL
  }
  return null;
}

function entryVideoId(entry) {
  if (entry.type === "pair") {
    return entry.video?.videoId || entry.audio?.videoId || null;
  }
  return entry.stream?.videoId || null;
}

function isXAudioOnlyPlaylist(entry) {
  if (entry.type !== "single" || entry.stream?.site !== "x" || entry.stream?.kind !== "hls") {
    return false;
  }
  const u = String(entry.stream.normalizedUrl || "").toLowerCase();
  return u.includes("/aud/") || u.includes("/mp4a/") || u.includes("/aac/");
}

function isXMasterPlaylist(entry) {
  if (entry.type !== "single" || entry.stream?.site !== "x" || entry.stream?.kind !== "hls") {
    return false;
  }
  if (isXAudioOnlyPlaylist(entry)) return false;
  const u = String(entry.stream.normalizedUrl || "").toLowerCase();
  // X master playlists live under /pl/<name>.m3u8 and do not contain /vid/avc1/ or /aud/mp4a/ sub-playlist segments
  return u.includes("/pl/") && !u.includes("/vid/") && !u.includes("/aud/") && !/\/\d{3,4}x\d{3,4}\//.test(u);
}

function entryKindPriority(entry) {
  // On X/Twitter, HLS (.m3u8) master playlists contain full video+audio;
  // audio-only sub-playlists and raw /vid/ or /aud/ .mp4 segments must never outrank them.
  if (entry.type === "single" && entry.stream?.site === "x" && entry.stream?.kind === "hls") {
    if (isXAudioOnlyPlaylist(entry)) return 0;
    return isXMasterPlaylist(entry) ? 5 : 4;
  }
  if (entry.type === "pair") return 3;
  const k = entry.stream?.kind;
  if (k === "video" || k === "hls" || k === "dash") return 2;
  return 1;
}

function matchEntryForVideo(entries, message) {
  if (!entries.length) return { entry: null, matchedBy: "none" };

  const src = String(message.videoSrc || "");
  if (src && (src.startsWith("http://") || src.startsWith("https://"))) {
    const srcNoQuery = src.split("?")[0];
    const direct = entries.find((e) => {
      if (e.type === "pair") {
        return (
          e.video?.rawUrl === src ||
          e.video?.normalizedUrl === src ||
          e.video?.normalizedUrl?.split("?")[0] === srcNoQuery
        );
      }
      return (
        e.stream?.rawUrl === src ||
        e.stream?.normalizedUrl === src ||
        e.stream?.normalizedUrl?.split("?")[0] === srcNoQuery
      );
    });
    if (direct) return { entry: direct, matchedBy: "direct_src" };
  }

  // Exact TikTok hints from the page's own data (tt_bridge.js). When we know
  // which video was clicked, never fall back to guessing: the other candidates
  // are preloaded neighbours in the feed.
  const tiktok = matchTikTokEntry(entries, message.ttFiles, message.ttItemId);
  if (tiktok) return tiktok;

  // Exact Instagram React-fiber hints: match by asset_id / xpv_asset_id or CDN URL stem
  const igAssetIds = Array.isArray(message.igAssetIds)
    ? message.igAssetIds.map((id) => String(id).trim()).filter(Boolean)
    : [];
  if (igAssetIds.length > 0) {
    const idSet = new Set(igAssetIds.flatMap((id) => [id, `ig_${id}`]));
    const byAsset = entries.filter((e) => {
      const vid = entryVideoId(e);
      if (vid && idSet.has(vid)) return true;
      const vUrl = e.type === "pair" ? e.video?.rawUrl || "" : e.stream?.rawUrl || "";
      const aUrl = e.type === "pair" ? e.audio?.rawUrl || "" : "";
      return igAssetIds.some((id) => vUrl.includes(id) || aUrl.includes(id));
    });
    if (byAsset.length > 0) {
      byAsset.sort((a, b) => entryKindPriority(b) - entryKindPriority(a) || (b.capturedAt || 0) - (a.capturedAt || 0));
      return { entry: byAsset[0], matchedBy: "ig_asset_id" };
    }
  }

  const igUrls = Array.isArray(message.igUrls)
    ? message.igUrls.map((u) => String(u).split("?")[0]).filter(Boolean)
    : [];
  if (igUrls.length > 0) {
    const byIgUrl = entries.filter((e) => {
      const vBase = (e.type === "pair" ? e.video?.normalizedUrl : e.stream?.normalizedUrl || "").split("?")[0];
      const aBase = (e.type === "pair" ? e.audio?.normalizedUrl : "").split("?")[0];
      return igUrls.some((u) => (vBase && vBase === u) || (aBase && aBase === u));
    });
    if (byIgUrl.length > 0) {
      byIgUrl.sort((a, b) => entryKindPriority(b) - entryKindPriority(a) || (b.capturedAt || 0) - (a.capturedAt || 0));
      return { entry: byIgUrl[0], matchedBy: "ig_url" };
    }
  }

  const posterVideoId = String(message.posterVideoId || "").trim();
  if (posterVideoId) {
    const byPoster = entries.filter((e) => entryVideoId(e) === posterVideoId);
    if (byPoster.length > 0) {
      byPoster.sort((a, b) => entryKindPriority(b) - entryKindPriority(a) || (b.capturedAt || 0) - (a.capturedAt || 0));
      return { entry: byPoster[0], matchedBy: "poster_video_id" };
    }
  }

  const pageHint =
    extractPageVideoIdHint(message.containerPageUrl || "") ||
    extractPageVideoIdHint(message.pageUrl || "");
  let candidates = entries;
  if (pageHint) {
    const byId = entries.filter((e) => entryVideoId(e) === pageHint);
    if (byId.length > 0) candidates = byId;
  }

  const targetTime = message.videoPlayedAt || message.firstSeenAt || 0;
  const scored = candidates.map((entry) => {
    const priority = entryKindPriority(entry);
    const delta = targetTime > 0 ? Math.abs((entry.capturedAt || 0) - targetTime) : 0;
    return { entry, priority, delta };
  });

  scored.sort((a, b) => {
    if (b.priority !== a.priority) return b.priority - a.priority;
    if (targetTime > 0) return a.delta - b.delta;
    return (b.entry.capturedAt || 0) - (a.entry.capturedAt || 0);
  });

  return {
    entry: scored[0]?.entry || null,
    matchedBy: pageHint && candidates !== entries ? "page_hint" : "timestamp_fallback",
  };
}

function summarizeEntry(e) {
  if (!e) return null;
  if (e.type === "pair") {
    return {
      type: "pair",
      videoId: entryVideoId(e),
      capturedAt: new Date(e.capturedAt || 0).toISOString(),
      videoSize: e.video?.expectedSize ?? null,
      audioSize: e.audio?.expectedSize ?? null,
      videoUrl: (e.video?.normalizedUrl || "").slice(0, 120),
      audioUrl: (e.audio?.normalizedUrl || "").slice(0, 120),
    };
  }
  return {
    type: "single",
    kind: e.stream?.kind,
    videoId: entryVideoId(e),
    capturedAt: new Date(e.capturedAt || 0).toISOString(),
    size: e.stream?.expectedSize ?? null,
    url: (e.stream?.normalizedUrl || "").slice(0, 120),
  };
}

function filterOutTinyInitChunks(streams) {
  const MIN_MEDIA_BYTES = 1024;
  // Always keep HLS/DASH manifests and streams whose size is unknown
  const realStreams = streams.filter((s) => {
    if (s.kind === "hls" || s.kind === "dash") return true;
    const sz = s.expectedSize;
    return sz === null || sz === undefined || sz >= MIN_MEDIA_BYTES;
  });
  return realStreams.length > 0 ? realStreams : streams;
}

function deduplicateLargestByVideoId(streams) {
  const bestByKey = new Map();
  const passthrough = [];

  for (const s of streams) {
    if (!s.videoId || (s.kind !== "video" && s.kind !== "audio")) {
      passthrough.push(s);
      continue;
    }
    const key = `${s.site || "generic"}|${s.videoId}|${s.kind}`;
    const prev = bestByKey.get(key);
    if (!prev) {
      bestByKey.set(key, s);
      continue;
    }
    const prevSize = prev.expectedSize || 0;
    const curSize = s.expectedSize || 0;
    if (curSize > prevSize || (curSize === prevSize && (s.capturedAt || 0) > (prev.capturedAt || 0))) {
      bestByKey.set(key, s);
    }
  }

  return [...bestByKey.values(), ...passthrough];
}

function filterOutUnplayableXSegments(entries) {
  const xHlsVideoIds = new Set();
  for (const e of entries) {
    if (e.type === "single" && e.stream?.site === "x" && e.stream?.kind === "hls" && e.stream.videoId) {
      xHlsVideoIds.add(e.stream.videoId);
    }
  }
  if (xHlsVideoIds.size === 0) return entries;
  return entries.filter((e) => {
    const vid = entryVideoId(e);
    if (!vid || !xHlsVideoIds.has(vid)) return true;
    // Drop raw fMP4 video/audio segments when an HLS playlist exists for the same X videoId
    return e.type === "single" && e.stream?.kind === "hls";
  });
}

function isYouTubeVideoPage(pageUrl) {
  try {
    const u = new URL(pageUrl);
    const host = u.hostname.toLowerCase();
    if (host === "youtu.be") {
      return u.pathname.replace(/^\/+/, "").length >= 11;
    }
    if (isHostOrSubdomain(host, "youtube.com")) {
      if (u.searchParams.get("v")) return true;
      return /^\/(?:shorts|embed|live)\/[A-Za-z0-9_-]{11}/.test(u.pathname);
    }
  } catch {
    // Ignore invalid URL
  }
  return false;
}

function buildYtDlpEntry(err, pageUrl, message = {}) {
  const videoId = err?.videoId || null;
  const url = videoId ? `https://www.youtube.com/watch?v=${encodeURIComponent(videoId)}` : pageUrl;
  return {
    type: "single",
    stream: {
      site: "youtube",
      kind: "ytdlp",
      url,
      normalizedUrl: url,
      headers: {},
      title: err?.title || message.title || videoId || "video",
      videoId,
      pageUrl,
    },
    capturedAt: Date.now(),
  };
}

function buildResolvedYouTubeEntry(resolved, pageUrl) {
  const pairId =
    typeof crypto?.randomUUID === "function"
      ? crypto.randomUUID()
      : `yt-${resolved.video_id}-${Date.now()}`;
  const videoStream = {
    site: "youtube",
    kind: "video",
    mime: resolved.video?.mime || "video/mp4",
    normalizedUrl: resolved.video?.url,
    url: resolved.video?.url,
    headers: resolved.headers || {},
    title: resolved.title || resolved.video_id,
    videoId: resolved.video_id,
    pageUrl,
    expectedSize: resolved.video?.content_length ?? null,
    quality: resolved.video?.quality ?? null,
  };

  if (resolved.audio?.url) {
    const audioStream = {
      site: "youtube",
      kind: "audio",
      mime: resolved.audio?.mime || "audio/mp4",
      normalizedUrl: resolved.audio?.url,
      url: resolved.audio?.url,
      headers: resolved.headers || {},
      title: resolved.title || resolved.video_id,
      videoId: resolved.video_id,
      pageUrl,
      expectedSize: resolved.audio?.content_length ?? null,
      quality: resolved.audio?.quality ?? null,
    };
    return {
      type: "pair",
      pairId,
      video: videoStream,
      audio: audioStream,
      title: videoStream.title,
      quality: videoStream.quality,
      capturedAt: Date.now(),
    };
  }

  return {
    type: "single",
    stream: videoStream,
    capturedAt: Date.now(),
  };
}

async function handleDownloadForVideo(message, sender) {
  const tabId = sender?.tab?.id;
  if (typeof tabId !== "number" || tabId < 0) {
    return { ok: false, error: "Geçersiz sekme bilgisi." };
  }

  // On YouTube watch/shorts pages, use our own pure-Rust Innertube resolver
  // (bypasses Chrome's SABR/UMP streaming with zero yt-dlp dependency).
  const ytPageUrl = message.containerPageUrl || message.pageUrl || "";
  if (isYouTubeVideoPage(ytPageUrl)) {
    let resolved;
    try {
      resolved = await resolveYouTube(ytPageUrl);
    } catch (err) {
      if (err?.code !== "youtube_blocked") throw err;
      // YouTube cuts direct downloads off after the first minute: let the app's yt-dlp do it.
      const entry = buildYtDlpEntry(err, ytPageUrl, message);
      await downloadEntry(entry);
      return {
        ok: true,
        entryType: "single",
        kind: "video",
        title: entry.stream.title,
        debug: { matchedBy: "youtube_ytdlp", videoId: entry.stream.videoId, reason: err.message },
      };
    }
    const entry = buildResolvedYouTubeEntry(resolved, ytPageUrl);
    await downloadEntry(entry);
    return {
      ok: true,
      entryType: entry.type,
      kind: entry.type === "pair" ? "pair" : "video",
      title: entry.type === "pair" ? entry.title : entry.stream?.title || "video",
      debug: {
        matchedBy: "youtube_innertube",
        videoId: resolved.video_id,
        quality: resolved.video?.quality || null,
        hasAudioTrack: Boolean(resolved.audio?.url),
        videoSize: resolved.video?.content_length ?? null,
        audioSize: resolved.audio?.content_length ?? null,
      },
    };
  }

  let preserveRange = false;
  try {
    const data = await chrome.storage.local.get(PRESERVE_RANGE_KEY);
    preserveRange = Boolean(data?.[PRESERVE_RANGE_KEY]);
  } catch {
    preserveRange = false;
  }

  const rawStreams = await getTabStreams(tabId, chrome.storage.session);
  const renormalized = rawStreams.map((s) =>
    normalizeCapturedStream(s, { preserveRange }),
  );
  const cleanedStreams = deduplicateLargestByVideoId(filterOutTinyInitChunks(renormalized));
  const entries = preferEntriesFromFrame(
    filterOutUnplayableXSegments(groupStreamsIntoEntries(cleanedStreams, { proximityMs: 5000 })),
    sender?.frameId,
  );
  const { entry: matched, matchedBy } = matchEntryForVideo(entries, message);

  const debug = {
    matchedBy,
    containerPageUrl: message.containerPageUrl || "",
    pageUrl: message.pageUrl || "",
    igAssetIds: message.igAssetIds || [],
    igUrlsCount: Array.isArray(message.igUrls) ? message.igUrls.length : 0,
    igBridgeDebug: message.igBridgeDebug || null,
    ttItemId: message.ttItemId || null,
    ttFilesCount: Array.isArray(message.ttFiles) ? message.ttFiles.length : 0,
    matchedEntry: summarizeEntry(matched),
    rawStreamsCount: rawStreams.length,
    totalEntries: entries.length,
    candidates: entries.slice(0, 10).map(summarizeEntry),
  };

  if (!matched) {
    return {
      ok: false,
      error:
        matchedBy === "tiktok_not_captured"
          ? "Bu videonun dosyası henüz yüklenmedi. Videoyu birkaç saniye oynatıp tekrar deneyin."
          : "Bu video için henüz akış yakalanmadı. Videoyu oynatıp tekrar deneyin.",
      debug,
    };
  }

  await downloadEntry(matched);
  return {
    ok: true,
    entryType: matched.type,
    kind: matched.type === "pair" ? "pair" : matched.stream?.kind || "video",
    title: matched.type === "pair" ? matched.title : matched.stream?.title || "video",
    debug,
  };
}

async function getTabInfoSafe(tabId) {
  try {
    const tab = await chrome.tabs.get(tabId);
    return {
      pageUrl: tab?.url || "",
      pageTitle: tab?.title || "",
    };
  } catch {
    return {};
  }
}

function scheduleTtlAlarm() {
  chrome.alarms.create(TTL_ALARM_NAME, { periodInMinutes: 2 });
}

// ── Self-update ──
// The desktop app rewrites this unpacked extension when a new build ships and
// writes a fresh build_id.txt last. We remember the id we were loaded with and
// reload ourselves once the file on disk changes. Loaded straight from the repo
// (no build_id.txt) this simply does nothing.
const LOADED_BUILD_KEY = "loadedBuildId";

async function readBuildIdOnDisk() {
  try {
    const resp = await fetch(chrome.runtime.getURL("build_id.txt"), { cache: "no-store" });
    if (!resp.ok) return "";
    return (await resp.text()).trim();
  } catch {
    return "";
  }
}

async function rememberLoadedBuild() {
  const id = await readBuildIdOnDisk();
  await chrome.storage.session.set({ [LOADED_BUILD_KEY]: id });
}

async function reloadIfUpdatedOnDisk() {
  const onDisk = await readBuildIdOnDisk();
  if (!onDisk) return;
  const stored = await chrome.storage.session.get(LOADED_BUILD_KEY);
  const loaded = stored?.[LOADED_BUILD_KEY];
  if (loaded === undefined) {
    // Worker state was lost without a reload event; adopt the current id.
    await chrome.storage.session.set({ [LOADED_BUILD_KEY]: onDisk });
    return;
  }
  if (loaded !== onDisk) {
    chrome.runtime.reload();
  }
}

// Lets the desktop app know the extension is installed. Failures are expected
// while the app is closed and are simply retried on the next alarm.
function announcePresence() {
  const version = chrome.runtime.getManifest?.()?.version || "";
  void sendHeartbeat({ version }).catch(() => {});
}

chrome.webRequest.onBeforeSendHeaders.addListener(
  (details) => {
    void handleBeforeSendHeaders(details, chrome.storage.session).catch(() => {});
  },
  { urls: ["<all_urls>"] },
  ["requestHeaders", "extraHeaders"],
);

chrome.webRequest.onHeadersReceived.addListener(
  (details) => {
    void handleHeadersReceived(details, chrome.storage.session, {
      getTabInfo: getTabInfoSafe,
    }).catch(() => {});
  },
  { urls: ["<all_urls>"] },
  ["responseHeaders", "extraHeaders"],
);

chrome.webRequest.onErrorOccurred.addListener(
  (details) => {
    void handleErrorOccurred(details, chrome.storage.session).catch(() => {});
  },
  { urls: ["<all_urls>"] },
);

chrome.tabs.onRemoved.addListener((tabId) => {
  void clearTab(tabId, chrome.storage.session).catch(() => {});
});

chrome.alarms.onAlarm.addListener((alarm) => {
  if (alarm?.name === TTL_ALARM_NAME) {
    void pruneExpired(chrome.storage.session).catch(() => {});
    announcePresence();
    void reloadIfUpdatedOnDisk().catch(() => {});
  }
});

chrome.runtime.onInstalled.addListener(() => {
  scheduleTtlAlarm();
  void rememberLoadedBuild().catch(() => {});
  void ensurePaired()
    .catch(() => {})
    .finally(announcePresence);
});

chrome.runtime.onStartup.addListener(() => {
  scheduleTtlAlarm();
  void rememberLoadedBuild().catch(() => {});
  void ensurePaired()
    .catch(() => {})
    .finally(announcePresence);
});

chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
  if (message?.type === "DOWNLOAD_FOR_VIDEO") {
    handleDownloadForVideo(message, sender)
      .then((res) => {
        // Debug details stay in the service worker console, never the page console.
        if (res?.debug) console.debug("[Limedrop]", res.debug);
        const { debug: _debug, ...publicRes } = res || {};
        sendResponse(publicRes);
      })
      .catch((err) => sendResponse({ ok: false, error: err?.message || "İndirme başlatılamadı." }));
    return true;
  }
  return false;
});

scheduleTtlAlarm();
