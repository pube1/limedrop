/**
 * HTTP, WebSocket, SSE, and Tauri IPC client for the Limedrop desktop UI.
 */

export const LINK_EXPIRED_MESSAGE = "videoyu sayfada tekrar oynat";

function normalizeBaseUrl(rawUrl, port) {
  let base = typeof rawUrl === "string" ? rawUrl.trim() : "";
  if (!base && Number.isFinite(Number(port)) && Number(port) > 0) {
    base = `http://127.0.0.1:${Number(port)}`;
  }
  return base.replace(/\/+$/, "");
}

function normalizeConnectionInfo(raw) {
  if (!raw || typeof raw !== "object") {
    throw new Error("Missing Limedrop connection info");
  }
  const token = typeof raw.token === "string" ? raw.token.trim() : "";
  let port = Number(raw.port || 0);
  const baseUrl = normalizeBaseUrl(raw.base_url ?? raw.baseUrl, port);
  if (!port && baseUrl) {
    try {
      port = Number(new URL(baseUrl).port || 0);
    } catch {
      port = 0;
    }
  }
  if (!token || !baseUrl) {
    throw new Error("Incomplete Limedrop connection info (missing base_url or token)");
  }
  return {
    baseUrl,
    base_url: baseUrl,
    port: port || null,
    token,
  };
}

export function getTestConfigOverride(override) {
  if (override) return override;
  if (globalThis.__TOOL53_TEST_CONFIG__) return globalThis.__TOOL53_TEST_CONFIG__;
  if (globalThis.window?.__TOOL53_TEST_CONFIG__) return globalThis.window.__TOOL53_TEST_CONFIG__;
  return null;
}

export function getTauriInvoke(customInvoke) {
  if (typeof customInvoke === "function") return customInvoke;
  const tauri = globalThis.__TAURI__ || globalThis.window?.__TAURI__;
  if (typeof tauri?.core?.invoke === "function") {
    return (cmd, args) => tauri.core.invoke(cmd, args);
  }
  if (typeof tauri?.invoke === "function") {
    return (cmd, args) => tauri.invoke(cmd, args);
  }
  return null;
}

export async function resolveConnectionInfo(options = {}) {
  if (options.connectionInfo) {
    return normalizeConnectionInfo(options.connectionInfo);
  }
  const testCfg = getTestConfigOverride(options.testConfig);
  if (testCfg) {
    return normalizeConnectionInfo(testCfg);
  }
  const invoke = getTauriInvoke(options.invoke);
  if (!invoke) {
    throw new Error("Tauri IPC invoke is unavailable and no test config override was provided");
  }
  const raw = await invoke("get_connection_info");
  return normalizeConnectionInfo(raw);
}

async function parseJsonSafe(resp) {
  try {
    return await resp.json();
  } catch {
    return null;
  }
}

function buildApiError(status, data, fallbackMessage) {
  const code = data?.error_code || data?.error || `HTTP_${status}`;
  const rawMsg = data?.message || data?.error_message || data?.error || fallbackMessage || `HTTP ${status}`;
  const isExpired =
    status === 403 ||
    status === 410 ||
    code === "LINK_EXPIRED" ||
    String(rawMsg).includes(LINK_EXPIRED_MESSAGE);

  const err = new Error(isExpired ? LINK_EXPIRED_MESSAGE : String(rawMsg));
  err.status = status;
  err.code = isExpired ? "LINK_EXPIRED" : code;
  err.data = data;
  return err;
}

/**
 * Incremental SSE frame parser for `event:` / `data:` blocks separated by blank lines.
 */
export function createSseParser(onFrame) {
  let buffer = "";
  let eventName = "";
  let dataLines = [];

  function dispatchCurrent() {
    if (!eventName && dataLines.length === 0) return;
    const rawData = dataLines.join("\n");
    const name = eventName || "message";
    eventName = "";
    dataLines = [];
    onFrame({ event: name, data: rawData });
  }

  return {
    push(chunkText) {
      if (!chunkText) return;
      buffer += chunkText.replace(/\r\n/g, "\n").replace(/\r/g, "\n");
      let newlineIdx = buffer.indexOf("\n");
      while (newlineIdx !== -1) {
        const line = buffer.slice(0, newlineIdx);
        buffer = buffer.slice(newlineIdx + 1);

        if (line === "") {
          dispatchCurrent();
        } else if (line.startsWith(":")) {
          // SSE comment / keepalive
        } else {
          const colonIdx = line.indexOf(":");
          const field = colonIdx === -1 ? line : line.slice(0, colonIdx);
          let value = colonIdx === -1 ? "" : line.slice(colonIdx + 1);
          if (value.startsWith(" ")) value = value.slice(1);

          if (field === "event") {
            eventName = value.trim();
          } else if (field === "data") {
            dataLines.push(value);
          }
        }

        newlineIdx = buffer.indexOf("\n");
      }
    },
    flush() {
      if (buffer.length > 0) {
        this.push("\n");
      }
      dispatchCurrent();
    },
  };
}

export function parseSseFrameToEvent(frame) {
  if (!frame || !frame.data) return null;
  let parsed = null;
  try {
    parsed = JSON.parse(frame.data);
  } catch {
    return null;
  }
  if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
    if (!parsed.type && !parsed.event && frame.event && frame.event !== "message") {
      return { type: frame.event, ...parsed };
    }
  }
  return parsed;
}

export function createApiClient(options = {}) {
  const fetchImpl = options.fetchImpl ?? globalThis.fetch;
  const WebSocketImpl = options.WebSocketImpl ?? globalThis.WebSocket;
  const setTimeoutImpl = options.setTimeoutImpl ?? globalThis.setTimeout;
  const clearTimeoutImpl = options.clearTimeoutImpl ?? globalThis.clearTimeout;
  const AbortControllerImpl = options.AbortControllerImpl ?? globalThis.AbortController;

  let cachedConn = null;

  async function getConnectionInfo(forceRefresh = false) {
    if (!cachedConn || forceRefresh) {
      cachedConn = await resolveConnectionInfo(options);
    }
    return cachedConn;
  }

  async function request(path, init = {}) {
    const conn = await getConnectionInfo();
    const headers = {
      "X-Auth-Token": conn.token,
      ...(init.headers || {}),
    };
    const resp = await fetchImpl(`${conn.baseUrl}${path}`, {
      ...init,
      headers,
    });
    const data = await parseJsonSafe(resp);
    if (!resp.ok) {
      throw buildApiError(resp.status, data, `Request failed: ${resp.status}`);
    }
    return data;
  }

  async function listDownloads() {
    const data = await request("/downloads", { method: "GET" });
    return Array.isArray(data) ? data : data?.downloads || [];
  }

  async function getDownload(id) {
    return request(`/downloads/${encodeURIComponent(id)}`, { method: "GET" });
  }

  async function pauseDownload(id) {
    const data = await request(`/downloads/${encodeURIComponent(id)}/pause`, {
      method: "POST",
    });
    return data?.download || data;
  }

  async function resumeDownload(id) {
    const data = await request(`/downloads/${encodeURIComponent(id)}/resume`, {
      method: "POST",
    });
    return data?.download || data;
  }

  async function deleteDownload(id, deleteFile = false) {
    const suffix = deleteFile ? "?delete_file=true" : "";
    return request(`/downloads/${encodeURIComponent(id)}${suffix}`, {
      method: "DELETE",
    });
  }

  async function getExtensionStatus() {
    return request("/extension/status", { method: "GET" });
  }

  async function getSettings() {
    const data = await request("/settings", { method: "GET" });
    return data?.settings || data;
  }

  async function updateSettings(settings) {
    const data = await request("/settings", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(settings),
    });
    return data?.settings || data;
  }

  async function openDownloadFolder(path) {
    const invoke = getTauriInvoke(options.invoke);
    if (!invoke) {
      throw new Error("openDownloadFolder requires Tauri IPC");
    }
    return invoke("open_download_folder", { path });
  }

  async function registerNativeHost() {
    const invoke = getTauriInvoke(options.invoke);
    if (!invoke) {
      throw new Error("registerNativeHost requires Tauri IPC");
    }
    return invoke("register_native_host");
  }

  async function invokeTauri(cmd, args) {
    const invoke = getTauriInvoke(options.invoke);
    if (!invoke) throw new Error(`${cmd} requires Tauri IPC`);
    return invoke(cmd, args);
  }

  const getAutostart = () => invokeTauri("get_autostart");
  const setAutostart = (enabled) => invokeTauri("set_autostart", { enabled: Boolean(enabled) });
  const checkForUpdate = () => invokeTauri("check_for_update");
  const getAppVersion = () => invokeTauri("get_app_version");
  const openExternalUrl = (url) => invokeTauri("open_external_url", { url });

  /** Unpacks the bundled extension to a stable folder and opens the browser's extensions page. */
  async function prepareExtensionInstall(browser) {
    const invoke = getTauriInvoke(options.invoke);
    if (!invoke) {
      throw new Error("prepareExtensionInstall requires Tauri IPC");
    }
    return invoke("prepare_extension_install", { browser });
  }

  /**
   * Connects to live QueueEvent updates: tries WebSocket (`GET /ws` with `tool53-auth.<token>`)
   * and falls back automatically to fetch-based SSE (`GET /events` with `X-Auth-Token`),
   * with exponential reconnect backoff.
   */
  function connectLiveEvents(handlers = {}, streamOptions = {}) {
    const onEvent = handlers.onEvent || (() => {});
    const onStatusChange = handlers.onStatusChange || (() => {});
    const onError = handlers.onError || (() => {});
    const baseBackoffMs = streamOptions.baseBackoffMs ?? 1000;
    const maxBackoffMs = streamOptions.maxBackoffMs ?? 15000;

    let closed = false;
    let mode = "connecting";
    let activeWs = null;
    let activeAbort = null;
    let reconnectTimer = null;
    let attempt = 0;

    function updateStatus(nextMode, state, extra = {}) {
      mode = nextMode;
      onStatusChange({ mode: nextMode, state, ...extra });
    }

    function scheduleReconnect() {
      if (closed || reconnectTimer) return;
      const delay = Math.min(baseBackoffMs * Math.pow(2, attempt), maxBackoffMs);
      attempt += 1;
      updateStatus("reconnecting", "reconnecting", { retryInMs: delay });
      reconnectTimer = setTimeoutImpl(() => {
        reconnectTimer = null;
        if (!closed) {
          void startConnection();
        }
      }, delay);
    }

    async function startSseFallback(conn) {
      if (closed) return;
      if (typeof fetchImpl !== "function") {
        onError(new Error("fetch is unavailable for SSE fallback"));
        scheduleReconnect();
        return;
      }

      const controller = AbortControllerImpl ? new AbortControllerImpl() : null;
      activeAbort = controller;

      try {
        updateStatus("sse", "connecting", { port: conn.port });
        const resp = await fetchImpl(`${conn.baseUrl}/events`, {
          method: "GET",
          headers: {
            "X-Auth-Token": conn.token,
            Accept: "text/event-stream",
          },
          signal: controller?.signal,
        });

        if (!resp.ok) {
          throw new Error(`SSE stream failed: HTTP ${resp.status}`);
        }
        if (!resp.body || typeof resp.body.getReader !== "function") {
          throw new Error("SSE response body is not readable");
        }

        attempt = 0;
        updateStatus("sse", "connected", { port: conn.port });

        const reader = resp.body.getReader();
        const decoder = new TextDecoder();
        const parser = createSseParser((frame) => {
          const evt = parseSseFrameToEvent(frame);
          if (evt) onEvent(evt);
        });

        while (!closed) {
          const { value, done } = await reader.read();
          if (done) break;
          const text = typeof value === "string" ? value : decoder.decode(value, { stream: true });
          parser.push(text);
        }
        parser.flush();

        if (!closed) {
          scheduleReconnect();
        }
      } catch (err) {
        if (closed || err?.name === "AbortError") return;
        onError(err);
        scheduleReconnect();
      } finally {
        if (activeAbort === controller) {
          activeAbort = null;
        }
      }
    }

    function tryWebSocket(conn) {
      return new Promise((resolve) => {
        if (closed || typeof WebSocketImpl !== "function") {
          resolve(false);
          return;
        }

        const wsUrl = `${conn.baseUrl.replace(/^http/i, "ws")}/ws`;
        let opened = false;
        let settled = false;
        let ws;

        try {
          ws = new WebSocketImpl(wsUrl, [`tool53-auth.${conn.token}`]);
        } catch (err) {
          onError(err);
          resolve(false);
          return;
        }

        activeWs = ws;
        updateStatus("ws", "connecting", { port: conn.port });

        const finish = (didOpen) => {
          if (settled) return;
          settled = true;
          resolve(didOpen);
        };

        ws.addEventListener("open", () => {
          if (closed) {
            try {
              ws.close();
            } catch {
              // ignore
            }
            finish(false);
            return;
          }
          opened = true;
          attempt = 0;
          updateStatus("ws", "connected", { port: conn.port });
          finish(true);
        });

        ws.addEventListener("message", (msgEvt) => {
          if (closed) return;
          try {
            const payload =
              typeof msgEvt.data === "string" ? JSON.parse(msgEvt.data) : msgEvt.data;
            if (payload) onEvent(payload);
          } catch (err) {
            onError(err);
          }
        });

        ws.addEventListener("error", () => {
          if (!opened && !closed) {
            finish(false);
          }
        });

        ws.addEventListener("close", () => {
          if (activeWs === ws) activeWs = null;
          if (closed) {
            finish(false);
            return;
          }
          if (!opened) {
            finish(false);
          } else {
            // Connection dropped after opening: try SSE fallback immediately, then reconnect
            void startSseFallback(conn);
          }
        });
      });
    }

    async function startConnection() {
      if (closed) return;
      let conn;
      try {
        conn = await getConnectionInfo();
      } catch (err) {
        onError(err);
        scheduleReconnect();
        return;
      }

      const wsOpened = await tryWebSocket(conn);
      if (!wsOpened && !closed) {
        await startSseFallback(conn);
      }
    }

    void startConnection();

    return {
      getMode() {
        return mode;
      },
      close() {
        closed = true;
        if (reconnectTimer) {
          clearTimeoutImpl(reconnectTimer);
          reconnectTimer = null;
        }
        if (activeWs) {
          try {
            activeWs.close();
          } catch {
            // ignore
          }
          activeWs = null;
        }
        if (activeAbort) {
          try {
            activeAbort.abort();
          } catch {
            // ignore
          }
          activeAbort = null;
        }
        updateStatus("disconnected", "closed");
      },
    };
  }

  return {
    getConnectionInfo,
    listDownloads,
    getDownload,
    pauseDownload,
    resumeDownload,
    deleteDownload,
    getSettings,
    updateSettings,
    openDownloadFolder,
    registerNativeHost,
    prepareExtensionInstall,
    getExtensionStatus,
    getAutostart,
    setAutostart,
    checkForUpdate,
    getAppVersion,
    openExternalUrl,
    connectLiveEvents,
  };
}
