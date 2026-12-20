/**
 * DOM controller for the Limedrop Tauri desktop UI.
 */

import { createApiClient, getTauriInvoke, LINK_EXPIRED_MESSAGE } from "./api.js";
import { applyTranslations, detectLanguage, setLanguage, t } from "./i18n.js";
import {
  ACTIVE_STATUSES,
  applyDownloadsSnapshot,
  applySettings,
  createInitialState,
  extensionGateState,
  formatBytes,
  formatEta,
  formatSpeed,
  groupDisplayItems,
  reduceQueueEvent,
} from "./state.js";

const THEME_STORAGE_KEY = "tool53.ui.theme";

let state = createInitialState();
let api = null;
let liveStreamHandle = null;

function $(id) {
  return document.getElementById(id);
}

function getInitialTheme() {
  try {
    const saved = globalThis.localStorage?.getItem(THEME_STORAGE_KEY);
    if (saved === "light" || saved === "dark") return saved;
  } catch {
    // ignore storage access issues
  }
  if (globalThis.matchMedia?.("(prefers-color-scheme: light)")?.matches) {
    return "light";
  }
  return "dark";
}

function applyTheme(theme) {
  document.documentElement.setAttribute("data-theme", theme);
  const toggleBtn = $("theme-toggle");
  if (toggleBtn) {
    const label = theme === "dark" ? t("theme.toLight") : t("theme.toDark");
    toggleBtn.title = label;
    toggleBtn.setAttribute("aria-label", label);
  }
  try {
    globalThis.localStorage?.setItem(THEME_STORAGE_KEY, theme);
  } catch {
    // ignore
  }
}

function showGlobalBanner(message, variant = "error") {
  const banner = $("global-banner");
  if (!banner) return;
  if (!message) {
    banner.textContent = "";
    banner.className = "banner hidden";
    return;
  }
  banner.textContent = message;
  banner.className = variant === "ok" ? "banner banner-ok" : "banner";
}

function setSettingsFeedback(message, variant = "ok") {
  const el = $("settings-feedback");
  if (!el) return;
  el.textContent = message || "";
  el.className = message ? `form-feedback ${variant}` : "form-feedback";
}

// Last known backend port, only shown in the connection pill's tooltip.
let knownPort = null;

function updateConnectionHeader(statusInfo) {
  const badge = $("connection-badge");
  const text = $("connection-text");

  if (statusInfo?.port) knownPort = statusInfo.port;
  if (!badge || !text) return;

  const mode = statusInfo?.mode || "disconnected";
  const connState = statusInfo?.state || "connecting";

  if (connState === "connected") {
    badge.className = "pill pill-ok";
    text.textContent = t("conn.connected");
    const modeName = mode === "sse" ? "SSE" : "WebSocket";
    badge.title = knownPort
      ? t("conn.detail", { mode: modeName, port: knownPort })
      : t("conn.detailNoPort", { mode: modeName });
  } else if (connState === "reconnecting" || connState === "connecting") {
    badge.className = "pill pill-pending";
    badge.title = "";
    text.textContent = connState === "reconnecting" ? t("conn.reconnecting") : t("conn.connecting");
  } else {
    badge.className = "pill pill-error";
    badge.title = "";
    text.textContent = t("conn.offline");
  }
}

function switchTab(tabName) {
  state = { ...state, activeTab: tabName };
  const downloadsBtn = $("tab-downloads");
  const settingsBtn = $("tab-settings");
  const downloadsView = $("view-downloads");
  const settingsView = $("view-settings");

  if (downloadsBtn && settingsBtn && downloadsView && settingsView) {
    const isDownloads = tabName === "downloads";
    downloadsBtn.classList.toggle("active", isDownloads);
    settingsBtn.classList.toggle("active", !isDownloads);
    downloadsView.classList.toggle("hidden", !isDownloads);
    settingsView.classList.toggle("hidden", isDownloads);
  }
}

function statusPillClass(status) {
  switch (status) {
    case "completed":
      return "pill pill-ok";
    case "muxing":
      return "pill pill-mux";
    case "failed":
    case "expired":
      return "pill pill-error";
    default:
      return "pill pill-pending";
  }
}

function statusLabel(entry) {
  if (entry.status === "completed" && entry.isMuxed) return t("status.completedMuxed");
  const key = `status.${entry.status}`;
  const label = t(key);
  if (label !== key) return label;
  return entry.status.charAt(0).toUpperCase() + entry.status.slice(1);
}

/**
 * Turns an API/network error into a sentence a normal user understands.
 * The raw message is kept only where it carries useful detail (validation).
 */
function friendlyError(err, fallbackKey) {
  if (!err) return t(fallbackKey);
  const raw = String(err.message || "");
  if (err instanceof TypeError || /failed to fetch|networkerror|load failed/i.test(raw)) {
    return t("err.network");
  }
  const code = String(err.code || "");
  if (code === "invalid_request") {
    return t("err.invalid_request", { detail: raw || "?" });
  }
  const key = `err.${code}`;
  const known = t(key);
  if (known !== key) return known;
  return raw || t(fallbackKey);
}

async function runItemAction(btn, fn) {
  if (btn) btn.disabled = true;
  showGlobalBanner("");
  try {
    await fn();
  } catch (err) {
    if (err?.code === "LINK_EXPIRED" || String(err?.message || "").includes(LINK_EXPIRED_MESSAGE)) {
      showGlobalBanner(t("card.linkExpired"), "error");
    } else {
      showGlobalBanner(friendlyError(err, "card.actionFailed"), "error");
    }
  } finally {
    if (btn) btn.disabled = false;
  }
}

async function handlePauseEntry(entry) {
  const activeTracks = entry.tracks.filter((t) => ACTIVE_STATUSES.has(t.status) && t.status !== "muxing");
  const targets = activeTracks.length > 0 ? activeTracks : [entry.primary];
  for (const t of targets) {
    const updated = await api.pauseDownload(t.id);
    if (updated?.id) {
      state = reduceQueueEvent(state, { type: "download_updated", download: updated });
    }
  }
  renderDownloads();
}

async function handleResumeEntry(entry) {
  const resumable = entry.tracks.filter((t) =>
    ["paused", "failed", "expired"].includes(t.status),
  );
  const targets = resumable.length > 0 ? resumable : [entry.primary];
  for (const t of targets) {
    const updated = await api.resumeDownload(t.id);
    if (updated?.id) {
      state = reduceQueueEvent(state, { type: "download_updated", download: updated });
    }
  }
  renderDownloads();
}

async function handleDeleteEntry(entry) {
  for (const t of entry.tracks) {
    await api.deleteDownload(t.id, false);
    state = reduceQueueEvent(state, { type: "download_deleted", download_id: t.id });
  }
  renderDownloads();
}

function renderDownloadCard(entry) {
  const card = document.createElement("article");
  card.className = "download-card";
  card.dataset.id = entry.id;

  const header = document.createElement("div");
  header.className = "card-header";

  const titleWrap = document.createElement("div");
  titleWrap.className = "card-title-wrap";

  const titleEl = document.createElement("div");
  titleEl.className = "card-title";
  titleEl.textContent = entry.title;
  titleWrap.append(titleEl);

  if (entry.filePath) {
    const pathEl = document.createElement("div");
    pathEl.className = "card-path";
    pathEl.textContent = entry.filePath;
    pathEl.title = entry.filePath;
    titleWrap.append(pathEl);
  }

  const badges = document.createElement("div");
  badges.className = "card-badges";

  if (entry.type === "pair") {
    const pairTag = document.createElement("span");
    pairTag.className = entry.isMuxed ? "tag tag-muxed" : "tag tag-pair";
    pairTag.textContent = entry.isMuxed ? t("tag.muxed") : t("tag.pair");
    badges.append(pairTag);
  } else {
    const kindTag = document.createElement("span");
    kindTag.className = "tag";
    const kindKey = `tag.${entry.kind}`;
    const kindLabel = t(kindKey);
    kindTag.textContent = kindLabel === kindKey ? entry.kind : kindLabel;
    badges.append(kindTag);
  }

  if (entry.quality) {
    const qTag = document.createElement("span");
    qTag.className = "tag";
    qTag.textContent = entry.quality;
    badges.append(qTag);
  }

  const statusPill = document.createElement("span");
  statusPill.className = statusPillClass(entry.status);
  statusPill.textContent = statusLabel(entry);
  badges.append(statusPill);

  header.append(titleWrap, badges);
  card.append(header);

  const track = document.createElement("div");
  track.className = "progress-track";
  const fill = document.createElement("div");
  fill.className = "progress-fill";

  if (entry.status === "completed") {
    fill.classList.add("completed");
    fill.style.width = "100%";
  } else if (entry.status === "muxing") {
    fill.classList.add("muxing");
  } else if (entry.status === "failed" || entry.status === "expired") {
    fill.classList.add("error");
    fill.style.width = `${entry.progressPct ?? 100}%`;
  } else if (entry.progressPct === null && ACTIVE_STATUSES.has(entry.status)) {
    fill.classList.add("indeterminate");
  } else {
    fill.style.width = `${entry.progressPct ?? 0}%`;
  }
  track.append(fill);
  card.append(track);

  if (entry.status === "expired" || entry.errorCode === "LINK_EXPIRED") {
    const expiredBox = document.createElement("div");
    expiredBox.className = "expired-alert";
    expiredBox.textContent = t("card.linkExpired");
    if (entry.errorMessage && !entry.errorMessage.includes(LINK_EXPIRED_MESSAGE)) {
      expiredBox.title = `${t("card.technicalDetails")}: ${entry.errorMessage}`;
    }
    card.append(expiredBox);
  } else if (entry.status === "failed" && entry.errorMessage) {
    // Downloader errors are technical (HTTP codes, I/O errors): show a plain
    // sentence and keep the raw text in the tooltip for troubleshooting.
    const errBox = document.createElement("div");
    errBox.className = "expired-alert";
    errBox.textContent = t("card.failedGeneric");
    errBox.title = `${t("card.technicalDetails")}: ${entry.errorMessage}`;
    card.append(errBox);
  }

  const metrics = document.createElement("div");
  metrics.className = "card-metrics";

  const left = document.createElement("div");
  left.className = "metrics-left";

  const bytesSpan = document.createElement("span");
  const totalLabel = entry.totalBytes !== null ? formatBytes(entry.totalBytes) : t("card.unknownSize");
  bytesSpan.textContent = `${formatBytes(entry.downloadedBytes)} / ${totalLabel}`;
  left.append(bytesSpan);

  if (entry.progressPct !== null) {
    const pctSpan = document.createElement("span");
    pctSpan.textContent = `${entry.progressPct.toFixed(1)}%`;
    left.append(pctSpan);
  }

  if (entry.status === "downloading") {
    const speedSpan = document.createElement("span");
    speedSpan.textContent = formatSpeed(entry.speedBps);
    left.append(speedSpan);

    if (entry.totalBytes && entry.totalBytes > entry.downloadedBytes) {
      const etaSpan = document.createElement("span");
      etaSpan.textContent = t("card.eta", { eta: formatEta(entry.totalBytes - entry.downloadedBytes, entry.speedBps) });
      left.append(etaSpan);
    }
  }

  const actions = document.createElement("div");
  actions.className = "card-actions";

  if (["queued", "probing", "downloading"].includes(entry.status)) {
    const pauseBtn = document.createElement("button");
    pauseBtn.type = "button";
    pauseBtn.className = "btn btn-secondary btn-sm";
    pauseBtn.textContent = t("card.pause");
    pauseBtn.addEventListener("click", () => runItemAction(pauseBtn, () => handlePauseEntry(entry)));
    actions.append(pauseBtn);
  }

  if (entry.status === "paused") {
    const resumeBtn = document.createElement("button");
    resumeBtn.type = "button";
    resumeBtn.className = "btn btn-primary btn-sm";
    resumeBtn.textContent = t("card.resume");
    resumeBtn.addEventListener("click", () => runItemAction(resumeBtn, () => handleResumeEntry(entry)));
    actions.append(resumeBtn);
  }

  if (entry.status === "failed" || entry.status === "expired") {
    const retryBtn = document.createElement("button");
    retryBtn.type = "button";
    retryBtn.className = "btn btn-primary btn-sm";
    retryBtn.textContent = t("card.retry");
    retryBtn.addEventListener("click", () => runItemAction(retryBtn, () => handleResumeEntry(entry)));
    actions.append(retryBtn);
  }

  if (entry.filePath && entry.status === "completed") {
    const openBtn = document.createElement("button");
    openBtn.type = "button";
    openBtn.className = "btn btn-secondary btn-sm";
    openBtn.textContent = t("card.openFolder");
    openBtn.addEventListener("click", () =>
      runItemAction(openBtn, () => api.openDownloadFolder(entry.filePath)),
    );
    actions.append(openBtn);
  }

  const deleteBtn = document.createElement("button");
  deleteBtn.type = "button";
  deleteBtn.className = "btn btn-danger btn-sm";
  deleteBtn.textContent = t("card.delete");
  deleteBtn.addEventListener("click", () => runItemAction(deleteBtn, () => handleDeleteEntry(entry)));
  actions.append(deleteBtn);

  metrics.append(left, actions);
  card.append(metrics);

  return card;
}

function renderDownloads() {
  const container = $("downloads-list");
  if (!container) return;

  const items = groupDisplayItems(state.downloads);
  const activeCount = items.filter((i) => ACTIVE_STATUSES.has(i.status)).length;
  const totalSpeed = items.reduce((sum, i) => sum + (i.speedBps || 0), 0);

  const statTotal = $("stat-total");
  const statActive = $("stat-active");
  const statSpeed = $("stat-speed");
  const activeBadge = $("active-count-badge");

  if (statTotal) {
    statTotal.textContent = t(items.length === 1 ? "stats.items.one" : "stats.items.other", { n: items.length });
  }
  if (statActive) statActive.textContent = t("stats.active", { n: activeCount });
  if (statSpeed) statSpeed.textContent = totalSpeed > 0 ? formatSpeed(totalSpeed) : "0 B/s";
  if (activeBadge) {
    activeBadge.textContent = String(activeCount);
    activeBadge.classList.toggle("hidden", activeCount === 0);
  }

  container.innerHTML = "";
  if (items.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty-state";
    const h2 = document.createElement("h2");
    h2.textContent = t("downloads.emptyTitle");
    const p = document.createElement("p");
    // Trusted string from i18n.js (contains <strong>).
    p.innerHTML = t("downloads.emptyFirstTime");
    empty.append(h2, p);
    container.append(empty);
    return;
  }

  for (const entry of items) {
    container.append(renderDownloadCard(entry));
  }
}

function renderSettingsForm() {
  const s = state.settings;
  if (!s) return;
  if ($("setting-download-dir")) $("setting-download-dir").value = s.download_dir ?? "";
  if ($("setting-max-concurrent")) $("setting-max-concurrent").value = String(s.max_concurrent_downloads ?? 3);
  if ($("setting-parts")) $("setting-parts").value = String(s.parts_per_download ?? 8);
  if ($("setting-max-retries")) $("setting-max-retries").value = String(s.max_retries_per_part ?? 4);
  if ($("setting-server-port")) $("setting-server-port").value = String(s.server_port ?? 17845);
  if ($("setting-ffmpeg-path")) $("setting-ffmpeg-path").value = s.ffmpeg_path ?? "";
  if ($("setting-extension-ids")) {
    $("setting-extension-ids").value = Array.isArray(s.allowed_extension_ids)
      ? s.allowed_extension_ids.join(", ")
      : "";
  }
}

async function refreshAllData() {
  const [downloads, settings] = await Promise.all([
    api.listDownloads(),
    api.getSettings(),
  ]);
  state = applyDownloadsSnapshot(state, downloads);
  state = applySettings(state, settings);
  renderDownloads();
  renderSettingsForm();
}

function startLiveUpdates() {
  if (liveStreamHandle) {
    liveStreamHandle.close();
  }
  liveStreamHandle = api.connectLiveEvents({
    onStatusChange(statusInfo) {
      state = { ...state, connection: { ...state.connection, ...statusInfo } };
      updateConnectionHeader(statusInfo);
    },
    onEvent(evt) {
      state = reduceQueueEvent(state, evt);
      renderDownloads();
    },
    onError(err) {
      if (err?.message) {
        updateConnectionHeader({ mode: state.connection.mode, state: "reconnecting", port: state.connection.port });
      }
    },
  });
}

const GATE_POLL_BLOCKED_MS = 3000;
const GATE_POLL_IDLE_MS = 60000;
let gateTimer = null;
// "Skip for now" hides the gate until the app is restarted.
let gateSkipped = false;

function bindExtensionInstallButton(btnId, feedbackId) {
  const btn = $(btnId);
  if (!btn) return;
  btn.addEventListener("click", async () => {
    const feedback = $(feedbackId);
    const setFeedback = (msg, variant) => {
      if (!feedback) return;
      feedback.textContent = msg;
      feedback.className = msg ? `form-feedback ${variant}` : "form-feedback";
    };
    btn.disabled = true;
    setFeedback("", "ok");
    try {
      const res = await api.prepareExtensionInstall(btn.dataset.browser || "chrome");
      const page = res?.extensions_page || "chrome://extensions";
      let next;
      if (!res?.browser_opened) {
        next = t("ext.browserNotFound", { page });
      } else if (res?.copied_to_clipboard) {
        next = t("ext.nextCopied", { page });
      } else {
        next = t("ext.nextNotCopied", { page });
      }
      setFeedback(`${t("ext.ready", { path: res?.path })} ${next}`, res?.browser_opened ? "ok" : "error");
    } catch (err) {
      setFeedback(err?.message || t("ext.prepareFailed"), "error");
    } finally {
      btn.disabled = false;
    }
  });
}

function renderExtensionStatusLine(status) {
  const line = $("extension-status-line");
  if (!line) return;
  if (!status) {
    line.textContent = "";
    line.className = "extension-status-line";
    return;
  }
  const version = status.version ? ` (v${status.version})` : "";
  if (status.connected) {
    line.textContent = t("ext.statusConnected", { version });
    line.className = "extension-status-line ok";
  } else if (status.installed) {
    line.textContent = t("ext.statusInstalled", { version });
    line.className = "extension-status-line ok";
  } else {
    line.textContent = t("ext.statusMissing");
    line.className = "extension-status-line warn";
  }
}

function renderExtensionGate(status) {
  const gate = $("extension-gate");
  if (!gate) return false;
  const { block, reason } = extensionGateState(status);
  gate.classList.toggle("hidden", !block || gateSkipped);
  const reasonEl = $("extension-gate-reason");
  if (block && reasonEl) {
    reasonEl.textContent = reason === "stale" ? t("gate.reasonStale") : t("gate.reasonMissing");
  }
  return block;
}

async function checkExtensionGate() {
  if (gateTimer) {
    clearTimeout(gateTimer);
    gateTimer = null;
  }
  let status = null;
  try {
    status = await api.getExtensionStatus();
  } catch {
    // Backend unreachable: the connection banner already says so; don't lock the app.
  }
  renderExtensionStatusLine(status);
  const blocked = renderExtensionGate(status) && !gateSkipped;
  gateTimer = setTimeout(() => void checkExtensionGate(), blocked ? GATE_POLL_BLOCKED_MS : GATE_POLL_IDLE_MS);
}

// ── Start with Windows + update check ──
const AUTOSTART_ASKED_KEY = "limedrop.autostartAsked";
const UPDATE_DISMISSED_KEY = "limedrop.updateDismissed";
const UPDATE_CHECK_INTERVAL_MS = 6 * 60 * 60 * 1000;
let latestUpdate = null;

function setAppFeedback(msg, variant) {
  const el = $("app-feedback");
  if (!el) return;
  el.textContent = msg || "";
  el.className = msg ? `form-feedback ${variant || ""}` : "form-feedback";
}

async function refreshAutostartToggle() {
  const input = $("setting-autostart");
  if (!input) return null;
  try {
    const enabled = await api.getAutostart();
    input.checked = Boolean(enabled);
    return Boolean(enabled);
  } catch {
    input.disabled = true;
    return null;
  }
}

async function applyAutostart(enabled) {
  const input = $("setting-autostart");
  try {
    const now = await api.setAutostart(enabled);
    if (input) input.checked = Boolean(now);
    setAppFeedback(now ? t("app.autostartOn") : t("app.autostartOff"), "ok");
  } catch {
    if (input) input.checked = !enabled;
    setAppFeedback(t("app.autostartFailed"), "error");
  }
}

/** Asks once, on first launch, after the extension gate is out of the way. */
async function maybeAskAutostart() {
  if (localStorage.getItem(AUTOSTART_ASKED_KEY)) return;
  const enabled = await refreshAutostartToggle();
  if (enabled === null) return; // not supported here (e.g. browser preview)
  if (enabled) {
    localStorage.setItem(AUTOSTART_ASKED_KEY, "1");
    return;
  }
  const gate = $("extension-gate");
  if (gate && !gate.classList.contains("hidden")) {
    setTimeout(() => void maybeAskAutostart(), 3000);
    return;
  }
  $("autostart-prompt")?.classList.remove("hidden");
}

function closeAutostartPrompt() {
  localStorage.setItem(AUTOSTART_ASKED_KEY, "1");
  $("autostart-prompt")?.classList.add("hidden");
}

function renderUpdateBanner(info) {
  const banner = $("update-banner");
  if (!banner) return;
  const show =
    info?.update_available &&
    info.latest_version &&
    localStorage.getItem(UPDATE_DISMISSED_KEY) !== info.latest_version;
  banner.classList.toggle("hidden", !show);
  if (show) {
    $("update-banner-text").textContent = t("update.available", {
      version: info.latest_version,
      current: info.current_version,
    });
  }
}

async function runUpdateCheck({ manual = false } = {}) {
  const btn = $("check-update-btn");
  if (manual) {
    if (btn) btn.disabled = true;
    setAppFeedback(t("update.checking"));
    localStorage.removeItem(UPDATE_DISMISSED_KEY);
  }
  try {
    latestUpdate = await api.checkForUpdate();
  } catch {
    latestUpdate = null;
  } finally {
    if (btn) btn.disabled = false;
  }
  renderUpdateBanner(latestUpdate);
  if (manual) {
    if (!latestUpdate?.latest_version) setAppFeedback(t("update.unknown"), "error");
    else if (latestUpdate.update_available) setAppFeedback(t("update.available", {
      version: latestUpdate.latest_version,
      current: latestUpdate.current_version,
    }), "ok");
    else setAppFeedback(t("update.upToDate"), "ok");
  }
}

function bindAppSettings() {
  void api
    .getAppVersion()
    .then((v) => {
      const el = $("app-version");
      if (el) el.textContent = v;
    })
    .catch(() => {});
  void refreshAutostartToggle();
  $("setting-autostart")?.addEventListener("change", (e) => void applyAutostart(e.target.checked));
  $("check-update-btn")?.addEventListener("click", () => void runUpdateCheck({ manual: true }));
  $("update-banner-download")?.addEventListener("click", () => {
    const url = latestUpdate?.download_url || latestUpdate?.release_url;
    if (url) void api.openExternalUrl(url).catch(() => {});
  });
  $("update-banner-dismiss")?.addEventListener("click", () => {
    if (latestUpdate?.latest_version) localStorage.setItem(UPDATE_DISMISSED_KEY, latestUpdate.latest_version);
    $("update-banner")?.classList.add("hidden");
  });
  $("autostart-prompt-yes")?.addEventListener("click", () => {
    closeAutostartPrompt();
    void applyAutostart(true);
  });
  $("autostart-prompt-no")?.addEventListener("click", closeAutostartPrompt);

  void maybeAskAutostart();
  void runUpdateCheck();
  setInterval(() => void runUpdateCheck(), UPDATE_CHECK_INTERVAL_MS);
}

async function initApp() {
  api = createApiClient();
  setLanguage(await detectLanguage(getTauriInvoke()));
  applyTranslations(document);
  applyTheme(getInitialTheme());

  $("theme-toggle")?.addEventListener("click", () => {
    const current = document.documentElement.getAttribute("data-theme") || "dark";
    applyTheme(current === "dark" ? "light" : "dark");
  });

  $("tab-downloads")?.addEventListener("click", () => switchTab("downloads"));
  $("tab-settings")?.addEventListener("click", () => switchTab("settings"));

  $("refresh-downloads-btn")?.addEventListener("click", async () => {
    showGlobalBanner("");
    try {
      const downloads = await api.listDownloads();
      state = applyDownloadsSnapshot(state, downloads);
      renderDownloads();
    } catch (err) {
      showGlobalBanner(friendlyError(err, "downloads.refreshFailed"));
    }
  });

  // A required field inside the collapsed "Advanced" section would block saving
  // without any visible hint; open the section so the browser can point at it.
  $("settings-form")?.addEventListener(
    "invalid",
    (e) => {
      const details = e.target?.closest?.("details");
      if (details && !details.open) details.open = true;
    },
    true,
  );

  $("settings-form")?.addEventListener("submit", async (e) => {
    e.preventDefault();
    setSettingsFeedback("");
    const saveBtn = $("save-settings-btn");
    if (saveBtn) saveBtn.disabled = true;

    try {
      const extIdsRaw = $("setting-extension-ids")?.value || "";
      const extIds = extIdsRaw
        .split(/[,\s]+/)
        .map((s) => s.trim())
        .filter(Boolean);
      const ffmpegVal = ($("setting-ffmpeg-path")?.value || "").trim();

      const payload = {
        download_dir: ($("setting-download-dir")?.value || "").trim(),
        max_concurrent_downloads: Number($("setting-max-concurrent")?.value || 3),
        parts_per_download: Number($("setting-parts")?.value || 8),
        max_retries_per_part: Number($("setting-max-retries")?.value || 4),
        server_port: Number($("setting-server-port")?.value || 17845),
        ffmpeg_path: ffmpegVal.length > 0 ? ffmpegVal : null,
        allowed_extension_ids: extIds,
      };

      const saved = await api.updateSettings(payload);
      state = applySettings(state, saved);
      renderSettingsForm();
      setSettingsFeedback(t("settings.saved"), "ok");
    } catch (err) {
      setSettingsFeedback(friendlyError(err, "settings.saveFailed"), "error");
    } finally {
      if (saveBtn) saveBtn.disabled = false;
    }
  });

  bindExtensionInstallButton("install-ext-chrome-btn", "extension-setup-feedback");
  bindExtensionInstallButton("install-ext-edge-btn", "extension-setup-feedback");
  bindExtensionInstallButton("gate-install-chrome-btn", "gate-setup-feedback");
  bindExtensionInstallButton("gate-install-edge-btn", "gate-setup-feedback");
  $("extension-gate-skip")?.addEventListener("click", () => {
    gateSkipped = true;
    $("extension-gate")?.classList.add("hidden");
  });

  bindAppSettings();

  $("register-native-host-btn")?.addEventListener("click", async () => {
    const btn = $("register-native-host-btn");
    if (btn) btn.disabled = true;
    setSettingsFeedback("");
    try {
      const msg = await api.registerNativeHost();
      setSettingsFeedback(msg ? `${t("settings.registerHostOk")} ${msg}` : t("settings.registerHostOk"), "ok");
    } catch (err) {
      setSettingsFeedback(err?.message || t("settings.registerHostFailed"), "error");
    } finally {
      if (btn) btn.disabled = false;
    }
  });

  try {
    const conn = await api.getConnectionInfo();
    updateConnectionHeader({ mode: "connecting", state: "connecting", port: conn.port });
    await refreshAllData();
    startLiveUpdates();
    void checkExtensionGate();
  } catch (err) {
    updateConnectionHeader({ mode: "disconnected", state: "offline" });
    showGlobalBanner(friendlyError(err, "conn.failed"));
  }
}

function bindWindowControls() {
  const getWin = () => globalThis.__TAURI__?.window?.getCurrentWindow?.() || null;

  $("win-min")?.addEventListener("click", () => {
    void getWin()?.minimize?.();
  });
  $("win-max")?.addEventListener("click", () => {
    void getWin()?.toggleMaximize?.();
  });
  $("win-close")?.addEventListener("click", () => {
    void getWin()?.close?.();
  });
  document.querySelector(".custom-titlebar")?.addEventListener("dblclick", (e) => {
    if (e.target.closest(".titlebar-controls")) return;
    void getWin()?.toggleMaximize?.();
  });
}

if (typeof document !== "undefined") {
  document.addEventListener("DOMContentLoaded", () => {
    bindWindowControls();
    void initApp();
  });
}
