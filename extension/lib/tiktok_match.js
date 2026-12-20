/**
 * Picks the captured stream that belongs to the TikTok video the user clicked.
 *
 * `ttFiles` comes from tt_bridge.js: the CDN URLs of every quality of the clicked
 * feed item, read from TikTok's own page data. A captured stream belongs to the
 * item when its CDN file key matches one of those URLs. This is exact, so it is
 * immune to TikTok preloading the next video in the feed.
 */

import { tiktokFileKey } from "./sites.js";

function entryUrls(entry) {
  if (!entry) return [];
  if (entry.type === "pair") {
    return [entry.video?.rawUrl, entry.video?.normalizedUrl, entry.audio?.rawUrl, entry.audio?.normalizedUrl];
  }
  return [entry.stream?.rawUrl, entry.stream?.normalizedUrl];
}

function entrySize(entry) {
  if (!entry) return 0;
  if (entry.type === "pair") return Number(entry.totalSize) || 0;
  return Number(entry.stream?.expectedSize) || 0;
}

function entryVideoId(entry) {
  if (entry?.type === "pair") return entry.video?.videoId || entry.audio?.videoId || null;
  return entry?.stream?.videoId || null;
}

/**
 * @returns {{ entry: object|null, matchedBy: string } | null}
 *   null when there are no TikTok hints (caller uses its other strategies);
 *   `{ entry: null, matchedBy: "tiktok_not_captured" }` when we know which video
 *   was clicked but none of its files were captured yet. In that case nothing
 *   else should be downloaded, because the other candidates are other videos.
 */
export function matchTikTokEntry(entries, ttFiles, ttItemId) {
  const files = Array.isArray(ttFiles) ? ttFiles : [];
  const meta = new Map();
  for (const f of files) {
    const key = tiktokFileKey(f?.url);
    if (!key) continue;
    const prev = meta.get(key);
    const height = Number(f.height) || 0;
    if (!prev || height > prev.height) meta.set(key, { height, size: Number(f.size) || 0 });
  }
  const itemVideoId = ttItemId ? `tt_${ttItemId}` : null;
  if (meta.size === 0 && !itemVideoId) return null;
  if (meta.size === 0) {
    // Item id known but the page data had no URLs: only an explicit id match is safe.
    const byId = (entries || []).filter((e) => entryVideoId(e) === itemVideoId);
    if (byId.length === 0) return null;
    byId.sort((a, b) => entrySize(b) - entrySize(a));
    return { entry: byId[0], matchedBy: "tiktok_item_id" };
  }

  const scored = [];
  for (const entry of entries || []) {
    let best = null;
    for (const url of entryUrls(entry)) {
      const key = tiktokFileKey(url);
      if (key && meta.has(key)) {
        best = meta.get(key);
        break;
      }
    }
    if (!best && itemVideoId && entryVideoId(entry) === itemVideoId) best = { height: 0, size: 0 };
    if (best) scored.push({ entry, height: best.height });
  }

  if (scored.length === 0) return { entry: null, matchedBy: "tiktok_not_captured" };

  // Highest quality first, then the biggest file, then the most recent capture.
  scored.sort(
    (a, b) =>
      b.height - a.height ||
      entrySize(b.entry) - entrySize(a.entry) ||
      (b.entry.capturedAt || 0) - (a.entry.capturedAt || 0),
  );
  return { entry: scored[0].entry, matchedBy: "tiktok_file_key" };
}
