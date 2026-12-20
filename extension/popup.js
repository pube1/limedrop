/**
 * Popup UI controller for Limedrop Chrome MV3 extension.
 */

import { clearTab, getTabStreams } from "./lib/capture.js";
import { normalizeCapturedStream } from "./lib/sites.js";
import { groupStreamsIntoEntries } from "./lib/pairing.js";
import { checkBackendHealth, downloadEntry, LINK_EXPIRED_MESSAGE } from "./lib/api_client.js";
import { getLanguage, t } from "./lib/i18n.js";

const PRESERVE_RANGE_KEY = "preserveRange";

export function formatBytes(bytes) {
  if (!Number.isFinite(bytes) || bytes <= 0) return t("unknownSize");
  const units = ["B", "KB", "MB", "GB"];
  let value = bytes;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  const fixed = idx === 0 ? String(Math.round(value)) : value.toFixed(1);
  return `${fixed} ${units[idx]}`;
}

export function formatTimestamp(ts) {
  if (!Number.isFinite(ts) || ts <= 0) return "";
  try {
    return new Date(ts).toLocaleTimeString([], {
      hour: "2-digit",
      minute: "2-digit",
      second: "2-digit",
    });
  } catch {
    return "";
  }
}

function showError(message) {
  const banner = document.getElementById("error-banner");
  if (!banner) return;
  if (!message) {
    banner.textContent = "";
    banner.classList.add("hidden");
    return;
  }
  banner.textContent = message;
  banner.classList.remove("hidden");
}

function setConnectionBadge(state, text) {
  const badge = document.getElementById("connection-badge");
  const label = document.getElementById("connection-text");
  if (!badge) return;
  const variant = state === "ok" ? "ok" : state === "error" ? "error" : "pending";
  badge.className = `pill pill-${variant}`;
  if (label) label.textContent = text;
  else badge.textContent = text;
}

function setStreamCount(n) {
  const el = document.getElementById("stream-count");
  if (el) el.textContent = t(n === 1 ? "streamsOne" : "streamsOther", { n });
}

function renderEmpty(container, title, body) {
  container.innerHTML = "";
  const empty = document.createElement("div");
  empty.className = "empty-state";
  if (title) {
    const h2 = document.createElement("h2");
    h2.textContent = title;
    empty.append(h2);
  }
  const p = document.createElement("p");
  p.textContent = body;
  empty.append(p);
  container.append(empty);
}

function applyStaticTranslations() {
  document.documentElement.setAttribute("lang", getLanguage());
  for (const el of document.querySelectorAll("[data-i18n]")) {
    el.textContent = t(el.getAttribute("data-i18n"));
  }
  const rangeLabel = document.getElementById("preserve-range-label");
  if (rangeLabel) rangeLabel.title = t("preserveRangeHint");
}

async function getActiveTab() {
  const tabs = await chrome.tabs.query({ active: true, currentWindow: true });
  return tabs?.[0] || null;
}

async function loadPreserveRangeSetting() {
  try {
    const data = await chrome.storage.local.get(PRESERVE_RANGE_KEY);
    return Boolean(data?.[PRESERVE_RANGE_KEY]);
  } catch {
    return false;
  }
}

async function savePreserveRangeSetting(value) {
  try {
    await chrome.storage.local.set({ [PRESERVE_RANGE_KEY]: Boolean(value) });
  } catch {
    // Ignore storage write errors
  }
}

function renderEntryCard(entry) {
  const card = document.createElement("article");
  card.className = "stream-card";

  const top = document.createElement("div");
  top.className = "stream-top";

  const titleEl = document.createElement("div");
  titleEl.className = "stream-title";
  titleEl.textContent =
    entry.type === "pair" ? entry.title : entry.stream.title || t("capturedMedia");

  const downloadBtn = document.createElement("button");
  downloadBtn.type = "button";
  downloadBtn.className = "btn btn-primary";
  downloadBtn.textContent = t("download");
  downloadBtn.addEventListener("click", async () => {
    showError("");
    downloadBtn.disabled = true;
    downloadBtn.textContent = t("sending");
    try {
      await downloadEntry(entry);
      downloadBtn.textContent = t("queued");
      downloadBtn.classList.add("is-done");
      setConnectionBadge("ok", t("connected"));
    } catch (err) {
      downloadBtn.disabled = false;
      downloadBtn.textContent = t("retry");
      if (err?.code === "LINK_EXPIRED" || String(err?.message || "").includes(LINK_EXPIRED_MESSAGE)) {
        showError(t("linkExpired"));
      } else {
        showError(err?.message || t("sendFailed"));
      }
    }
  });

  top.append(titleEl, downloadBtn);
  card.append(top);

  // One plain summary line: quality · what it is · size. Technical details
  // (MIME types, stream URL, capture time) only show in the card's tooltip.
  const meta = document.createElement("div");
  meta.className = "meta-row";
  const addTag = (text, extraClass = "") => {
    const tag = document.createElement("span");
    tag.className = extraClass ? `tag ${extraClass}` : "tag";
    tag.textContent = text;
    meta.append(tag);
  };

  const isPair = entry.type === "pair";
  const s = isPair ? null : entry.stream;
  const quality = isPair ? entry.quality : s.quality;
  if (quality && !String(quality).includes("/")) addTag(quality);

  if (isPair) addTag(t("pair"), "tag-pair");
  else addTag(s.kind === "audio" ? t("audioOnly") : t("video"));

  const size = isPair ? entry.totalSize : s.expectedSize;
  if (Number.isFinite(size) && size > 0) {
    const sizeSpan = document.createElement("span");
    sizeSpan.textContent = formatBytes(size);
    meta.append(sizeSpan);
  }

  card.append(meta);

  const displayUrl = isPair ? entry.video.normalizedUrl : s.normalizedUrl;
  const mimes = isPair
    ? `${entry.video.mime || "video"} + ${entry.audio.mime || "audio"}`
    : s.mime || s.kind || "";
  const captured = formatTimestamp(entry.capturedAt);
  card.title = [mimes, captured, displayUrl].filter(Boolean).join("\n");

  return card;
}

async function refreshStreams(preserveRange) {
  const container = document.getElementById("streams-list");
  if (!container) return;

  const tab = await getActiveTab();
  if (!tab || typeof tab.id !== "number") {
    setStreamCount(0);
    renderEmpty(container, "", t("noTab"));
    return;
  }

  const rawStreams = await getTabStreams(tab.id, chrome.storage.session);
  const renormalized = rawStreams.map((s) =>
    normalizeCapturedStream(s, { preserveRange }),
  );
  const entries = groupStreamsIntoEntries(renormalized, { proximityMs: 5000 });

  setStreamCount(entries.length);
  container.innerHTML = "";
  if (entries.length === 0) {
    renderEmpty(container, t("emptyTitle"), t("emptyBody"));
    return;
  }

  for (const entry of entries) {
    container.append(renderEntryCard(entry));
  }
}

async function refreshConnectionStatus() {
  setConnectionBadge("pending", t("pairing"));
  try {
    const { auth } = await checkBackendHealth();
    setConnectionBadge("ok", t("connectedPort", { port: auth.port }));
  } catch (err) {
    setConnectionBadge("error", t("offline"));
    if (err?.message && !err.message.includes("Failed to fetch")) {
      showError(err.message);
    } else {
      showError(t("openApp"));
    }
  }
}

async function initPopup() {
  applyStaticTranslations();
  const toggle = document.getElementById("preserve-range-toggle");
  const refreshBtn = document.getElementById("refresh-btn");
  const clearBtn = document.getElementById("clear-btn");

  const preserveRange = await loadPreserveRangeSetting();
  if (toggle) {
    toggle.checked = preserveRange;
    toggle.addEventListener("change", async () => {
      await savePreserveRangeSetting(toggle.checked);
      await refreshStreams(toggle.checked);
    });
  }

  if (refreshBtn) {
    refreshBtn.addEventListener("click", async () => {
      showError("");
      await refreshStreams(Boolean(toggle?.checked));
      await refreshConnectionStatus();
    });
  }

  if (clearBtn) {
    clearBtn.addEventListener("click", async () => {
      const tab = await getActiveTab();
      if (tab && typeof tab.id === "number") {
        await clearTab(tab.id, chrome.storage.session);
      }
      showError("");
      await refreshStreams(Boolean(toggle?.checked));
    });
  }

  await refreshStreams(preserveRange);
  await refreshConnectionStatus();
}

if (typeof document !== "undefined") {
  document.addEventListener("DOMContentLoaded", () => {
    void initPopup();
  });
}
