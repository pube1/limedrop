/**
 * Instagram MAIN-world bridge (runs only on instagram.com).
 * When the user clicks Limedrop's floating Download button on a specific <video>,
 * walks that <video>'s React fiber (memoizedProps, pendingProps, memoizedState)
 * to read its exact asset_id / xpv_asset_id or CDN URL hints so preloaded Reels
 * are never confused. Zero work happens during normal scrolling/playback.
 */
(() => {
  if (window.__tool53IgBridgeInitialized) return;
  window.__tool53IgBridgeInitialized = true;

  const MAX_FIBER_DEPTH = 60;
  const MAX_OBJ_DEPTH = 6;
  const MAX_NODES = 1200;

  function addHint(hints, set, value) {
    if (value === undefined || value === null) return;
    const str = String(value).trim();
    if (!str || set.has(str)) return;
    set.add(str);
    hints.push(str);
  }

  function scanStringForHints(str, assetIds, seenAssets, urls, seenUrls) {
    if (typeof str !== "string" || str.length < 10) return;

    if (str.includes("xpv_asset_id") || str.includes("asset_id")) {
      const m = str.match(/xpv_asset_id(?:%22|\\"|"|&quot;)?[:=](?:%22|\\"|"|&quot;)?(\d{6,})/g);
      if (m) {
        for (const hit of m) {
          const id = hit.match(/(\d{6,})/);
          if (id) addHint(assetIds, seenAssets, id[1]);
        }
      }
    }

    if (str.includes("cdninstagram.com") || str.includes("fbcdn.net")) {
      if (str.startsWith("http://") || str.startsWith("https://")) {
        addHint(urls, seenUrls, str);
        try {
          const efg = new URL(str).searchParams.get("efg");
          if (efg) {
            const decoded = JSON.parse(atob(efg.replace(/-/g, "+").replace(/_/g, "/")));
            if (decoded?.xpv_asset_id) addHint(assetIds, seenAssets, decoded.xpv_asset_id);
            if (decoded?.asset_id) addHint(assetIds, seenAssets, decoded.asset_id);
          }
        } catch {
          // Ignore malformed efg
        }
      }
      // Also catch URLs embedded in XML/DASH manifests
      const efgMatches = str.match(/efg=([A-Za-z0-9\-_=%]+)/g);
      if (efgMatches) {
        for (const em of efgMatches.slice(0, 6)) {
          try {
            const raw = decodeURIComponent(em.slice(4));
            const decoded = JSON.parse(atob(raw.replace(/-/g, "+").replace(/_/g, "/")));
            if (decoded?.xpv_asset_id) addHint(assetIds, seenAssets, decoded.xpv_asset_id);
            if (decoded?.asset_id) addHint(assetIds, seenAssets, decoded.asset_id);
          } catch {
            // Ignore malformed efg
          }
        }
      }
    }
  }

  function extractFromObject(root, assetIds, seenAssets, urls, seenUrls, foundKeys) {
    const visited = new WeakSet();
    const queue = [{ obj: root, depth: 0 }];
    let count = 0;

    while (queue.length > 0 && count < MAX_NODES) {
      const { obj, depth } = queue.shift();
      if (!obj || typeof obj !== "object" || depth > MAX_OBJ_DEPTH) continue;
      if (visited.has(obj)) continue;
      visited.add(obj);
      count += 1;

      for (const idKey of ["xpv_asset_id", "asset_id", "video_id", "media_id"]) {
        const val = obj[idKey];
        if ((typeof val === "string" || typeof val === "number") && /^\d{6,}$/.test(String(val))) {
          addHint(assetIds, seenAssets, val);
          foundKeys.add(idKey);
        }
      }

      if (Array.isArray(obj)) {
        if (depth >= MAX_OBJ_DEPTH) continue;
        for (let i = 0; i < Math.min(obj.length, 15); i++) {
          const item = obj[i];
          if (typeof item === "string") {
            scanStringForHints(item, assetIds, seenAssets, urls, seenUrls);
          } else if (item && typeof item === "object") {
            queue.push({ obj: item, depth: depth + 1 });
          }
        }
        continue;
      }

      const keys = Object.keys(obj);
      for (let i = 0; i < Math.min(keys.length, 50); i++) {
        const k = keys[i];
        if (
          k === "children" ||
          k === "return" ||
          k === "child" ||
          k === "sibling" ||
          k === "stateNode" ||
          k === "alternate" ||
          k === "_owner" ||
          k === "_store"
        ) {
          continue;
        }
        let val;
        try {
          val = obj[k];
        } catch {
          continue;
        }
        if (typeof val === "string") {
          const prevLen = assetIds.length + urls.length;
          scanStringForHints(val, assetIds, seenAssets, urls, seenUrls);
          if (assetIds.length + urls.length > prevLen) {
            foundKeys.add(k);
          }
        } else if (depth < MAX_OBJ_DEPTH && val && typeof val === "object") {
          queue.push({ obj: val, depth: depth + 1 });
        }
      }
    }
    return count;
  }

  function findReactHints(videoEl) {
    const assetIds = [];
    const urls = [];
    const seenAssets = new Set();
    const seenUrls = new Set();
    const foundKeys = new Set();

    if (!videoEl) {
      return { assetIds, urls, bridgeDebug: { hasVideo: false, hasFiber: false } };
    }

    const fiberKey = Object.keys(videoEl).find(
      (k) => k.startsWith("__reactFiber$") || k.startsWith("__reactInternalInstance$"),
    );
    if (!fiberKey) {
      return {
        assetIds,
        urls,
        bridgeDebug: {
          hasVideo: true,
          hasFiber: false,
          videoKeys: Object.keys(videoEl).filter((k) => k.includes("react")).slice(0, 6),
        },
      };
    }

    let fiber = videoEl[fiberKey];
    let depth = 0;
    let totalNodes = 0;
    const samplePropKeys = [];

    while (fiber && depth < MAX_FIBER_DEPTH) {
      try {
        for (const slot of ["memoizedProps", "pendingProps", "memoizedState"]) {
          const bag = fiber[slot];
          if (!bag || typeof bag !== "object") continue;
          if (samplePropKeys.length < 15 && slot === "memoizedProps") {
            for (const k of Object.keys(bag)) {
              if (!samplePropKeys.includes(k) && k !== "children" && k !== "style" && k !== "className") {
                samplePropKeys.push(k);
                if (samplePropKeys.length >= 15) break;
              }
            }
          }
          totalNodes += extractFromObject(bag, assetIds, seenAssets, urls, seenUrls, foundKeys);
        }
        if (assetIds.length > 0) {
          break;
        }
      } catch {
        // Ignore inaccessible fiber objects
      }
      fiber = fiber.return;
      depth += 1;
    }

    return {
      assetIds,
      urls,
      bridgeDebug: {
        hasVideo: true,
        hasFiber: true,
        fiberDepthScanned: depth,
        totalNodes,
        foundKeys: [...foundKeys],
        samplePropKeys: samplePropKeys.slice(0, 12),
      },
    };
  }

  window.addEventListener("message", (event) => {
    if (event.source !== window || event.data?.type !== "TOOL53_IG_HINT_REQUEST") return;
    const reqId = event.data.reqId;
    const videoEl = document.querySelector(`[data-tool53-req="${reqId}"]`);
    let hints;
    try {
      hints = findReactHints(videoEl);
    } catch (err) {
      hints = {
        assetIds: [],
        urls: [],
        bridgeDebug: { error: String(err?.message || err) },
      };
    }
    window.postMessage(
      {
        type: "TOOL53_IG_HINT_RESPONSE",
        reqId,
        assetIds: hints.assetIds,
        urls: hints.urls,
        bridgeDebug: hints.bridgeDebug,
      },
      "*",
    );
  });
})();
