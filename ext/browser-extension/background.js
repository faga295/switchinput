import { createBackgroundController } from "./background-core.js";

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
  const controller = createBackgroundController(wrappedApi);
  controller.start();
}
