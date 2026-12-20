/**
 * Site-specific URL normalization, media kind classification, and metadata extraction.
 */

const ITAG_QUALITY_MAP = new Map([
  [18, "360p"],
  [22, "720p"],
  [37, "1080p"],
  [38, "3072p"],
  [133, "240p"],
  [134, "360p"],
  [135, "480p"],
  [136, "720p"],
  [137, "1080p"],
  [138, "2160p"],
  [140, "128kbps"],
  [141, "256kbps"],
  [160, "144p"],
  [242, "240p"],
  [243, "360p"],
  [244, "480p"],
  [247, "720p"],
  [248, "1080p"],
  [249, "50kbps"],
  [250, "70kbps"],
  [251, "160kbps"],
  [264, "1440p"],
  [266, "2160p"],
  [271, "1440p"],
  [278, "144p"],
  [298, "720p60"],
  [299, "1080p60"],
  [302, "720p60"],
  [303, "1080p60"],
  [308, "1440p60"],
  [313, "2160p"],
  [315, "2160p60"],
  [330, "144p60"],
  [331, "240p60"],
  [332, "360p60"],
  [333, "480p60"],
  [334, "720p60"],
  [335, "1080p60"],
  [336, "1440p60"],
  [337, "2160p60"],
  [394, "144p"],
  [395, "240p"],
  [396, "360p"],
  [397, "480p"],
  [398, "720p"],
  [399, "1080p"],
  [400, "1440p"],
  [401, "2160p"],
  [402, "4320p"],
  [599, "32kbps"],
  [600, "32kbps"],
]);

function safeParseUrl(rawUrl) {
  try {
    return new URL(rawUrl);
  } catch {
    return null;
  }
}

export function stripMimeParams(rawMime) {
  return String(rawMime || "").split(";")[0].trim().toLowerCase();
}

function decodeBase64Json(raw) {
  if (!raw) return null;
  try {
    let b64 = String(raw).replace(/-/g, "+").replace(/_/g, "/");
    while (b64.length % 4 !== 0) b64 += "=";
    let text;
    if (typeof atob === "function") {
      const binary = atob(b64);
      const bytes = Uint8Array.from(binary, (c) => c.charCodeAt(0));
      text = new TextDecoder().decode(bytes);
    } else if (typeof Buffer !== "undefined") {
      text = Buffer.from(b64, "base64").toString("utf8");
    } else {
      return null;
    }
    return JSON.parse(text);
  } catch {
    return null;
  }
}

function extractPathStem(pathname) {
  const clean = String(pathname || "").split("/").filter(Boolean).pop() || "";
  return clean.replace(/\.(mp4|m4v|m4a|webm|ts|m3u8|mpd)$/i, "");
}

function cleanPageTitle(pageTitle, fallback) {
  const raw = String(pageTitle || "").trim();
  if (!raw) return fallback || "video";
  return raw
    .replace(/\s*[-|•]\s*(YouTube|Instagram|X|Twitter)\s*$/i, "")
    .trim() || fallback || "video";
}

/**
 * True when `host` is exactly `domain` or one of its subdomains.
 * Plain `endsWith("x.com")` would also match unrelated hosts such as `netflix.com`.
 */
export function isHostOrSubdomain(host, domain) {
  const h = String(host || "").toLowerCase();
  const d = String(domain || "").toLowerCase();
  return h === d || h.endsWith(`.${d}`);
}

/**
 * TikTok CDN media URLs look like
 *   https://v16-webapp.tiktok.com/<sig>/<exp>/video/tos/<region>/<bucket>/<FILE>/?...
 * <FILE> identifies one encoded file (one quality of one video). The same key
 * appears in the page's own data (bitrateInfo / playAddr), which lets us tie a
 * captured stream to the exact <video> the user clicked.
 */
export function tiktokFileKey(rawUrl) {
  const m = String(rawUrl || "").match(/\/video\/tos\/[^/]+\/[^/]+\/([A-Za-z0-9_-]{16,})/);
  return m ? m[1] : null;
}

export function detectSite(urlStr, pageUrlStr = "") {
  const urlObj = safeParseUrl(urlStr);
  const pageObj = safeParseUrl(pageUrlStr);
  const host = (urlObj?.hostname || "").toLowerCase();
  const pageHost = (pageObj?.hostname || "").toLowerCase();

  if (
    host === "instagram.com" ||
    host.endsWith(".instagram.com") ||
    host === "cdninstagram.com" ||
    host.endsWith(".cdninstagram.com") ||
    host === "fbcdn.net" ||
    host.endsWith(".fbcdn.net") ||
    isHostOrSubdomain(pageHost, "instagram.com")
  ) {
    return "instagram";
  }

  if (
    host === "googlevideo.com" ||
    host.endsWith(".googlevideo.com") ||
    host === "youtube.com" ||
    host.endsWith(".youtube.com") ||
    host === "youtu.be" ||
    isHostOrSubdomain(pageHost, "youtube.com") ||
    pageHost === "youtu.be"
  ) {
    return "youtube";
  }

  if (
    host === "twimg.com" ||
    host.endsWith(".twimg.com") ||
    host === "x.com" ||
    host.endsWith(".x.com") ||
    host === "twitter.com" ||
    host.endsWith(".twitter.com") ||
    isHostOrSubdomain(pageHost, "x.com") ||
    isHostOrSubdomain(pageHost, "twitter.com")
  ) {
    return "x";
  }

  if (
    host === "tiktok.com" ||
    host.endsWith(".tiktok.com") ||
    host.endsWith(".tiktokcdn.com") ||
    host.endsWith(".tiktokcdn-eu.com") ||
    host.endsWith(".tiktokcdn-us.com") ||
    host.endsWith(".tiktokv.com") ||
    host.endsWith(".byteoversea.com") ||
    host.endsWith(".muscdn.com") ||
    isHostOrSubdomain(pageHost, "tiktok.com")
  ) {
    return "tiktok";
  }

  return "generic";
}

function classifyKindFromMimeAndPath(mime, pathname) {
  const m = stripMimeParams(mime);
  const lowerPath = String(pathname || "").toLowerCase();

  if (m.includes("mpegurl") || lowerPath.endsWith(".m3u8")) return "hls";
  if (m.includes("dash+xml") || lowerPath.endsWith(".mpd")) return "dash";
  if (m.startsWith("audio/") || lowerPath.endsWith(".m4a")) return "audio";
  if (m.startsWith("video/") || /\.(mp4|m4v|webm|ts)$/i.test(lowerPath)) return "video";
  return "video";
}

function extractInstagramVideoId(urlObj, pageUrlStr) {
  const efgRaw = urlObj.searchParams.get("efg");
  if (efgRaw) {
    const efg = decodeBase64Json(efgRaw);
    if (efg && typeof efg === "object") {
      const explicit = efg.xpv_asset_id ?? efg.asset_id ?? efg.media_id ?? efg.video_id;
      if (explicit !== undefined && explicit !== null && String(explicit).trim() !== "") {
        return { videoId: `ig_${String(explicit).trim()}`, source: "explicit" };
      }
      if (typeof efg.vencode_tag === "string" || typeof efg.tag === "string") {
        const tag = String(efg.vencode_tag || efg.tag).trim();
        const tagStem = tag.split(/[-_](?:vp9|h264|avc|av1|aac|audio|video)/i)[0] || tag;
        if (tagStem) {
          return { videoId: `ig_${tagStem}`, source: "stem" };
        }
      }
    }
  }

  const pageObj = safeParseUrl(pageUrlStr);
  if (pageObj) {
    const match = pageObj.pathname.match(/\/(?:reel|reels|p|tv)\/([A-Za-z0-9_-]+)/);
    if (match) {
      return { videoId: `ig_${match[1]}`, source: "explicit" };
    }
  }

  const stem = extractPathStem(urlObj.pathname)
    .replace(/[-_](?:bytestart|byteend|seg|init|frag|dash|video|audio)[^/]*$/i, "");
  if (stem) {
    return { videoId: `ig_${stem}`, source: "stem" };
  }

  return { videoId: null, source: null };
}

function isInstagramAudioTrack(urlObj) {
  const efgRaw = urlObj.searchParams.get("efg");
  if (efgRaw) {
    const efg = decodeBase64Json(efgRaw);
    if (efg && typeof efg === "object") {
      const tag = String(efg.vencode_tag || efg.tag || "").toLowerCase();
      if (tag && /(?:audio|heaac|aac|opus)/.test(tag)) {
        return true;
      }
      if (efg.is_audio === true || efg.media_type === "audio") {
        return true;
      }
    }
  }
  return false;
}

function normalizeInstagram(raw, urlObj) {
  const normUrl = new URL(urlObj.toString());
  normUrl.searchParams.delete("bytestart");
  normUrl.searchParams.delete("byteend");

  const mime = stripMimeParams(raw.mime || raw.contentType);
  let kind = classifyKindFromMimeAndPath(mime, normUrl.pathname);

  if (mime === "audio/mp4" || isInstagramAudioTrack(urlObj)) kind = "audio";
  else if (mime === "video/mp4") kind = "video";

  const { videoId, source } = extractInstagramVideoId(urlObj, raw.pageUrl);
  const expectedSize = raw.contentRangeTotal ?? raw.contentLength ?? null;
  const stem = extractPathStem(normUrl.pathname);
  const title = cleanPageTitle(raw.pageTitle, videoId || stem || "instagram_video");

  return {
    site: "instagram",
    kind,
    mime: kind === "audio" ? "audio/mp4" : mime || "video/mp4",
    normalizedUrl: normUrl.toString(),
    fallbackUrl: null,
    videoId,
    videoIdSource: source,
    expectedSize: Number.isFinite(expectedSize) && expectedSize > 0 ? expectedSize : null,
    quality: null,
    title,
  };
}

function extractYouTubeVideoId(urlObj, pageUrlStr) {
  const idParam = urlObj.searchParams.get("id");
  if (idParam) return { videoId: idParam, source: "explicit" };

  const eiParam = urlObj.searchParams.get("ei");
  if (eiParam) return { videoId: eiParam, source: "explicit" };

  const pageObj = safeParseUrl(pageUrlStr);
  if (pageObj) {
    const vParam = pageObj.searchParams.get("v");
    if (vParam) return { videoId: vParam, source: "explicit" };
    const shortsMatch = pageObj.pathname.match(/\/shorts\/([A-Za-z0-9_-]+)/);
    if (shortsMatch) return { videoId: shortsMatch[1], source: "explicit" };
    if (pageObj.hostname === "youtu.be") {
      const shortId = pageObj.pathname.split("/").filter(Boolean)[0];
      if (shortId) return { videoId: shortId, source: "explicit" };
    }
  }

  return { videoId: null, source: null };
}

function normalizeYouTube(raw, urlObj, options = {}) {
  const preserveRange = Boolean(options.preserveRange);
  const rawYtMime = urlObj.searchParams.get("mime") || raw.mime || raw.contentType || "";
  const mime = stripMimeParams(rawYtMime);
  const kind = classifyKindFromMimeAndPath(mime, urlObj.pathname);

  const clenRaw = urlObj.searchParams.get("clen");
  const clenNum = clenRaw && /^\d+$/.test(clenRaw) ? Number.parseInt(clenRaw, 10) : null;
  const expectedSize =
    (clenNum && clenNum > 0 ? clenNum : null) ??
    raw.contentRangeTotal ??
    raw.contentLength ??
    null;

  const originalRange = urlObj.searchParams.get("range");

  const primaryUrl = new URL(urlObj.toString());
  if (!preserveRange) {
    primaryUrl.searchParams.delete("range");
  } else if (!primaryUrl.searchParams.has("range") && clenNum && clenNum > 0) {
    primaryUrl.searchParams.set("range", `0-${clenNum - 1}`);
  }

  let fallbackUrl = null;
  if (clenNum && clenNum > 0) {
    const fb = new URL(urlObj.toString());
    fb.searchParams.set("range", `0-${clenNum - 1}`);
    fallbackUrl = fb.toString();
  } else if (originalRange) {
    const fb = new URL(urlObj.toString());
    fb.searchParams.set("range", originalRange);
    fallbackUrl = fb.toString();
  }

  const itagRaw = urlObj.searchParams.get("itag");
  const itagNum = itagRaw && /^\d+$/.test(itagRaw) ? Number.parseInt(itagRaw, 10) : null;
  const quality = (itagNum !== null && ITAG_QUALITY_MAP.get(itagNum)) || null;

  const { videoId, source } = extractYouTubeVideoId(urlObj, raw.pageUrl);
  const title = cleanPageTitle(raw.pageTitle, videoId || "youtube_video");

  return {
    site: "youtube",
    kind,
    mime,
    normalizedUrl: primaryUrl.toString(),
    fallbackUrl,
    videoId,
    videoIdSource: source,
    expectedSize: Number.isFinite(expectedSize) && expectedSize > 0 ? expectedSize : null,
    quality,
    itag: itagNum,
    preserveRange,
    title,
  };
}

function normalizeXOrGeneric(raw, urlObj, site) {
  const mime = stripMimeParams(raw.mime || raw.contentType);
  const kind = classifyKindFromMimeAndPath(mime, urlObj.pathname);

  let videoId = null;
  let source = null;

  if (site === "x") {
    const twMatch = urlObj.pathname.match(/\/(?:ext_tw_video|amplify_video)\/(\d+)\//);
    if (twMatch) {
      videoId = `tw_${twMatch[1]}`;
      source = "explicit";
    } else {
      const pageObj = safeParseUrl(raw.pageUrl);
      const statusMatch = pageObj?.pathname.match(/\/status\/(\d+)/);
      if (statusMatch) {
        videoId = `tw_${statusMatch[1]}`;
        source = "explicit";
      }
    }
  } else if (site === "tiktok") {
    const itemId = urlObj.searchParams.get("item_id");
    const fileKey = tiktokFileKey(urlObj.href);
    if (itemId) {
      videoId = `tt_${itemId}`;
      source = "explicit";
    } else if (fileKey) {
      // Never derive the id from the page URL here: TikTok preloads the next
      // video while the address bar still shows the current one, so that would
      // label the next video's stream with the current video's id.
      videoId = `tt_file_${fileKey}`;
      source = "explicit";
    } else {
      const ttParam = urlObj.searchParams.get("video_id") || urlObj.searchParams.get("file_id");
      if (ttParam) {
        videoId = `tt_${ttParam}`;
        source = "explicit";
      }
    }
  }

  if (!videoId) {
    const pageObj = safeParseUrl(raw.pageUrl);
    const stem = extractPathStem(urlObj.pathname);
    if (pageObj && stem) {
      videoId = `${pageObj.hostname}${pageObj.pathname}:${stem}`;
      source = "stem";
    } else if (stem) {
      videoId = stem;
      source = "stem";
    }
  }

  const resMatch = urlObj.pathname.match(/\/(\d{3,4}x\d{3,4})\//);
  const quality = resMatch ? resMatch[1] : null;
  const expectedSize = raw.contentRangeTotal ?? raw.contentLength ?? null;
  const stem = extractPathStem(urlObj.pathname);
  const title = cleanPageTitle(raw.pageTitle, stem || (site === "x" ? "x_video" : "video"));

  return {
    site,
    kind,
    mime,
    normalizedUrl: urlObj.toString(),
    fallbackUrl: null,
    videoId,
    videoIdSource: source,
    expectedSize: Number.isFinite(expectedSize) && expectedSize > 0 ? expectedSize : null,
    quality,
    title,
  };
}

export function normalizeCapturedStream(raw, options = {}) {
  const urlStr = raw.rawUrl || raw.url || raw.normalizedUrl || "";
  const urlObj = safeParseUrl(urlStr);
  if (!urlObj) {
    const mime = stripMimeParams(raw.mime || raw.contentType);
    return {
      ...raw,
      site: "generic",
      kind: raw.kind || classifyKindFromMimeAndPath(mime, ""),
      mime,
      normalizedUrl: urlStr,
      fallbackUrl: null,
      videoId: raw.videoId || null,
      videoIdSource: raw.videoIdSource || null,
      expectedSize: raw.expectedSize ?? null,
      quality: raw.quality || null,
      title: raw.title || cleanPageTitle(raw.pageTitle, "video"),
    };
  }

  const site = detectSite(urlStr, raw.pageUrl);
  let normalized;
  if (site === "instagram") {
    normalized = normalizeInstagram(raw, urlObj);
  } else if (site === "youtube") {
    normalized = normalizeYouTube(raw, urlObj, options);
  } else {
    normalized = normalizeXOrGeneric(raw, urlObj, site);
  }

  return {
    ...raw,
    ...normalized,
    rawUrl: urlStr,
  };
}
