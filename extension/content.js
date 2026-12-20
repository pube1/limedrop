/**
 * IDM-style floating "Download" button overlay for HTML5 <video> elements.
 * Uses a single fixed-position button outside site overflow containers so
 * Instagram, X, and other feeds never clip it.
 */
(() => {
  if (window.__tool53OverlayInitialized) return;
  window.__tool53OverlayInitialized = true;

  const MIN_WIDTH = 150;
  const MIN_HEIGHT = 100;
  const HIDE_DELAY_MS = 180;
  // When a video starts playing, show the button briefly so people notice it
  // exists. Once per video and a few times per page, so feeds stay calm.
  const PEEK_MS = 3000;
  const MAX_PEEKS_PER_PAGE = 3;
  const PEEK_MIN_WIDTH = 320;
  const PEEK_MIN_HEIGHT = 180;
  let peeksShown = 0;
  let peekUntil = 0;
  let peekTimer = null;
  const STATUS_RESET_MS = 2600;

  // Button texts follow the browser language: Turkish for tr, English otherwise.
  const IS_TR = /^tr\b/i.test(navigator.language || "");
  const TEXT = IS_TR
    ? {
        download: "İndir",
        aria: "Videoyu Limedrop ile indir",
        sending: "Gönderiliyor...",
        queued: "Kuyrukta ✓",
        started: "İndirme başlatıldı",
        pair: "Video+Ses",
        audio: "Ses",
        video: "Video",
        replay: "Tekrar oynat",
        noStream: "Bu video için yakalanmış akış bulunamadı. Videoyu oynatıp tekrar deneyin.",
        timeout: "Zaman aşımı — Limedrop masaüstü uygulaması açık mı?",
        extError: "Eklenti hatası",
        downloadError: "İndirme hatası",
        reload: "Sayfayı yenile",
        reloadHint: "Eklenti güncellendi, sekmeyi F5 ile yenileyin.",
        error: "Hata",
      }
    : {
        download: "Download",
        aria: "Download this video with Limedrop",
        sending: "Sending...",
        queued: "Queued ✓",
        started: "Download started",
        pair: "Video+Audio",
        audio: "Audio",
        video: "Video",
        replay: "Play again",
        noStream: "No captured stream for this video yet. Play the video and try again.",
        timeout: "Timed out — is the Limedrop desktop app running?",
        extError: "Extension error",
        downloadError: "Download error",
        reload: "Reload page",
        reloadHint: "The extension was updated; reload this tab (F5).",
        error: "Error",
      };

  const videoMeta = new WeakMap();
  let activeVideo = null;
  let hideTimer = null;
  let statusTimer = null;
  let buttonHovered = false;
  let rafPending = false;

  // The button lives inside a closed shadow root so page scripts cannot find,
  // restyle or script it; `isTrusted` on click blocks synthetic clicks.
  // Same look as the Limedrop desktop app: obsidian pill with the lime accent.
  const OVERLAY_CSS = `
:host { all: initial !important; }
.tool53-floating-btn {
  position: fixed;
  z-index: 2147483647;
  display: inline-flex;
  align-items: center;
  gap: 7px;
  padding: 7px 14px 7px 10px;
  border: 1px solid rgba(255, 255, 255, 0.14);
  border-radius: 999px;
  background: rgba(10, 10, 10, 0.9);
  color: #f5f5f5;
  font-family: "Inter", "Segoe UI", system-ui, -apple-system, BlinkMacSystemFont, sans-serif;
  font-size: 12.5px;
  font-weight: 700;
  line-height: 1;
  letter-spacing: 0.005em;
  box-shadow: 0 8px 24px rgba(0, 0, 0, 0.45);
  backdrop-filter: blur(10px);
  -webkit-backdrop-filter: blur(10px);
  cursor: pointer;
  user-select: none;
  opacity: 0;
  pointer-events: none;
  transform: translateY(-4px);
  transition: opacity 0.16s ease, transform 0.16s ease, background 0.16s ease, color 0.16s ease,
    border-color 0.16s ease;
}

.tool53-floating-btn.is-visible {
  opacity: 1;
  pointer-events: auto;
  transform: translateY(0);
}

.tool53-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 20px;
  height: 20px;
  border-radius: 999px;
  background: #b8f35b;
  color: #0a0a0a;
  flex-shrink: 0;
  transition: background 0.16s ease, color 0.16s ease;
}

.tool53-icon svg {
  width: 12px;
  height: 12px;
}

.tool53-floating-btn:hover {
  background: #b8f35b;
  border-color: #b8f35b;
  color: #0a0a0a;
}

.tool53-floating-btn:hover .tool53-icon {
  background: #0a0a0a;
  color: #b8f35b;
}

.tool53-floating-btn.is-busy {
  background: rgba(10, 10, 10, 0.9);
  border-color: rgba(184, 243, 91, 0.5);
  color: #f5f5f5;
  cursor: wait;
}

.tool53-floating-btn.is-ok {
  background: #b8f35b;
  border-color: #b8f35b;
  color: #0a0a0a;
}

.tool53-floating-btn.is-ok .tool53-icon {
  background: #0a0a0a;
  color: #b8f35b;
}

.tool53-floating-btn.is-error {
  background: rgba(40, 10, 10, 0.94);
  border-color: rgba(255, 82, 82, 0.55);
  color: #ff9b9b;
}

.tool53-floating-btn.is-error .tool53-icon {
  background: #ff7b7b;
  color: #1a0505;
}
`;
  const host = document.createElement("tool53-overlay");
  const shadow = host.attachShadow({ mode: "closed" });
  const styleEl = document.createElement("style");
  styleEl.textContent = OVERLAY_CSS;
  shadow.appendChild(styleEl);

  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "tool53-floating-btn";
  btn.setAttribute("aria-label", TEXT.aria);

  const DOWNLOAD_ICON_SVG = `
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
      <path d="M12 3v12"></path>
      <path d="m7 10 5 5 5-5"></path>
      <path d="M5 21h14"></path>
    </svg>`;

  function setButtonState(label, stateClass = "", title = "") {
    btn.classList.remove("is-busy", "is-ok", "is-error");
    if (stateClass) btn.classList.add(stateClass);
    btn.innerHTML = `<span class="tool53-icon">${DOWNLOAD_ICON_SVG}</span><span class="tool53-label"></span>`;
    btn.querySelector(".tool53-label").textContent = label;
    btn.title = title;
  }

  setButtonState(TEXT.download);

  function ensureMounted() {
    if (!btn.isConnected) shadow.appendChild(btn);
    if (!document.documentElement.contains(host)) {
      document.documentElement.appendChild(host);
    }
  }

  function recordVideoEvent(video, eventName) {
    const now = Date.now();
    const meta = videoMeta.get(video) || { firstSeenAt: now, lastPlayedAt: 0 };
    if (eventName === "play" || eventName === "playing" || eventName === "loadstart") {
      meta.lastPlayedAt = now;
    }
    videoMeta.set(video, meta);
  }

  function isEligibleVideo(video) {
    if (!video || video.tagName !== "VIDEO" || !video.isConnected) return false;
    const rect = video.getBoundingClientRect();
    if (rect.width < MIN_WIDTH || rect.height < MIN_HEIGHT) return false;
    if (
      rect.bottom <= 0 ||
      rect.right <= 0 ||
      rect.top >= window.innerHeight ||
      rect.left >= window.innerWidth
    ) {
      return false;
    }
    return true;
  }

  function positionButton() {
    if (!activeVideo || !isEligibleVideo(activeVideo)) {
      hideButton(true);
      return;
    }
    ensureMounted();
    const rect = activeVideo.getBoundingClientRect();
    const top = Math.max(8, Math.min(rect.top + 10, window.innerHeight - 40));
    const rightGap = Math.max(8, window.innerWidth - rect.right + 10);
    btn.style.top = `${Math.round(top)}px`;
    btn.style.right = `${Math.round(rightGap)}px`;
    btn.style.left = "auto";
    btn.classList.add("is-visible");
  }

  function scheduleReposition() {
    if (rafPending || !activeVideo) return;
    rafPending = true;
    requestAnimationFrame(() => {
      rafPending = false;
      positionButton();
    });
  }

  function showForVideo(video) {
    if (!isEligibleVideo(video)) return;
    if (hideTimer) {
      clearTimeout(hideTimer);
      hideTimer = null;
    }
    activeVideo = video;
    positionButton();
  }

  function hideButton(immediate = false) {
    if (buttonHovered && !immediate) return;
    if (hideTimer) {
      clearTimeout(hideTimer);
      hideTimer = null;
    }
    if (immediate) {
      btn.classList.remove("is-visible");
      activeVideo = null;
      return;
    }
    hideTimer = setTimeout(() => {
      if (!buttonHovered) {
        btn.classList.remove("is-visible");
        activeVideo = null;
      }
    }, HIDE_DELAY_MS);
  }

  function findVideoAtPoint(x, y) {
    const elements = document.elementsFromPoint(x, y);
    for (const el of elements) {
      if (el && el.tagName === "VIDEO" && isEligibleVideo(el)) {
        return el;
      }
    }
    // Fallback: check bounding rects for sites with invisible click overlays over <video>
    const videos = document.querySelectorAll("video");
    let best = null;
    let bestArea = Infinity;
    for (const video of videos) {
      if (!isEligibleVideo(video)) continue;
      const rect = video.getBoundingClientRect();
      if (x >= rect.left && x <= rect.right && y >= rect.top && y <= rect.bottom) {
        const area = rect.width * rect.height;
        if (area < bestArea) {
          bestArea = area;
          best = video;
        }
      }
    }
    return best;
  }

  function peekForVideo(video) {
    const meta = videoMeta.get(video);
    if (!meta || meta.peeked || peeksShown >= MAX_PEEKS_PER_PAGE) return;
    if (activeVideo && activeVideo !== video) return; // already showing elsewhere
    if (!isEligibleVideo(video)) return;
    const rect = video.getBoundingClientRect();
    if (rect.width < PEEK_MIN_WIDTH || rect.height < PEEK_MIN_HEIGHT) return;
    meta.peeked = true;
    peeksShown += 1;
    peekUntil = Date.now() + PEEK_MS;
    showForVideo(video);
    if (peekTimer) clearTimeout(peekTimer);
    peekTimer = setTimeout(() => {
      peekTimer = null;
      if (activeVideo === video && !buttonHovered && lastHoveredVideo !== video) {
        hideButton(false);
      }
    }, PEEK_MS);
  }

  function bindVideo(video) {
    if (!video || video.dataset.tool53Bound === "1") return;
    video.dataset.tool53Bound = "1";
    recordVideoEvent(video, "seen");
    for (const evt of ["play", "playing", "loadstart"]) {
      video.addEventListener(evt, () => recordVideoEvent(video, evt), { passive: true });
    }
    video.addEventListener("playing", () => peekForVideo(video), { passive: true });
  }

  function scanVideos() {
    const videos = document.querySelectorAll("video");
    for (const v of videos) bindVideo(v);
  }

  btn.addEventListener("mouseenter", () => {
    buttonHovered = true;
    if (hideTimer) {
      clearTimeout(hideTimer);
      hideTimer = null;
    }
  });

  btn.addEventListener("mouseleave", () => {
    buttonHovered = false;
    hideButton(false);
  });

  function extractDomVideoId(video) {
    const poster = String(video?.poster || video?.getAttribute?.("poster") || "");
    if (poster) {
      // X/Twitter video posters directly embed the exact amplify_video / ext_tw_video numeric ID
      const twMatch = poster.match(/\/(?:ext_tw_video_thumb|amplify_video_thumb|tweet_video_thumb)\/(\d+)\//);
      if (twMatch) return `tw_${twMatch[1]}`;
    }

    // TikTok wraps <video> inside elements like id="xgwrapper-0-7384729182736451234"
    let node = video;
    let depth = 0;
    while (node && depth < 12) {
      if (typeof node.id === "string") {
        const xgMatch = node.id.match(/xgwrapper-\d+-(\d{10,})/);
        if (xgMatch) return `tt_${xgMatch[1]}`;
      }
      node = node.parentElement;
      depth += 1;
    }

    return "";
  }

  function findContainerPermalink(video) {
    // On X/Twitter, prefer the enclosing tweet's own timestamp permalink (avoids quote/reply links)
    const tweetArticle = video?.closest?.('article[data-testid="tweet"]');
    if (tweetArticle) {
      const timeLink = tweetArticle.querySelector('time')?.closest?.('a[href*="/status/"]');
      if (timeLink?.href) return timeLink.href;
    }

    // Walk up from the <video> element to find a specific post/reel/video permalink
    const SPECIFIC_REEL_RE = /\/(?:reel|reels|p|tv)\/[A-Za-z0-9_-]{5,}/;
    const SPECIFIC_X_RE = /\/status\/\d+/;
    const SPECIFIC_TIKTOK_RE = /\/@[^/]+\/video\/\d+/;
    let node = video;
    let depth = 0;
    const MAX_DEPTH = 14;
    while (node && depth < MAX_DEPTH) {
      if (node.querySelectorAll) {
        const links = node.querySelectorAll(
          'a[href*="/reel/"], a[href*="/reels/"], a[href*="/p/"], a[href*="/tv/"], a[href*="/status/"], a[href*="/video/"]',
        );
        for (const link of links) {
          if (
            link?.href &&
            (SPECIFIC_REEL_RE.test(link.href) ||
              SPECIFIC_X_RE.test(link.href) ||
              SPECIFIC_TIKTOK_RE.test(link.href))
          ) {
            return link.href;
          }
        }
      }
      if (node.tagName === "ARTICLE") break;
      node = node.parentElement;
      depth += 1;
    }
    return "";
  }

  // Asks tt_bridge.js (TikTok MAIN world) for the clicked video's item id and
  // the CDN URLs of all its qualities, read from TikTok's own page data.
  function queryTikTokHints(video) {
    const pageHost = window.location.hostname.toLowerCase();
    if (pageHost !== "tiktok.com" && !pageHost.endsWith(".tiktok.com")) {
      return Promise.resolve({ itemId: null, files: [], found: false });
    }
    const reqId = `t53tt_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
    video.setAttribute("data-tool53-req", reqId);

    return new Promise((resolve) => {
      let settled = false;
      const done = (result) => {
        if (settled) return;
        settled = true;
        window.removeEventListener("message", onMsg);
        clearTimeout(timer);
        if (video.getAttribute("data-tool53-req") === reqId) {
          video.removeAttribute("data-tool53-req");
        }
        resolve(result);
      };
      const onMsg = (event) => {
        if (
          event.source === window &&
          event.data?.type === "TOOL53_TT_HINT_RESPONSE" &&
          event.data.reqId === reqId
        ) {
          done({
            itemId: event.data.itemId ? String(event.data.itemId) : null,
            files: Array.isArray(event.data.files) ? event.data.files.slice(0, 40) : [],
            found: Boolean(event.data.found),
          });
        }
      };
      const timer = setTimeout(() => done({ itemId: null, files: [], found: false }), 250);
      window.addEventListener("message", onMsg);
      window.postMessage({ type: "TOOL53_TT_HINT_REQUEST", reqId }, "*");
    });
  }

  function queryInstagramHints(video) {
    const pageHost = window.location.hostname.toLowerCase();
    if (pageHost !== "instagram.com" && !pageHost.endsWith(".instagram.com")) {
      return Promise.resolve({ assetIds: [], urls: [] });
    }
    const reqId = `t53_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`;
    video.setAttribute("data-tool53-req", reqId);

    return new Promise((resolve) => {
      let settled = false;
      const done = (result) => {
        if (settled) return;
        settled = true;
        window.removeEventListener("message", onMsg);
        clearTimeout(timer);
        if (video.getAttribute("data-tool53-req") === reqId) {
          video.removeAttribute("data-tool53-req");
        }
        resolve(result);
      };

      const onMsg = (event) => {
        if (
          event.source === window &&
          event.data?.type === "TOOL53_IG_HINT_RESPONSE" &&
          event.data.reqId === reqId
        ) {
          done({
            assetIds: Array.isArray(event.data.assetIds) ? event.data.assetIds : [],
            urls: Array.isArray(event.data.urls) ? event.data.urls : [],
            bridgeDebug: event.data.bridgeDebug || null,
          });
        }
      };

      const timer = setTimeout(() => done({ assetIds: [], urls: [] }), 250);
      window.addEventListener("message", onMsg);
      window.postMessage({ type: "TOOL53_IG_HINT_REQUEST", reqId }, "*");
    });
  }

  btn.addEventListener("click", async (e) => {
    e.preventDefault();
    e.stopPropagation();
    e.stopImmediatePropagation();
    // Only a real user click may start a download; page scripts can dispatch synthetic events.
    if (!e.isTrusted) return;

    const targetVideo = activeVideo;
    if (!targetVideo) return;

    if (statusTimer) clearTimeout(statusTimer);
    btn.disabled = true;
    setButtonState(TEXT.sending, "is-busy");

    try {
      const meta = videoMeta.get(targetVideo) || {};
      const videoSrc =
        targetVideo.currentSrc ||
        targetVideo.src ||
        targetVideo.querySelector?.("source[src]")?.src ||
        "";
      const containerPageUrl = findContainerPermalink(targetVideo);
      const posterVideoId = extractDomVideoId(targetVideo);
      const igHints = await queryInstagramHints(targetVideo);
      const ttHints = await queryTikTokHints(targetVideo);
      const payload = {
        type: "DOWNLOAD_FOR_VIDEO",
        videoSrc,
        posterVideoId,
        pageUrl: window.location.href,
        containerPageUrl,
        igAssetIds: igHints.assetIds,
        igUrls: igHints.urls,
        igBridgeDebug: igHints.bridgeDebug || null,
        ttItemId: ttHints.itemId,
        ttFiles: ttHints.files,
        pageTitle: document.title || "",
        isPlaying: !targetVideo.paused && !targetVideo.ended,
        videoPlayedAt: meta.lastPlayedAt || 0,
        firstSeenAt: meta.firstSeenAt || 0,
        clickedAt: Date.now(),
      };

      const response = await new Promise((resolve, reject) => {
        let settled = false;
        const timer = setTimeout(() => {
          if (settled) return;
          settled = true;
          reject(new Error(TEXT.timeout));
        }, 12000);

        chrome.runtime.sendMessage(payload, (res) => {
          if (settled) return;
          settled = true;
          clearTimeout(timer);
          if (chrome.runtime.lastError) {
            reject(new Error(chrome.runtime.lastError.message || TEXT.extError));
          } else {
            resolve(res);
          }
        });
      });

      btn.disabled = false;
      if (response && response.ok) {
        const suffix =
          response.entryType === "pair"
            ? ` (${TEXT.pair})`
            : response.kind === "audio"
              ? ` (${TEXT.audio})`
              : response.kind === "hls"
                ? " (HLS)"
                : response.kind === "dash"
                  ? " (DASH)"
                  : ` (${TEXT.video})`;
        setButtonState(`${TEXT.queued}${suffix}`, "is-ok", response.title || TEXT.started);
      } else {
        setButtonState(
          TEXT.replay,
          "is-error",
          response?.error || TEXT.noStream,
        );
      }
    } catch (err) {
      btn.disabled = false;
      const msg = String(err?.message || err || TEXT.downloadError);
      if (msg.toLowerCase().includes("context invalidated")) {
        setButtonState(TEXT.reload, "is-error", TEXT.reloadHint);
      } else {
        setButtonState(TEXT.error, "is-error", msg);
      }
    }
    statusTimer = setTimeout(() => {
      setButtonState(TEXT.download);
    }, STATUS_RESET_MS);
  });

  // Track mouse movement globally so transparent overlays (like Instagram Reels) still trigger the button
  let lastMoveTime = 0;
  let lastHoveredVideo = null;
  document.addEventListener(
    "mousemove",
    (e) => {
      const now = Date.now();
      if (now - lastMoveTime < 60) return;
      lastMoveTime = now;
      if (e.target === host) return;
      const hoveredVideo = findVideoAtPoint(e.clientX, e.clientY);
      lastHoveredVideo = hoveredVideo;
      if (hoveredVideo) {
        bindVideo(hoveredVideo);
        showForVideo(hoveredVideo);
      } else if (activeVideo && Date.now() > peekUntil) {
        hideButton(false);
      }
    },
    { passive: true },
  );

  window.addEventListener("scroll", scheduleReposition, { passive: true, capture: true });
  window.addEventListener("resize", scheduleReposition, { passive: true });

  const observer = new MutationObserver(() => scanVideos());
  observer.observe(document.documentElement, { childList: true, subtree: true });

  scanVideos();
})();
