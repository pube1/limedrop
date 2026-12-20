/**
 * Pure state reducer, paired-track grouping, and formatting helpers for Limedrop UI.
 * Zero DOM dependencies so it can be unit-tested directly under Node.js.
 */

export const LINK_EXPIRED_MESSAGE = "videoyu sayfada tekrar oynat";

export const ACTIVE_STATUSES = new Set(["queued", "probing", "downloading", "muxing"]);

const STATUS_PRIORITY = {
  muxing: 7,
  downloading: 6,
  probing: 5,
  queued: 4,
  expired: 3,
  failed: 2,
  paused: 1,
  completed: 0,
};

export function createInitialState() {
  return {
    downloads: [],
    downloadsById: {},
    settings: null,
    activeTab: "downloads",
    connection: {
      mode: "disconnected",
      state: "connecting",
      port: null,
      error: null,
    },
    lastError: null,
    muxingPairs: {},
  };
}

function normalizeDownloadRecord(raw, existing = null) {
  if (!raw || typeof raw !== "object") return existing;
  const merged = {
    ...(existing || {}),
    ...raw,
  };
  if (typeof merged.downloaded_bytes !== "number" || !Number.isFinite(merged.downloaded_bytes)) {
    merged.downloaded_bytes = Number(merged.downloaded_bytes) || 0;
  }
  if (merged.total_bytes != null) {
    const n = Number(merged.total_bytes);
    merged.total_bytes = Number.isFinite(n) && n >= 0 ? n : null;
  } else {
    merged.total_bytes = null;
  }
  if (typeof merged.speed_bps !== "number" || !Number.isFinite(merged.speed_bps)) {
    merged.speed_bps = Number(merged.speed_bps) || 0;
  }
  if (typeof merged.part_splits !== "number") {
    merged.part_splits = existing?.part_splits ?? 0;
  }
  if (merged.status === "expired" && !merged.error_message) {
    merged.error_message = LINK_EXPIRED_MESSAGE;
    merged.error_code = merged.error_code || "LINK_EXPIRED";
  }
  return merged;
}

function rebuildDownloadsArray(byId) {
  return Object.values(byId).sort((a, b) => {
    const diff = (b.created_at || 0) - (a.created_at || 0);
    if (diff !== 0) return diff;
    return String(a.id).localeCompare(String(b.id));
  });
}

function normalizePair(byId, downloadId, pairId, updater) {
  const nextById = { ...byId };
  let targetId = downloadId;

  if (!targetId && pairId) {
    const candidates = Object.values(nextById).filter((d) => d.pair_id === pairId);
    const primary =
      candidates.find((d) => d.pair_role === "video" || d.kind === "video") || candidates[0];
    targetId = primary?.id;
  }

  if (targetId && nextById[targetId]) {
    nextById[targetId] = updater(nextById[targetId]);
  }
  return { nextById, targetId };
}

/**
 * Normalizes different QueueEvent JSON envelopes emitted by Rust serde into `{ eventType, payload }`.
 */
export function normalizeQueueEvent(rawEvent) {
  if (!rawEvent || typeof rawEvent !== "object") {
    return { eventType: "", payload: {} };
  }

  // Adjacently/internally tagged: { type: "progress", ... } or { event: "progress", data: {...} }
  if (typeof rawEvent.type === "string" || typeof rawEvent.event === "string") {
    const rawType = rawEvent.type || rawEvent.event;
    const eventType = toSnakeCase(rawType);
    const nested =
      rawEvent.data && typeof rawEvent.data === "object" && !Array.isArray(rawEvent.data)
        ? rawEvent.data
        : rawEvent.payload && typeof rawEvent.payload === "object"
          ? rawEvent.payload
          : null;
    const payload = nested ? { ...rawEvent, ...nested } : { ...rawEvent };
    return { eventType, payload };
  }

  // Externally tagged serde enum: { Progress: { ... } }
  const keys = Object.keys(rawEvent);
  if (keys.length === 1 && rawEvent[keys[0]] && typeof rawEvent[keys[0]] === "object") {
    return {
      eventType: toSnakeCase(keys[0]),
      payload: { ...rawEvent[keys[0]] },
    };
  }

  return { eventType: "", payload: { ...rawEvent } };
}

function toSnakeCase(str) {
  return String(str)
    .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
    .replace(/[-\s]+/g, "_")
    .toLowerCase();
}

export function applyDownloadsSnapshot(state, downloads = []) {
  const nextById = {};
  for (const item of Array.isArray(downloads) ? downloads : []) {
    if (!item || !item.id) continue;
    const existing = state.downloadsById?.[item.id] || null;
    nextById[item.id] = normalizeDownloadRecord(item, existing);
  }
  return {
    ...state,
    downloadsById: nextById,
    downloads: rebuildDownloadsArray(nextById),
  };
}

export function applySettings(state, settings) {
  return {
    ...state,
    settings: settings ? { ...settings } : null,
  };
}

export function reduceQueueEvent(state, rawEvent) {
  const { eventType, payload } = normalizeQueueEvent(rawEvent);
  if (!eventType) return state;

  if (eventType === "snapshot" || eventType === "downloads_snapshot") {
    const list = payload.downloads || payload.items || [];
    return applyDownloadsSnapshot(state, list);
  }

  const downloadObj = payload.download && typeof payload.download === "object" ? payload.download : null;
  const id = payload.download_id || payload.id || downloadObj?.id || null;
  const pairId = payload.pair_id || downloadObj?.pair_id || null;

  switch (eventType) {
    case "download_created":
    case "download_queued":
    case "download_reattached":
    case "download_updated":
    case "download_paused":
    case "status_changed":
    case "queued":
    case "probing":
    case "downloading":
    case "paused":
    case "resumed": {
      const incoming = downloadObj || (id ? payload : null);
      if (!incoming || !id) return state;
      const existing = state.downloadsById[id] || null;
      const isPauseEvent = eventType === "paused" || eventType === "download_paused";
      const statusOverride =
        !downloadObj && !payload.status && ["queued", "probing", "downloading", "paused"].includes(eventType)
          ? eventType
          : !downloadObj && !payload.status && eventType === "download_paused"
            ? "paused"
            : eventType === "resumed" && !incoming.status
              ? "queued"
              : undefined;
      const nextItem = normalizeDownloadRecord(
        {
          ...incoming,
          id,
          ...(statusOverride ? { status: statusOverride } : {}),
          ...(isPauseEvent ? { speed_bps: 0 } : {}),
        },
        existing,
      );
      const nextById = { ...state.downloadsById, [id]: nextItem };
      return {
        ...state,
        downloadsById: nextById,
        downloads: rebuildDownloadsArray(nextById),
      };
    }

    case "progress":
    case "download_progress": {
      if (!id) return state;
      const existing = state.downloadsById[id];
      if (!existing && !downloadObj) return state;
      const nextItem = normalizeDownloadRecord(
        {
          ...(existing || {}),
          ...(downloadObj || {}),
          id,
          status:
            payload.status ||
            (existing?.status && existing.status !== "queued" && existing.status !== "probing"
              ? existing.status
              : "downloading"),
          downloaded_bytes:
            payload.downloaded_bytes ?? existing?.downloaded_bytes ?? 0,
          total_bytes:
            payload.total_bytes !== undefined
              ? payload.total_bytes
              : existing?.total_bytes ?? null,
          speed_bps: payload.speed_bps ?? existing?.speed_bps ?? 0,
          ...(payload.active_parts !== undefined ? { active_parts: payload.active_parts } : {}),
          ...(payload.parts !== undefined ? { parts: payload.parts } : {}),
          updated_at: payload.updated_at ?? Date.now(),
        },
        existing,
      );
      const nextById = { ...state.downloadsById, [id]: nextItem };
      return {
        ...state,
        downloadsById: nextById,
        downloads: rebuildDownloadsArray(nextById),
      };
    }

    case "part_split":
    case "work_steal":
    case "part_stolen": {
      if (!id || !state.downloadsById[id]) return state;
      const existing = state.downloadsById[id];
      const nextItem = {
        ...existing,
        part_splits: (existing.part_splits || 0) + 1,
        active_parts:
          payload.active_parts ??
          payload.total_parts ??
          (existing.active_parts ? existing.active_parts + 1 : undefined),
        last_split: {
          victim_part: payload.victim_part ?? payload.from_part ?? null,
          new_part: payload.new_part ?? payload.to_part ?? null,
          split_offset: payload.split_offset ?? payload.mid ?? null,
        },
      };
      const nextById = { ...state.downloadsById, [id]: nextItem };
      return {
        ...state,
        downloadsById: nextById,
        downloads: rebuildDownloadsArray(nextById),
      };
    }

    case "download_completed":
    case "completed": {
      if (!id) return state;
      const existing = state.downloadsById[id];
      if (!existing && !downloadObj) return state;
      const nextTotal =
        payload.total_bytes ?? downloadObj?.total_bytes ?? existing?.total_bytes ?? null;
      const nextDownloaded =
        payload.downloaded_bytes ??
        downloadObj?.downloaded_bytes ??
        nextTotal ??
        existing?.downloaded_bytes ??
        0;
      const nextItem = normalizeDownloadRecord(
        {
          ...(existing || {}),
          ...(downloadObj || {}),
          id,
          status: "completed",
          total_bytes: nextTotal,
          downloaded_bytes: nextDownloaded,
          speed_bps: 0,
          file_path: payload.file_path ?? downloadObj?.file_path ?? existing?.file_path ?? null,
          error_code: null,
          error_message: null,
        },
        existing,
      );
      const nextById = { ...state.downloadsById, [id]: nextItem };
      return {
        ...state,
        downloadsById: nextById,
        downloads: rebuildDownloadsArray(nextById),
      };
    }

    case "mux_started": {
      const { nextById } = normalizePair(state.downloadsById, id, pairId, (item) => ({
        ...item,
        ...(downloadObj || {}),
        status: "muxing",
        speed_bps: 0,
      }));
      const nextMuxingPairs = pairId
        ? { ...state.muxingPairs, [pairId]: true }
        : state.muxingPairs;
      return {
        ...state,
        downloadsById: nextById,
        downloads: rebuildDownloadsArray(nextById),
        muxingPairs: nextMuxingPairs,
      };
    }

    case "mux_completed": {
      const outputPath =
        payload.file_path ??
        payload.output_path ??
        payload.merged_path ??
        downloadObj?.file_path ??
        null;
      const mergedSize =
        payload.total_bytes ??
        payload.file_size ??
        payload.merged_size ??
        downloadObj?.total_bytes ??
        downloadObj?.downloaded_bytes ??
        null;

      const { nextById } = normalizePair(state.downloadsById, id, pairId, (item) => {
        const finalSize = mergedSize ?? item.total_bytes ?? item.downloaded_bytes ?? 0;
        return {
          ...item,
          ...(downloadObj || {}),
          status: "completed",
          muxed: true,
          file_path: outputPath ?? item.file_path,
          total_bytes: finalSize,
          downloaded_bytes: finalSize,
          speed_bps: 0,
          error_code: null,
          error_message: null,
        };
      });

      const nextMuxingPairs = { ...state.muxingPairs };
      if (pairId) {
        delete nextMuxingPairs[pairId];
      }

      return {
        ...state,
        downloadsById: nextById,
        downloads: rebuildDownloadsArray(nextById),
        muxingPairs: nextMuxingPairs,
      };
    }

    case "mux_failed": {
      const { nextById } = normalizePair(state.downloadsById, id, pairId, (item) => ({
        ...item,
        ...(downloadObj || {}),
        status: "failed",
        speed_bps: 0,
        error_code: payload.error_code ?? downloadObj?.error_code ?? "MUX_FAILED",
        error_message:
          payload.error_message ??
          payload.message ??
          downloadObj?.error_message ??
          "FFmpeg muxing failed",
      }));
      const nextMuxingPairs = { ...state.muxingPairs };
      if (pairId) {
        delete nextMuxingPairs[pairId];
      }
      return {
        ...state,
        downloadsById: nextById,
        downloads: rebuildDownloadsArray(nextById),
        muxingPairs: nextMuxingPairs,
      };
    }

    case "download_expired":
    case "link_expired":
    case "expired": {
      if (!id) return state;
      const existing = state.downloadsById[id];
      if (!existing && !downloadObj) return state;
      const merged = normalizeDownloadRecord(
        {
          ...(existing || {}),
          ...(downloadObj || {}),
          id,
        },
        existing,
      );
      const msg =
        payload.error_message ||
        payload.message ||
        downloadObj?.error_message ||
        merged.error_message ||
        LINK_EXPIRED_MESSAGE;
      const nextById = {
        ...state.downloadsById,
        [id]: {
          ...merged,
          status: "expired",
          speed_bps: 0,
          error_code: payload.error_code || downloadObj?.error_code || merged.error_code || "LINK_EXPIRED",
          error_message: String(msg).includes(LINK_EXPIRED_MESSAGE)
            ? msg
            : LINK_EXPIRED_MESSAGE,
        },
      };
      return {
        ...state,
        downloadsById: nextById,
        downloads: rebuildDownloadsArray(nextById),
      };
    }

    case "download_failed":
    case "failed": {
      if (!id) return state;
      const existing = state.downloadsById[id];
      if (!existing && !downloadObj) return state;
      const merged = normalizeDownloadRecord(
        {
          ...(existing || {}),
          ...(downloadObj || {}),
          id,
        },
        existing,
      );
      const code =
        payload.error_code || payload.code || downloadObj?.error_code || merged.error_code || "DOWNLOAD_FAILED";
      const msg =
        payload.error_message || payload.message || downloadObj?.error_message || merged.error_message || "Download failed";
      const isExpired =
        code === "LINK_EXPIRED" || String(msg).includes(LINK_EXPIRED_MESSAGE);
      const nextById = {
        ...state.downloadsById,
        [id]: {
          ...merged,
          status: isExpired ? "expired" : "failed",
          speed_bps: 0,
          error_code: isExpired ? "LINK_EXPIRED" : code,
          error_message: isExpired ? LINK_EXPIRED_MESSAGE : msg,
        },
      };
      return {
        ...state,
        downloadsById: nextById,
        downloads: rebuildDownloadsArray(nextById),
      };
    }

    case "download_deleted":
    case "deleted": {
      if (!id || !state.downloadsById[id]) return state;
      const nextById = { ...state.downloadsById };
      delete nextById[id];
      return {
        ...state,
        downloadsById: nextById,
        downloads: rebuildDownloadsArray(nextById),
      };
    }

    case "settings_updated": {
      return applySettings(state, payload.settings ?? state.settings);
    }

    default:
      return state;
  }
}

function computeProgressPct(downloadedBytes, totalBytes, status) {
  if (status === "completed" || status === "muxing") return 100;
  if (!totalBytes || totalBytes <= 0) return null;
  const pct = (downloadedBytes / totalBytes) * 100;
  return Math.max(0, Math.min(100, pct));
}

function pickPairStatus(tracks) {
  let best = tracks[0]?.status || "queued";
  let bestScore = STATUS_PRIORITY[best] ?? -1;
  for (const t of tracks) {
    const score = STATUS_PRIORITY[t.status] ?? -1;
    if (score > bestScore) {
      bestScore = score;
      best = t.status;
    }
  }
  return best;
}

/**
 * Groups paired video + audio rows sharing `pair_id` into unified display entries,
 * showing merged `.mp4` state once muxed while preserving individual track IDs for actions.
 */
export function groupDisplayItems(downloads = []) {
  const list = Array.isArray(downloads) ? downloads : [];
  const pairsById = new Map();
  const order = [];

  for (const item of list) {
    if (!item) continue;
    if (item.pair_id) {
      if (!pairsById.has(item.pair_id)) {
        const group = [];
        pairsById.set(item.pair_id, group);
        order.push({ kind: "pair", pairId: item.pair_id, group });
      }
      pairsById.get(item.pair_id).push(item);
    } else {
      order.push({ kind: "single", item });
    }
  }

  const result = [];

  for (const entry of order) {
    if (entry.kind === "single") {
      const item = entry.item;
      const downloadedBytes = item.downloaded_bytes || 0;
      const totalBytes = item.total_bytes ?? null;
      const speedBps = ACTIVE_STATUSES.has(item.status) && item.status !== "muxing" ? item.speed_bps || 0 : 0;
      result.push({
        type: "single",
        id: item.id,
        pairId: null,
        tracks: [item],
        primary: item,
        secondary: null,
        title: item.title || "Download",
        kind: item.kind || "video",
        quality: item.quality || null,
        status: item.status || "queued",
        isMuxed: false,
        downloadedBytes,
        totalBytes,
        progressPct: computeProgressPct(downloadedBytes, totalBytes, item.status),
        speedBps,
        filePath: item.file_path || null,
        errorCode: item.error_code || null,
        errorMessage:
          item.status === "expired"
            ? item.error_message || LINK_EXPIRED_MESSAGE
            : item.error_message || null,
        partSplits: item.part_splits || 0,
        createdAt: item.created_at || 0,
      });
      continue;
    }

    const tracks = entry.group;
    const primary =
      tracks.find((t) => t.pair_role === "video" || t.kind === "video") || tracks[0];
    const secondary = tracks.find((t) => t.id !== primary.id) || null;

    const bothCompleted =
      Boolean(secondary) && primary.status === "completed" && secondary.status === "completed";
    const isMuxed = Boolean(primary.muxed) || bothCompleted;
    const status = primary.status === "muxing" ? "muxing" : pickPairStatus(tracks);

    let downloadedBytes;
    let totalBytes;
    if (isMuxed) {
      totalBytes = primary.total_bytes ?? primary.downloaded_bytes ?? null;
      downloadedBytes = primary.downloaded_bytes ?? totalBytes ?? 0;
    } else {
      downloadedBytes = tracks.reduce((sum, t) => sum + (t.downloaded_bytes || 0), 0);
      const hasAllTotals = tracks.every((t) => typeof t.total_bytes === "number" && t.total_bytes > 0);
      const partialSum = tracks.reduce((sum, t) => sum + (t.total_bytes || 0), 0);
      totalBytes = hasAllTotals ? partialSum : partialSum > 0 ? partialSum : null;
    }

    const speedBps =
      status === "downloading"
        ? tracks.reduce(
            (sum, t) => sum + (t.status === "downloading" ? t.speed_bps || 0 : 0),
            0,
          )
        : 0;

    const expiredTrack = tracks.find((t) => t.status === "expired");
    const failedTrack = tracks.find((t) => t.status === "failed");
    const errorTrack = expiredTrack || failedTrack || null;

    result.push({
      type: "pair",
      id: primary.id,
      pairId: entry.pairId,
      tracks,
      primary,
      secondary,
      title: primary.title || secondary?.title || "Paired Download",
      kind: isMuxed ? "muxed" : "pair",
      quality: primary.quality || secondary?.quality || null,
      status,
      isMuxed,
      downloadedBytes,
      totalBytes,
      progressPct: computeProgressPct(downloadedBytes, totalBytes, status),
      speedBps,
      filePath: primary.file_path || secondary?.file_path || null,
      errorCode: errorTrack?.error_code || null,
      errorMessage: expiredTrack
        ? expiredTrack.error_message || LINK_EXPIRED_MESSAGE
        : errorTrack?.error_message || null,
      partSplits: tracks.reduce((sum, t) => sum + (t.part_splits || 0), 0),
      createdAt: Math.max(...tracks.map((t) => t.created_at || 0)),
    });
  }

  return result;
}

export function formatBytes(bytes) {
  if (bytes === null || bytes === undefined || !Number.isFinite(Number(bytes)) || Number(bytes) < 0) {
    return "Unknown";
  }
  const valueNum = Number(bytes);
  if (valueNum === 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = valueNum;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx += 1;
  }
  const formatted = idx === 0 ? String(Math.round(value)) : value >= 100 ? value.toFixed(0) : value.toFixed(1);
  return `${formatted} ${units[idx]}`;
}

export function formatSpeed(bps) {
  if (bps === null || bps === undefined || !Number.isFinite(Number(bps)) || Number(bps) <= 0) {
    return "—";
  }
  return `${formatBytes(Number(bps))}/s`;
}

export function formatEta(remainingBytes, speedBps) {
  if (
    remainingBytes === null ||
    remainingBytes === undefined ||
    !Number.isFinite(Number(remainingBytes)) ||
    Number(remainingBytes) <= 0 ||
    !Number.isFinite(Number(speedBps)) ||
    Number(speedBps) <= 0
  ) {
    return "—";
  }
  const totalSec = Math.ceil(Number(remainingBytes) / Number(speedBps));
  if (totalSec < 60) return `${totalSec}s`;
  const mins = Math.floor(totalSec / 60);
  const secs = totalSec % 60;
  if (mins < 60) return `${mins}m ${String(secs).padStart(2, "0")}s`;
  const hours = Math.floor(mins / 60);
  const remMins = mins % 60;
  return `${hours}h ${String(remMins).padStart(2, "0")}m`;
}

/**
 * Decides whether the app must be locked until the browser extension is installed.
 * A status that could not be loaded never locks the app (the backend may be down,
 * which has its own banner); only a definite "not installed" answer does.
 */
export function extensionGateState(status) {
  if (!status || typeof status !== "object") {
    return { block: false, reason: null };
  }
  if (status.installed === true) {
    return { block: false, reason: null };
  }
  return { block: true, reason: status.ever_seen ? "stale" : "missing" };
}
