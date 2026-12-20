/**
 * Video + audio stream pairing within a tab based on video_id and timestamp proximity.
 */

export const DEFAULT_PAIR_PROXIMITY_MS = 5000;

function fnv1a32(str, seed = 0x811c9dc5) {
  let h = seed >>> 0;
  for (let i = 0; i < str.length; i++) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 0x01000193) >>> 0;
  }
  return h >>> 0;
}

export function generateStablePairId(video, audio) {
  const seedKey = [
    video.tabId ?? "",
    video.videoId || "",
    audio.videoId || "",
    video.normalizedUrl || video.url || "",
    audio.normalizedUrl || audio.url || "",
  ].join("|");

  const p1 = fnv1a32(seedKey, 0x811c9dc5);
  const p2 = fnv1a32(seedKey, 0x9e3779b9);
  const p3 = fnv1a32(seedKey, 0x85ebca6b);
  const p4 = fnv1a32(seedKey, 0xc2b2ae35);

  const bytes = new Uint8Array(16);
  const view = new DataView(bytes.buffer);
  view.setUint32(0, p1, false);
  view.setUint32(4, p2, false);
  view.setUint32(8, p3, false);
  view.setUint32(12, p4, false);

  // Set RFC 4122 UUID v4 version and variant bits deterministically
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;

  const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

function getHostname(urlStr) {
  try {
    return new URL(urlStr).hostname.toLowerCase();
  } catch {
    return "";
  }
}

function areCompatibleSiteHost(a, b) {
  if ((a.tabId ?? null) !== (b.tabId ?? null)) return false;
  if (a.site && b.site && a.site !== b.site) return false;

  if (a.site === "generic" && b.site === "generic") {
    const hostA = getHostname(a.normalizedUrl || a.url);
    const hostB = getHostname(b.normalizedUrl || b.url);
    if (hostA && hostB && hostA !== hostB) {
      const rootA = hostA.split(".").slice(-2).join(".");
      const rootB = hostB.split(".").slice(-2).join(".");
      if (rootA !== rootB) return false;
    }
  }
  return true;
}

function buildPairEntry(video, audio) {
  const vSize = video.expectedSize || 0;
  const aSize = audio.expectedSize || 0;
  const totalSize = vSize > 0 && aSize > 0 ? vSize + aSize : vSize || aSize || null;
  const capturedAt = Math.max(video.capturedAt || 0, audio.capturedAt || 0);

  return {
    type: "pair",
    pairId: generateStablePairId(video, audio),
    video,
    audio,
    title: video.title || audio.title || "video",
    quality: video.quality || audio.quality || null,
    totalSize,
    capturedAt,
  };
}

export function groupStreamsIntoEntries(streams = [], options = {}) {
  const proximityMs = options.proximityMs ?? DEFAULT_PAIR_PROXIMITY_MS;
  const list = Array.isArray(streams) ? [...streams] : [];
  list.sort((a, b) => (b.capturedAt || 0) - (a.capturedAt || 0));

  const videos = [];
  const audios = [];
  const others = [];

  for (let i = 0; i < list.length; i++) {
    const item = list[i];
    if (item.kind === "video") videos.push({ idx: i, item });
    else if (item.kind === "audio") audios.push({ idx: i, item });
    else others.push({ idx: i, item });
  }

  const usedVideos = new Set();
  const usedAudios = new Set();
  const pairs = [];

  // Pass 1: Match by explicit/shared videoId within same tab & compatible site
  for (const v of videos) {
    if (usedVideos.has(v.idx)) continue;
    if (!v.item.videoId) continue;

    let bestAudio = null;
    let bestDelta = Infinity;

    for (const a of audios) {
      if (usedAudios.has(a.idx)) continue;
      if (!a.item.videoId || a.item.videoId !== v.item.videoId) continue;
      if (!areCompatibleSiteHost(v.item, a.item)) continue;

      const delta = Math.abs((v.item.capturedAt || 0) - (a.item.capturedAt || 0));
      if (delta < bestDelta) {
        bestDelta = delta;
        bestAudio = a;
      }
    }

    if (bestAudio) {
      usedVideos.add(v.idx);
      usedAudios.add(bestAudio.idx);
      pairs.push(buildPairEntry(v.item, bestAudio.item));
    }
  }

  // Pass 2: Match remaining video + audio by timestamp proximity (<= 5000ms)
  for (const v of videos) {
    if (usedVideos.has(v.idx)) continue;

    let bestAudio = null;
    let bestDelta = Infinity;

    for (const a of audios) {
      if (usedAudios.has(a.idx)) continue;
      if (!areCompatibleSiteHost(v.item, a.item)) continue;

      // Do not cross-pair two streams with explicitly conflicting videoIds
      if (
        v.item.videoIdSource === "explicit" &&
        a.item.videoIdSource === "explicit" &&
        v.item.videoId &&
        a.item.videoId &&
        v.item.videoId !== a.item.videoId
      ) {
        continue;
      }

      const delta = Math.abs((v.item.capturedAt || 0) - (a.item.capturedAt || 0));
      if (delta <= proximityMs && delta < bestDelta) {
        bestDelta = delta;
        bestAudio = a;
      }
    }

    if (bestAudio) {
      usedVideos.add(v.idx);
      usedAudios.add(bestAudio.idx);
      pairs.push(buildPairEntry(v.item, bestAudio.item));
    }
  }

  const entries = [...pairs];
  for (const v of videos) {
    if (!usedVideos.has(v.idx)) {
      entries.push({ type: "single", stream: v.item, capturedAt: v.item.capturedAt || 0 });
    }
  }
  for (const a of audios) {
    if (!usedAudios.has(a.idx)) {
      entries.push({ type: "single", stream: a.item, capturedAt: a.item.capturedAt || 0 });
    }
  }
  for (const o of others) {
    entries.push({ type: "single", stream: o.item, capturedAt: o.item.capturedAt || 0 });
  }

  entries.sort((a, b) => (b.capturedAt || 0) - (a.capturedAt || 0));
  return entries;
}

function entryFrameId(entry) {
  if (!entry) return null;
  if (entry.type === "pair") {
    const id = entry.video?.frameId ?? entry.audio?.frameId;
    return typeof id === "number" ? id : null;
  }
  return typeof entry.stream?.frameId === "number" ? entry.stream.frameId : null;
}

/**
 * Narrows entries to those captured in the frame whose video was clicked.
 * Falls back to every entry when that frame captured nothing (e.g. the player
 * fetches media from a parent frame or the frame id is unknown).
 */
export function preferEntriesFromFrame(entries = [], frameId) {
  if (typeof frameId !== "number" || frameId < 0) return entries;
  const sameFrame = entries.filter((e) => entryFrameId(e) === frameId);
  return sameFrame.length > 0 ? sameFrame : entries;
}
