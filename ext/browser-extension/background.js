import { createBackgroundController } from "./background-core.js";
import { chromiumFaviconUrl } from "./popup-core.js";

const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
const MAX_ICON_BYTES = 32 * 1024;
const FAVICON_SIZE = 32;

function hasFaviconPermission(api) {
  const manifest =
    typeof api?.runtime?.getManifest === "function" ? api.runtime.getManifest() : null;
  return Array.isArray(manifest?.permissions) && manifest.permissions.includes("favicon");
}

function isLocalDataImageUri(uri) {
  return (
    typeof uri === "string" &&
    /^data:image\/[a-z0-9.+-]+[,;]/i.test(uri) &&
    !/["'()\\\r\n]/.test(uri)
  );
}

function isPngBytes(bytes) {
  if (!bytes || bytes.length < PNG_SIGNATURE.length) {
    return false;
  }
  for (let index = 0; index < PNG_SIGNATURE.length; index += 1) {
    if (bytes[index] !== PNG_SIGNATURE[index]) {
      return false;
    }
  }
  return true;
}

function bytesToBase64(bytes) {
  if (!bytes || bytes.length === 0) {
    return "";
  }
  const chunkSize = 0x8000;
  let binary = "";
  for (let offset = 0; offset < bytes.length; offset += chunkSize) {
    const slice = bytes.subarray(offset, offset + chunkSize);
    binary += String.fromCharCode(...slice);
  }
  return btoa(binary);
}

function resolveLocalFaviconSource(api, host, tabUrl, favIconUrl) {
  if (isLocalDataImageUri(favIconUrl)) {
    return favIconUrl;
  }
  if (hasFaviconPermission(api) && typeof api?.runtime?.getURL === "function") {
    return chromiumFaviconUrl(api.runtime.getURL, host, tabUrl);
  }
  return null;
}

async function extractTabFaviconPngBase64(api, host, tabUrl, favIconUrl) {
  const src = resolveLocalFaviconSource(api, host, tabUrl, favIconUrl);
  if (!src || typeof fetch !== "function") {
    return null;
  }
  let bitmap = null;
  try {
    const response = await fetch(src);
    if (!response?.ok) {
      return null;
    }
    const blob = await response.blob();
    const rawBytes = new Uint8Array(await blob.arrayBuffer());
    if (
      rawBytes.length >= PNG_SIGNATURE.length &&
      rawBytes.length <= MAX_ICON_BYTES &&
      isPngBytes(rawBytes)
    ) {
      return bytesToBase64(rawBytes);
    }
    if (typeof createImageBitmap !== "function" || typeof OffscreenCanvas !== "function") {
      return null;
    }
    bitmap = await createImageBitmap(blob);
    const canvas = new OffscreenCanvas(FAVICON_SIZE, FAVICON_SIZE);
    const ctx = canvas.getContext("2d");
    if (!ctx) {
      return null;
    }
    ctx.clearRect(0, 0, FAVICON_SIZE, FAVICON_SIZE);
    ctx.drawImage(bitmap, 0, 0, FAVICON_SIZE, FAVICON_SIZE);
    const pngBlob = await canvas.convertToBlob({ type: "image/png" });
    const pngBytes = new Uint8Array(await pngBlob.arrayBuffer());
    if (pngBytes.length === 0 || pngBytes.length > MAX_ICON_BYTES) {
      return null;
    }
    return bytesToBase64(pngBytes);
  } catch {
    return null;
  } finally {
    if (bitmap && typeof bitmap.close === "function") {
      bitmap.close();
    }
  }
}

function callApiAsync(rawApi, target, methodName, ...args) {
  const fn = target && target[methodName];
  if (typeof fn !== "function") {
    return Promise.reject(new Error(`Missing WebExtension API: ${methodName}`));
  }
  const callArgs = [...args];
  while (callArgs.length > 0 && callArgs[callArgs.length - 1] === undefined) {
    callArgs.pop();
  }
  return new Promise((resolve, reject) => {
    try {
      const maybePromise = fn.call(target, ...callArgs);
      if (maybePromise && typeof maybePromise.then === "function") {
        maybePromise.then(resolve, reject);
        return;
      }
      if (rawApi?.runtime?.lastError) {
        reject(new Error(rawApi.runtime.lastError.message));
        return;
      }
      resolve(maybePromise);
    } catch (firstError) {
      try {
        fn.call(target, ...callArgs, (result) => {
          const lastError = rawApi?.runtime?.lastError;
          if (lastError) {
            reject(new Error(lastError.message));
          } else {
            resolve(result);
          }
        });
      } catch {
        reject(firstError);
      }
    }
  });
}

function wrapWebExtensionApi(rawApi) {
  if (!rawApi) {
    return null;
  }
  return {
    runtime: {
      get lastError() {
        return rawApi.runtime?.lastError;
      },
      getManifest: () =>
        typeof rawApi.runtime?.getManifest === "function" ? rawApi.runtime.getManifest() : null,
      getURL: (path) =>
        typeof rawApi.runtime?.getURL === "function" ? rawApi.runtime.getURL(path) : null,
      connectNative: (hostName) => rawApi.runtime.connectNative(hostName),
      onMessage: rawApi.runtime?.onMessage,
    },
    storage: {
      local: {
        get: (keys) => callApiAsync(rawApi, rawApi.storage?.local, "get", keys),
        set: (items) => callApiAsync(rawApi, rawApi.storage?.local, "set", items),
      },
    },
    tabs: {
      get: (tabId) => callApiAsync(rawApi, rawApi.tabs, "get", tabId),
      query: (queryInfo) => callApiAsync(rawApi, rawApi.tabs, "query", queryInfo),
      sendMessage: (tabId, message, options) =>
        callApiAsync(rawApi, rawApi.tabs, "sendMessage", tabId, message, options),
      onActivated: rawApi.tabs?.onActivated,
      onUpdated: rawApi.tabs?.onUpdated,
      onRemoved: rawApi.tabs?.onRemoved,
    },
    windows: {
      WINDOW_ID_NONE: rawApi.windows?.WINDOW_ID_NONE ?? -1,
      get: (windowId, getInfo) => callApiAsync(rawApi, rawApi.windows, "get", windowId, getInfo),
      getAll: (getInfo) => callApiAsync(rawApi, rawApi.windows, "getAll", getInfo),
      onFocusChanged: rawApi.windows?.onFocusChanged,
      onCreated: rawApi.windows?.onCreated,
      onRemoved: rawApi.windows?.onRemoved,
    },
  };
}

const rawApi = globalThis.browser ?? globalThis.chrome;
const wrappedApi = wrapWebExtensionApi(rawApi);
if (wrappedApi) {
  const controller = createBackgroundController(wrappedApi, {
    extractFaviconBase64: (host, tabUrl, favIconUrl) =>
      extractTabFaviconPngBase64(wrappedApi, host, tabUrl, favIconUrl),
  });
  controller.start();
}
