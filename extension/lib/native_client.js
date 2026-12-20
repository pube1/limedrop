/**
 * Automatic Chrome Native Messaging pairing client and token/port cache.
 */

export const TOOL53_DEFAULT_EXTENSION_ID = "mojnecnfeaohphnjpmliegnkgcjggjeg";
export const NATIVE_HOST_NAME = "com.tool53.host";
export const AUTH_STORAGE_KEY = "authConfig";

let inFlightPairPromise = null;

function isValidAuthConfig(cfg) {
  return Boolean(
    cfg &&
      typeof cfg.token === "string" &&
      cfg.token.length > 0 &&
      typeof cfg.baseUrl === "string" &&
      cfg.baseUrl.startsWith("http://") &&
      Number.isFinite(Number(cfg.port)) &&
      Number(cfg.port) > 0,
  );
}

function normalizePairResponse(resp) {
  if (!resp || resp.ok === false) {
    const msg = resp?.error || "Native host pairing rejected";
    throw new Error(msg);
  }
  const token = resp.token;
  if (!token || typeof token !== "string") {
    throw new Error("Native host response missing auth token");
  }

  let baseUrl = resp.base_url || resp.baseUrl || "";
  let port = Number(resp.port || 0);

  if (!port && baseUrl) {
    try {
      port = Number(new URL(baseUrl).port || 0);
    } catch {
      port = 0;
    }
  }
  if (!baseUrl && port > 0) {
    baseUrl = `http://127.0.0.1:${port}`;
  }
  baseUrl = String(baseUrl).replace(/\/+$/, "");

  const normalized = { token, port, baseUrl };
  if (!isValidAuthConfig(normalized)) {
    throw new Error("Native host response returned incomplete authConfig");
  }
  return normalized;
}

function callSendNativeMessage(runtime, hostName, message) {
  if (!runtime || typeof runtime.sendNativeMessage !== "function") {
    return Promise.reject(new Error("chrome.runtime.sendNativeMessage unavailable"));
  }
  // Support both MV3 Promise-returning APIs and callback-based mocks
  if (runtime.sendNativeMessage.length >= 3) {
    return new Promise((resolve, reject) => {
      runtime.sendNativeMessage(hostName, message, (response) => {
        const lastErr = runtime.lastError;
        if (lastErr) {
          reject(new Error(lastErr.message || String(lastErr)));
          return;
        }
        resolve(response);
      });
    });
  }
  return Promise.resolve(runtime.sendNativeMessage(hostName, message));
}

export async function getStoredAuthConfig(storageLocal = globalThis.chrome?.storage?.local) {
  if (!storageLocal || typeof storageLocal.get !== "function") return null;
  const data = await storageLocal.get(AUTH_STORAGE_KEY);
  const cfg = data?.[AUTH_STORAGE_KEY];
  return isValidAuthConfig(cfg) ? cfg : null;
}

export async function saveAuthConfig(config, storageLocal = globalThis.chrome?.storage?.local) {
  if (!storageLocal || typeof storageLocal.set !== "function") return;
  await storageLocal.set({ [AUTH_STORAGE_KEY]: config });
}

export async function clearAuthConfig(storageLocal = globalThis.chrome?.storage?.local) {
  if (!storageLocal || typeof storageLocal.remove !== "function") return;
  await storageLocal.remove(AUTH_STORAGE_KEY);
}

export async function ensurePaired(options = {}) {
  const runtime = options.runtime ?? globalThis.chrome?.runtime;
  const storageLocal = options.storageLocal ?? globalThis.chrome?.storage?.local;
  const forceRefresh = Boolean(options.forceRefresh);

  if (!forceRefresh) {
    const cached = await getStoredAuthConfig(storageLocal);
    if (cached) return cached;
  }

  if (inFlightPairPromise && !options.disableDedupe) {
    return inFlightPairPromise;
  }

  const task = (async () => {
    const response = await callSendNativeMessage(runtime, NATIVE_HOST_NAME, { type: "pair" });
    const config = normalizePairResponse(response);
    await saveAuthConfig(config, storageLocal);
    return config;
  })();

  if (!options.disableDedupe) {
    inFlightPairPromise = task;
  }

  try {
    return await task;
  } finally {
    if (!options.disableDedupe && inFlightPairPromise === task) {
      inFlightPairPromise = null;
    }
  }
}
