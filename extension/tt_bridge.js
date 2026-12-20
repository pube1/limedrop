/**
 * TikTok MAIN-world bridge (runs only on tiktok.com).
 *
 * TikTok plays every video from a `blob:` URL and preloads the next video while
 * the address bar still shows the current one, so neither the <video> src nor
 * the page URL says which captured stream belongs to which video. The page's own
 * React data does: each feed item carries its id and the CDN URLs of all its
 * qualities (video.playAddr, video.downloadAddr, video.bitrateInfo[].PlayAddr).
 *
 * When the user clicks Limedrop's Download button, the content script tags the
 * <video> with data-tool53-req and asks this bridge for those URLs. Nothing runs
 * during normal scrolling or playback.
 */
(() => {
  if (window.__tool53TtBridgeInitialized) return;
  window.__tool53TtBridgeInitialized = true;

  const MAX_FIBER_DEPTH = 60;

  function fiberOf(el) {
    if (!el) return null;
    const key = Object.keys(el).find(
      (k) => k.startsWith("__reactFiber$") || k.startsWith("__reactInternalInstance$"),
    );
    return key ? el[key] : null;
  }

  function looksLikeItem(value) {
    return (
      value &&
      typeof value === "object" &&
      !Array.isArray(value) &&
      value.video &&
      typeof value.video === "object" &&
      (typeof value.id === "string" || typeof value.id === "number")
    );
  }

  /** Walks up the React tree from `el` to the feed item object (optionally with a known id). */
  function findItem(el, wantedId) {
    let fiber = fiberOf(el);
    let depth = 0;
    let fallback = null;
    while (fiber && depth < MAX_FIBER_DEPTH) {
      for (const slot of ["memoizedProps", "pendingProps"]) {
        const bag = fiber[slot];
        if (!bag || typeof bag !== "object") continue;
        let keys;
        try {
          keys = Object.keys(bag);
        } catch {
          continue;
        }
        for (const key of keys) {
          let value;
          try {
            value = bag[key];
          } catch {
            continue;
          }
          if (!looksLikeItem(value)) continue;
          if (!wantedId || String(value.id) === wantedId) return value;
          if (!fallback) fallback = value;
        }
      }
      fiber = fiber.return;
      depth += 1;
    }
    // Without a known id, the nearest item is the clicked one.
    return wantedId ? null : fallback;
  }

  function collectFiles(item) {
    const files = [];
    const seen = new Set();
    const add = (url, extra = {}) => {
      if (typeof url !== "string" || !url.startsWith("http")) return;
      if (seen.has(url)) return;
      seen.add(url);
      files.push({ url, ...extra });
    };
    const video = item.video || {};
    const bitrates = Array.isArray(video.bitrateInfo) ? video.bitrateInfo : [];
    for (const b of bitrates) {
      const playAddr = b?.PlayAddr || {};
      const urls = Array.isArray(playAddr.UrlList) ? playAddr.UrlList : [];
      const extra = {
        quality: b?.GearName || b?.QualityType || null,
        height: Number(playAddr.Height) || null,
        bitrate: Number(b?.Bitrate) || null,
        size: Number(playAddr.DataSize) || null,
      };
      for (const u of urls) add(u, extra);
    }
    add(video.playAddr, { quality: "playAddr", height: Number(video.height) || null });
    add(video.downloadAddr, { quality: "downloadAddr", height: Number(video.height) || null });
    return files;
  }

  function wrapperIdFor(videoEl) {
    let node = videoEl;
    for (let i = 0; node && i < 12; i += 1) {
      const m = typeof node.id === "string" ? node.id.match(/xgwrapper-\d+-(\d{10,})/) : null;
      if (m) return { id: m[1], el: node };
      node = node.parentElement;
    }
    return { id: null, el: null };
  }

  window.addEventListener("message", (event) => {
    if (event.source !== window || event.data?.type !== "TOOL53_TT_HINT_REQUEST") return;
    const reqId = String(event.data.reqId || "");
    if (!reqId) return;

    let itemId = null;
    let files = [];
    let found = false;
    try {
      const videoEl = document.querySelector(`video[data-tool53-req="${CSS.escape(reqId)}"]`);
      const wrapper = wrapperIdFor(videoEl);
      const item =
        findItem(wrapper.el, wrapper.id) ||
        findItem(videoEl, wrapper.id) ||
        (wrapper.id ? null : findItem(videoEl, null));
      if (item) {
        found = true;
        itemId = String(item.id);
        files = collectFiles(item);
      } else {
        itemId = wrapper.id;
      }
    } catch {
      // Page structure changed; the background falls back to other hints.
    }

    window.postMessage(
      { type: "TOOL53_TT_HINT_RESPONSE", reqId, itemId, files, found },
      "*",
    );
  });
})();
