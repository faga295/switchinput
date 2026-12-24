import { canonicalizeSiteHost, extractHostFromTab, extractHostFromUrl } from "./domain.js";

export const HOST_NAME_RELEASE = "com.switchinput.host";
export const HOST_NAME_DEV = "com.switchinput.host.dev";
export const INSTANCE_ID_STORAGE_KEY = "switchinput_instance_id";
export const HOST_NAME_STORAGE_KEY = "switchinput_host_name";
export const FRAME_VERSION = 1;
export const BLUR_DEBOUNCE_MS = 40;
export const WINDOW_NONE_COALESCE_MS = 15;
export const TAB_QUERY_TIMEOUT_MS = 50;
export const RPC_TIMEOUT_MS = 3000;
export const RECONNECT_BACKOFF_MS = [250, 500, 1000, 2000, 5000];
export const MAX_UPLOADED_ICON_CACHE = 16;
const HEALTHY_RESET_MS = 1000;
const MAX_STALE_DOC_IDS = 16;
const MISSING_NATIVE_HOST_PATTERN = /not found|no such native application/i;

export function resolveHostName(manifest, storageOverride) {
  if (storageOverride === HOST_NAME_RELEASE || storageOverride === HOST_NAME_DEV) {
    return storageOverride;
  }
  if (manifest?.browser_specific_settings?.gecko) {
    return HOST_NAME_RELEASE;
  }
  return !manifest?.update_url ? HOST_NAME_DEV : HOST_NAME_RELEASE;
}

export function resolveHostNameCandidates(manifest, storageOverride) {
  if (storageOverride === HOST_NAME_RELEASE || storageOverride === HOST_NAME_DEV) {
    return [storageOverride];
  }
  const primary = resolveHostName(manifest, undefined);
  const alternate = primary === HOST_NAME_DEV ? HOST_NAME_RELEASE : HOST_NAME_DEV;
  return [primary, alternate];
}

function generateInstanceId() {
  if (globalThis.crypto && typeof globalThis.crypto.randomUUID === "function") {
    return globalThis.crypto.randomUUID().replace(/-/g, "").slice(0, 16);
  }
  if (globalThis.crypto && typeof globalThis.crypto.getRandomValues === "function") {
    const bytes = new Uint8Array(8);
    globalThis.crypto.getRandomValues(bytes);
    return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  }
  return Math.random().toString(16).slice(2, 18).padEnd(16, "0");
}

function sameTuple(left, right) {
  if (!left || !right) {
    return false;
  }
  return (
    left.window_id === right.window_id &&
    left.tab_id === right.tab_id &&
    left.window_count === right.window_count &&
    left.window_focused === right.window_focused &&
    left.page_focused === right.page_focused &&
    left.host === right.host
  );
}

function normalizeWindowCount(value) {
  return Number.isInteger(value) && value >= 0 ? value : 0;
}

function getDisconnectErrorMessage(api, port) {
  const runtimeErr = api?.runtime?.lastError?.message;
  if (typeof runtimeErr === "string" && runtimeErr.length > 0) {
    return runtimeErr;
  }
  const portErr = port?.error?.message;
  if (typeof portErr === "string" && portErr.length > 0) {
    return portErr;
  }
  return "";
}

function getOrCreateTabState(tabStates, tabId) {
  let state = tabStates.get(tabId);
  if (!state) {
    state = {
      documentId: null,
      staleDocIds: [],
      pageFocused: null,
      host: null,
      lastUrl: undefined,
      focusEpoch: 0,
    };
    tabStates.set(tabId, state);
  }
  return state;
}

function markDocStale(tabState, docId) {
  if (!docId || tabState.staleDocIds.includes(docId)) {
    return;
  }
  tabState.staleDocIds.push(docId);
  if (tabState.staleDocIds.length > MAX_STALE_DOC_IDS) {
    tabState.staleDocIds.shift();
  }
}

function getActiveHost(tab) {
  return extractHostFromTab(tab);
}

function getTabRawUrl(tab) {
  return tab?.pendingUrl || tab?.url;
}

export function createBackgroundController(api, options = {}) {
  const now = options.now || (() => Date.now());
  const scheduleTimeout = options.setTimeout || ((fn, ms) => globalThis.setTimeout(fn, ms));
  const cancelTimeout = options.clearTimeout || ((id) => globalThis.clearTimeout(id));
  const logger = options.logger || console;
  const randomId = options.randomId || generateInstanceId;
  const blurDebounceMs = options.blurDebounceMs ?? BLUR_DEBOUNCE_MS;
  const windowNoneCoalesceMs = options.windowNoneCoalesceMs ?? WINDOW_NONE_COALESCE_MS;
  const tabQueryTimeoutMs = options.tabQueryTimeoutMs ?? TAB_QUERY_TIMEOUT_MS;
  const reconnectBackoffMs = options.reconnectBackoffMs || RECONNECT_BACKOFF_MS;
  const healthyResetMs = options.healthyResetMs ?? HEALTHY_RESET_MS;
  const windowIdNone = api?.windows?.WINDOW_ID_NONE ?? -1;
  const extractFaviconBase64 =
    typeof options.extractFaviconBase64 === "function" ? options.extractFaviconBase64 : null;

  let disposed = false;
  let started = false;
  let configLoaded = false;
  let configReadyPromise = null;
  let instanceId = null;
  let hostCandidates = [HOST_NAME_RELEASE, HOST_NAME_DEV];
  let hostCandidateIndex = 0;
  let hostName = HOST_NAME_RELEASE;
  let preferredHostSeen = false;
  let seq = 1;
  let rpcSeq = 1;

  let activePort = null;
  let permanentlyDisconnected = false;
  let loggedPermanentDisconnect = false;
  let backoffIndex = 0;
  let reconnectTimer = null;
  let healthyTimer = null;

  let normalWindowCount = 0;
  let focusedNormalWindowId = null;
  let focusChangeSeq = 0;
  let activationSeq = 0;
  let blurTimer = null;
  let blurTarget = null;
  let windowNoneTimer = null;
  const activeQueryTimers = new Set();
  const pendingRpcs = new Map();

  const activeTabByWindow = new Map();
  const tabStates = new Map();
  const uploadedIconByHost = new Map();
  const inFlightIconHosts = new Set();
  const cleanups = [];

  let lastState = null;
  let lastEmittedTuple = null;

  function addEventListener(eventTarget, handler) {
    if (!eventTarget || typeof eventTarget.addListener !== "function") {
      return;
    }
    eventTarget.addListener(handler);
    cleanups.push(() => {
      if (typeof eventTarget.removeListener === "function") {
        eventTarget.removeListener(handler);
      }
    });
  }

  function clearBlurTimer() {
    if (blurTimer !== null) {
      cancelTimeout(blurTimer);
      blurTimer = null;
    }
    blurTarget = null;
  }

  function clearWindowNoneTimer() {
    if (windowNoneTimer !== null) {
      cancelTimeout(windowNoneTimer);
      windowNoneTimer = null;
    }
  }

  function clearReconnectTimer() {
    if (reconnectTimer !== null) {
      cancelTimeout(reconnectTimer);
      reconnectTimer = null;
    }
  }

  function clearHealthyTimer() {
    if (healthyTimer !== null) {
      cancelTimeout(healthyTimer);
      healthyTimer = null;
    }
  }

  function settleAllPendingRpcs(errorMessage) {
    for (const [reqId, entry] of pendingRpcs.entries()) {
      cancelTimeout(entry.timer);
      pendingRpcs.delete(reqId);
      entry.resolve({ ok: false, error: errorMessage });
    }
  }

  function replayPendingRpcs(port) {
    for (const [reqId, entry] of Array.from(pendingRpcs.entries())) {
      try {
        port.postMessage({
          req_id: reqId,
          rpc: entry.rpc,
          params: entry.params,
        });
      } catch {
        pendingRpcs.delete(reqId);
        cancelTimeout(entry.timer);
        entry.resolve({ ok: false, error: "Disconnected from SwitchInput" });
      }
    }
  }

  function rememberUploadedIcon(host, favIconUrl) {
    const canonicalHost = canonicalizeSiteHost(host);
    if (!canonicalHost || !favIconUrl) {
      return;
    }
    uploadedIconByHost.delete(canonicalHost);
    uploadedIconByHost.set(canonicalHost, favIconUrl);
    while (uploadedIconByHost.size > MAX_UPLOADED_ICON_CACHE) {
      const oldestKey = uploadedIconByHost.keys().next().value;
      if (oldestKey === undefined) {
        break;
      }
      uploadedIconByHost.delete(oldestKey);
    }
  }

  function reconcileUploadedIconCacheAfterRpc(rpc, params, data) {
    if (rpc === "set_site_rule" && !params?.input_id) {
      const canonicalHost = canonicalizeSiteHost(params?.host);
      if (canonicalHost) {
        uploadedIconByHost.delete(canonicalHost);
      }
      return;
    }
    if (rpc === "get_sites_snapshot" && Array.isArray(data?.site_rows)) {
      for (const row of data.site_rows) {
        if (!row?.icon_uri) {
          const rawHost =
            (typeof row?.name === "string" && row.name.trim()) ||
            (typeof row?.id === "string" && row.id.startsWith("site:")
              ? row.id.slice("site:".length)
              : null) ||
            (typeof row?.host === "string" ? row.host : null);
          const canonicalHost = canonicalizeSiteHost(rawHost);
          if (canonicalHost) {
            uploadedIconByHost.delete(canonicalHost);
          }
        }
      }
    }
  }

  function handlePortMessage(message) {
    if (activePort && hostCandidateIndex === 0) {
      preferredHostSeen = true;
    }
    if (!message || typeof message !== "object" || typeof message.req_id !== "string") {
      return;
    }
    const entry = pendingRpcs.get(message.req_id);
    if (!entry) {
      return;
    }
    pendingRpcs.delete(message.req_id);
    cancelTimeout(entry.timer);
    if (message.ok === true) {
      reconcileUploadedIconCacheAfterRpc(entry.rpc, entry.params, message.data);
      entry.resolve({ req_id: message.req_id, ok: true, data: message.data });
    } else {
      entry.resolve({
        req_id: message.req_id,
        ok: false,
        error:
          typeof message.error === "string" && message.error.length > 0
            ? message.error
            : "SwitchInput RPC failed",
      });
    }
  }

  function emitTuple(tuple, { force = false } = {}) {
    if (disposed) {
      return;
    }
    const normalized = {
      window_id: tuple.window_id,
      tab_id: tuple.tab_id ?? null,
      window_count: normalizeWindowCount(tuple.window_count),
      window_focused: Boolean(tuple.window_focused),
      page_focused: tuple.page_focused === undefined ? null : tuple.page_focused,
      host: tuple.host ?? null,
    };
    lastState = normalized;

    if (!activePort || !instanceId) {
      return;
    }
    if (!force && sameTuple(lastEmittedTuple, normalized)) {
      return;
    }
    const frame = {
      v: FRAME_VERSION,
      seq,
      ts: now(),
      instance_id: instanceId,
      window_id: normalized.window_id,
      tab_id: normalized.tab_id,
      window_count: normalized.window_count,
      window_focused: normalized.window_focused,
      page_focused: normalized.page_focused,
      host: normalized.host,
    };
    try {
      activePort.postMessage(frame);
      seq += 1;
      lastEmittedTuple = normalized;
    } catch {
      // Port closed between disconnect check and postMessage; onDisconnect handles retry.
    }
  }

  function emitWindowUnfocused() {
    clearBlurTimer();
    if (!lastState) {
      return;
    }
    emitTuple({
      window_id: lastState.window_id,
      tab_id: lastState.tab_id,
      window_count: normalWindowCount,
      window_focused: false,
      page_focused: lastState.page_focused,
      host: lastState.host,
    });
  }

  function scheduleReconnect() {
    if (disposed || permanentlyDisconnected || reconnectTimer !== null) {
      return;
    }
    const delayMs = reconnectBackoffMs[Math.min(backoffIndex, reconnectBackoffMs.length - 1)];
    if (backoffIndex < reconnectBackoffMs.length - 1) {
      backoffIndex += 1;
    }
    reconnectTimer = scheduleTimeout(() => {
      reconnectTimer = null;
      connectPort(true);
    }, delayMs);
  }

  function handleHostNotFound(message) {
    if (!preferredHostSeen && hostCandidateIndex + 1 < hostCandidates.length) {
      hostCandidateIndex += 1;
      hostName = hostCandidates[hostCandidateIndex];
      clearReconnectTimer();
      connectPort(true);
      if (activePort) {
        replayPendingRpcs(activePort);
        return true;
      }
      return false;
    }
    permanentlyDisconnected = true;
    clearReconnectTimer();
    if (!loggedPermanentDisconnect) {
      loggedPermanentDisconnect = true;
      logger.warn("SwitchInput native host not found; halting reconnects:", message);
    }
    return false;
  }

  function connectPort(isReconnect) {
    if (disposed || permanentlyDisconnected || activePort) {
      return;
    }
    if (!api?.runtime || typeof api.runtime.connectNative !== "function") {
      return;
    }
    let port;
    try {
      port = api.runtime.connectNative(hostName);
    } catch (error) {
      const message = String(error?.message || error || "");
      if (MISSING_NATIVE_HOST_PATTERN.test(message)) {
        handleHostNotFound(message);
        return;
      }
      scheduleReconnect();
      return;
    }
    activePort = port;
    uploadedIconByHost.clear();
    clearHealthyTimer();
    healthyTimer = scheduleTimeout(() => {
      healthyTimer = null;
      if (activePort === port && !disposed) {
        backoffIndex = 0;
        if (hostCandidateIndex === 0) {
          preferredHostSeen = true;
        }
      }
    }, healthyResetMs);

    if (port?.onMessage && typeof port.onMessage.addListener === "function") {
      port.onMessage.addListener((message) => {
        if (activePort === port) {
          handlePortMessage(message);
        }
      });
    }

    if (port?.onDisconnect && typeof port.onDisconnect.addListener === "function") {
      port.onDisconnect.addListener((disconnectedPort) => {
        const target = disconnectedPort || port;
        if (activePort !== port) {
          return;
        }
        clearHealthyTimer();
        const errorMessage = getDisconnectErrorMessage(api, target);
        activePort = null;
        if (MISSING_NATIVE_HOST_PATTERN.test(errorMessage)) {
          const fellBack = handleHostNotFound(errorMessage);
          if (!fellBack) {
            settleAllPendingRpcs("Disconnected from SwitchInput");
          }
          return;
        }
        settleAllPendingRpcs("Disconnected from SwitchInput");
        if (hostCandidateIndex === 0) {
          preferredHostSeen = true;
        }
        scheduleReconnect();
      });
    }

    if (lastState) {
      emitTuple(lastState, { force: true });
    }
  }

  async function sendRpc(rpc, params = {}, timeoutMs = RPC_TIMEOUT_MS) {
    if (disposed) {
      return { ok: false, error: "Disconnected from SwitchInput" };
    }
    if (typeof rpc !== "string" || rpc.length === 0) {
      return { ok: false, error: "Invalid RPC method" };
    }
    if (configReadyPromise && !configLoaded) {
      await configReadyPromise;
      if (disposed) {
        return { ok: false, error: "Disconnected from SwitchInput" };
      }
    }
    if (!activePort) {
      if (permanentlyDisconnected) {
        permanentlyDisconnected = false;
        loggedPermanentDisconnect = false;
        hostCandidateIndex = 0;
        hostName = hostCandidates[0];
        preferredHostSeen = false;
      }
      connectPort(true);
    }
    if (!activePort) {
      return { ok: false, error: "SwitchInput desktop is not running" };
    }
    const reqId = `r${rpcSeq}`;
    rpcSeq += 1;
    const port = activePort;
    const rpcParams = params && typeof params === "object" ? params : {};
    return new Promise((resolve) => {
      const timer = scheduleTimeout(() => {
        if (!pendingRpcs.has(reqId)) {
          return;
        }
        pendingRpcs.delete(reqId);
        resolve({ ok: false, error: "SwitchInput RPC timed out" });
      }, timeoutMs);
      pendingRpcs.set(reqId, { resolve, timer, rpc, params: rpcParams });
      try {
        port.postMessage({
          req_id: reqId,
          rpc,
          params: rpcParams,
        });
      } catch {
        pendingRpcs.delete(reqId);
        cancelTimeout(timer);
        resolve({ ok: false, error: "Disconnected from SwitchInput" });
      }
    });
  }

  async function getNormalWindows(populate = false) {
    if (!api?.windows || typeof api.windows.getAll !== "function") {
      return [];
    }
    try {
      const all = await api.windows.getAll({ windowTypes: ["normal"], populate });
      return Array.isArray(all) ? all.filter((win) => win && win.type === "normal") : [];
    } catch {
      return [];
    }
  }

  async function refreshNormalWindowCount() {
    const windows = await getNormalWindows(false);
    normalWindowCount = windows.length;
    return windows;
  }

  async function safeGetWindow(windowId) {
    if (!api?.windows || typeof api.windows.get !== "function") {
      return null;
    }
    try {
      return await api.windows.get(windowId, { populate: false });
    } catch {
      return null;
    }
  }

  async function safeGetTab(tabId) {
    if (!api?.tabs || typeof api.tabs.get !== "function") {
      return null;
    }
    try {
      return await api.tabs.get(tabId);
    } catch {
      return null;
    }
  }

  async function safeGetActiveTab(windowId) {
    if (!api?.tabs || typeof api.tabs.query !== "function") {
      return null;
    }
    try {
      const tabs = await api.tabs.query({ active: true, windowId });
      return Array.isArray(tabs) && tabs.length > 0 ? tabs[0] : null;
    } catch {
      return null;
    }
  }

  function queryTopFrameFocus(tabId) {
    return new Promise((resolve) => {
      if (!api?.tabs || typeof api.tabs.sendMessage !== "function") {
        resolve({ status: "error" });
        return;
      }
      let settled = false;
      const finish = (outcome) => {
        if (settled) {
          return;
        }
        settled = true;
        resolve(outcome);
      };
      try {
        const result = api.tabs.sendMessage(tabId, { type: "query_focus" }, { frameId: 0 });
        if (result && typeof result.then === "function") {
          result.then(
            (response) => {
              if (response && typeof response.page_focused === "boolean") {
                finish({ status: "ok", pageFocused: response.page_focused });
              } else {
                finish({ status: "error" });
              }
            },
            () => {
              finish({ status: "error" });
            }
          );
        } else if (result && typeof result.page_focused === "boolean") {
          finish({ status: "ok", pageFocused: result.page_focused });
        } else {
          finish({ status: "error" });
        }
      } catch {
        finish({ status: "error" });
      }
    });
  }

  function isCurrentActiveTab(windowId, tabId) {
    if (focusedNormalWindowId !== windowId) {
      return false;
    }
    return activeTabByWindow.get(windowId) === tabId;
  }

  function applyTopFrameFocus(windowId, tabId, host, pageFocused, opts = {}) {
    const { bypassDebounce = false, documentId = undefined, isIncognito = false } = opts;
    const tabState = getOrCreateTabState(tabStates, tabId);

    if (isIncognito || host === null) {
      clearBlurTimer();
      tabState.host = null;
      tabState.pageFocused = false;
      emitTuple({
        window_id: windowId,
        tab_id: tabId,
        window_count: normalWindowCount,
        window_focused: true,
        page_focused: false,
        host: null,
      });
      return;
    }

    if (documentId !== undefined && documentId !== null) {
      if (tabState.staleDocIds.includes(documentId)) {
        return;
      }
      if (tabState.documentId !== null && tabState.documentId !== documentId) {
        markDocStale(tabState, tabState.documentId);
      }
      tabState.documentId = documentId;
    }

    tabState.host = host;
    tabState.focusEpoch += 1;

    if (pageFocused === true) {
      clearBlurTimer();
      tabState.pageFocused = true;
      emitTuple({
        window_id: windowId,
        tab_id: tabId,
        window_count: normalWindowCount,
        window_focused: true,
        page_focused: true,
        host,
      });
      return;
    }

    if (pageFocused === false) {
      if (bypassDebounce) {
        clearBlurTimer();
        tabState.pageFocused = false;
        emitTuple({
          window_id: windowId,
          tab_id: tabId,
          window_count: normalWindowCount,
          window_focused: true,
          page_focused: false,
          host,
        });
        return;
      }
      const epochAtCheck = tabState.focusEpoch;
      const focusSeqAtCheck = focusChangeSeq;
      safeGetWindow(windowId).then((win) => {
        if (
          disposed ||
          tabState.focusEpoch !== epochAtCheck ||
          focusChangeSeq !== focusSeqAtCheck
        ) {
          return;
        }
        if (!win || !win.focused) {
          if (
            (focusedNormalWindowId !== null && focusedNormalWindowId !== windowId) ||
            activeTabByWindow.get(windowId) !== tabId
          ) {
            return;
          }
          clearBlurTimer();
          emitTuple({
            window_id: windowId,
            tab_id: tabId,
            window_count: normalWindowCount,
            window_focused: false,
            page_focused: tabState.pageFocused,
            host: tabState.host,
          });
          return;
        }
        if (win.type !== "normal") {
          return;
        }
        if (!isCurrentActiveTab(windowId, tabId)) {
          return;
        }
        if (blurTimer !== null && blurTarget?.windowId === windowId && blurTarget?.tabId === tabId) {
          return;
        }
        clearBlurTimer();
        blurTarget = { windowId, tabId };
        blurTimer = scheduleTimeout(() => {
          blurTimer = null;
          blurTarget = null;
          if (disposed || !isCurrentActiveTab(windowId, tabId)) {
            return;
          }
          if (tabState.focusEpoch !== epochAtCheck) {
            return;
          }
          tabState.pageFocused = false;
          emitTuple({
            window_id: windowId,
            tab_id: tabId,
            window_count: normalWindowCount,
            window_focused: true,
            page_focused: false,
            host: tabState.host,
          });
        }, blurDebounceMs);
      });
    }
  }

  async function maybeCacheActiveTabIcon(tab) {
    if (
      disposed ||
      !activePort ||
      permanentlyDisconnected ||
      !extractFaviconBase64 ||
      !tab ||
      tab.incognito
    ) {
      return;
    }
    const host = extractHostFromTab(tab);
    const tabUrl = getTabRawUrl(tab);
    const favIconUrl = typeof tab.favIconUrl === "string" ? tab.favIconUrl.trim() : "";
    if (!host || !favIconUrl) {
      return;
    }
    if (uploadedIconByHost.get(host) === favIconUrl) {
      rememberUploadedIcon(host, favIconUrl);
      return;
    }
    if (inFlightIconHosts.has(host)) {
      return;
    }
    inFlightIconHosts.add(host);
    try {
      const base64 = await extractFaviconBase64(host, tabUrl, favIconUrl);
      if (
        typeof base64 !== "string" ||
        base64.length === 0 ||
        disposed ||
        !activePort ||
        permanentlyDisconnected
      ) {
        return;
      }
      const res = await sendRpc("cache_site_icon", {
        host,
        png_base64: base64,
      });
      if (res?.ok) {
        rememberUploadedIcon(host, favIconUrl);
      }
    } catch {
      // Never let favicon caching block tab tracking or throw unhandled rejections.
    } finally {
      inFlightIconHosts.delete(host);
    }
  }

  function queryAndEmitForTab(windowId, tab, win) {
    const tabId = tab.id;
    const host = win.incognito ? null : getActiveHost(tab);
    const tabState = getOrCreateTabState(tabStates, tabId);
    const rawUrl = getTabRawUrl(tab);
    if (rawUrl !== undefined) {
      tabState.lastUrl = rawUrl;
    }
    tabState.host = host;

    if (win.incognito || host === null) {
      clearBlurTimer();
      tabState.pageFocused = false;
      emitTuple({
        window_id: windowId,
        tab_id: tabId,
        window_count: normalWindowCount,
        window_focused: true,
        page_focused: false,
        host: null,
      });
      return;
    }
    if (!tab.incognito) {
      void maybeCacheActiveTabIcon(tab);
    }

    const currentActivation = ++activationSeq;
    const epochAtQuery = tabState.focusEpoch;
    let timedOut = false;
    let settled = false;

    const timeoutTimer = scheduleTimeout(() => {
      activeQueryTimers.delete(timeoutTimer);
      if (settled || disposed || currentActivation !== activationSeq) {
        return;
      }
      if (!isCurrentActiveTab(windowId, tabId)) {
        return;
      }
      if (tabState.focusEpoch !== epochAtQuery) {
        return;
      }
      timedOut = true;
      tabState.pageFocused = null;
      emitTuple({
        window_id: windowId,
        tab_id: tabId,
        window_count: normalWindowCount,
        window_focused: true,
        page_focused: null,
        host: tabState.host,
      });
    }, tabQueryTimeoutMs);
    activeQueryTimers.add(timeoutTimer);

    queryTopFrameFocus(tabId).then((outcome) => {
      settled = true;
      cancelTimeout(timeoutTimer);
      activeQueryTimers.delete(timeoutTimer);
      if (disposed || currentActivation !== activationSeq) {
        return;
      }
      if (!isCurrentActiveTab(windowId, tabId)) {
        return;
      }
      if (tabState.focusEpoch !== epochAtQuery) {
        return;
      }
      if (outcome.status === "error") {
        applyTopFrameFocus(windowId, tabId, tabState.host, false, {
          bypassDebounce: true,
        });
        return;
      }
      if (timedOut) {
        applyTopFrameFocus(windowId, tabId, tabState.host, outcome.pageFocused);
        return;
      }
      clearBlurTimer();
      tabState.pageFocused = outcome.pageFocused;
      emitTuple({
        window_id: windowId,
        tab_id: tabId,
        window_count: normalWindowCount,
        window_focused: true,
        page_focused: outcome.pageFocused,
        host: tabState.host,
      });
    });
  }

  function handleRuntimeMessage(message, sender, sendResponse) {
    if (disposed || !message) {
      return;
    }
    const extensionOriginPrefix =
      typeof api?.runtime?.getURL === "function" ? api.runtime.getURL("") : null;
    const isOwnExtensionPage =
      Boolean(extensionOriginPrefix) &&
      typeof sender?.url === "string" &&
      sender.url.startsWith(extensionOriginPrefix);
    const isExtensionSender = !sender || !sender.tab || isOwnExtensionPage;
    if (isExtensionSender && message.type === "popup_get_state") {
      if (typeof sendResponse === "function") {
        sendResponse({
          connected: activePort !== null,
          active_host: lastState?.host ?? null,
        });
      }
      return false;
    }
    if (isExtensionSender && message.type === "popup_rpc") {
      const reply = (payload) => {
        if (typeof sendResponse === "function") {
          sendResponse(payload);
        }
      };
      sendRpc(message.rpc, message.params, message.timeoutMs).then(reply, (error) => {
        reply({
          ok: false,
          error: String(error?.message || error || "SwitchInput RPC failed"),
        });
      });
      return true;
    }
    if (!sender || !sender.tab || sender.tab.id == null) {
      return;
    }
    if (sender.documentLifecycle !== undefined && sender.documentLifecycle !== "active") {
      return;
    }
    const windowId = sender.tab.windowId;
    const tabId = sender.tab.id;
    if (!isCurrentActiveTab(windowId, tabId)) {
      return;
    }

    if (message.type === "frame_focus_hint") {
      if (typeof sender.frameId !== "number" || sender.frameId <= 0) {
        return;
      }
      const host = sender.tab.incognito ? null : getActiveHost(sender.tab);
      if (sender.tab.incognito || host === null) {
        return;
      }
      const tabState = getOrCreateTabState(tabStates, tabId);
      const epochAtQuery = tabState.focusEpoch;
      queryTopFrameFocus(tabId).then((outcome) => {
        if (disposed || !isCurrentActiveTab(windowId, tabId)) {
          return;
        }
        if (tabState.focusEpoch !== epochAtQuery) {
          return;
        }
        if (outcome.status === "error") {
          applyTopFrameFocus(windowId, tabId, tabState.host ?? host, false, {
            bypassDebounce: false,
          });
          return;
        }
        applyTopFrameFocus(windowId, tabId, tabState.host ?? host, outcome.pageFocused);
      });
      return;
    }

    if (message.type === "page_focus") {
      if (sender.frameId !== 0) {
        return;
      }
      if (typeof message.page_focused !== "boolean") {
        return;
      }
      const host = sender.tab.incognito ? null : getActiveHost(sender.tab);
      applyTopFrameFocus(windowId, tabId, host, message.page_focused, {
        documentId: sender.documentId,
        isIncognito: Boolean(sender.tab.incognito),
      });
    }
  }

  async function handleTabActivated(activeInfo) {
    if (disposed || !activeInfo || activeInfo.tabId == null || activeInfo.windowId == null) {
      return;
    }
    const { tabId, windowId } = activeInfo;
    activeTabByWindow.set(windowId, tabId);
    const epochBefore = getOrCreateTabState(tabStates, tabId).focusEpoch;

    const win = await safeGetWindow(windowId);
    if (disposed || !win || win.type !== "normal") {
      return;
    }
    if (focusedNormalWindowId !== windowId) {
      if (!win.focused) {
        return;
      }
      clearWindowNoneTimer();
      focusedNormalWindowId = windowId;
    }
    if (normalWindowCount === 0) {
      await refreshNormalWindowCount();
      if (disposed || focusedNormalWindowId !== windowId) {
        return;
      }
    }
    if (activeTabByWindow.get(windowId) !== tabId) {
      return;
    }
    clearBlurTimer();
    const tab = await safeGetTab(tabId);
    if (disposed || !tab || focusedNormalWindowId !== windowId) {
      return;
    }
    if (activeTabByWindow.get(windowId) !== tabId) {
      return;
    }
    if (getOrCreateTabState(tabStates, tabId).focusEpoch !== epochBefore) {
      return;
    }
    queryAndEmitForTab(windowId, tab, win);
  }

  function handleTabUpdated(tabId, changeInfo, tab) {
    if (disposed || tabId == null || !changeInfo) {
      return;
    }
    const tabState = getOrCreateTabState(tabStates, tabId);
    const prevUrl = tabState.lastUrl;
    const prevHost = tabState.host;
    const isIncognito = Boolean(tab?.incognito);
    const nextUrl = changeInfo.url ?? getTabRawUrl(tab);
    const nextHost = isIncognito
      ? null
      : nextUrl !== undefined
        ? extractHostFromUrl(nextUrl)
        : prevHost;
    const urlChanged =
      (changeInfo.url !== undefined && changeInfo.url !== prevUrl) ||
      (nextUrl !== undefined && nextUrl !== prevUrl) ||
      nextHost !== prevHost;

    if (changeInfo.status === "loading" && urlChanged) {
      if (tabState.documentId !== null) {
        markDocStale(tabState, tabState.documentId);
      }
      tabState.documentId = null;
      tabState.lastUrl = nextUrl;
      tabState.host = nextHost;
      tabState.pageFocused = isIncognito || nextHost === null ? false : null;
      tabState.focusEpoch += 1;

      const windowId = tab?.windowId;
      if (windowId != null && isCurrentActiveTab(windowId, tabId)) {
        clearBlurTimer();
        emitTuple({
          window_id: windowId,
          tab_id: tabId,
          window_count: normalWindowCount,
          window_focused: true,
          page_focused: tabState.pageFocused,
          host: tabState.host,
        });
      }
    } else if (changeInfo.url !== undefined || nextHost !== prevHost) {
      tabState.lastUrl = nextUrl;
      tabState.host = nextHost;
      if (isIncognito || nextHost === null) {
        tabState.pageFocused = false;
      }
      const windowId = tab?.windowId;
      if (windowId != null && isCurrentActiveTab(windowId, tabId)) {
        emitTuple({
          window_id: windowId,
          tab_id: tabId,
          window_count: normalWindowCount,
          window_focused: true,
          page_focused: tabState.pageFocused,
          host: tabState.host,
        });
      }
    }

    if (
      tab &&
      !isIncognito &&
      tab.windowId != null &&
      isCurrentActiveTab(tab.windowId, tabId) &&
      (changeInfo.favIconUrl || changeInfo.status === "complete")
    ) {
      const effectiveTab =
        typeof changeInfo.favIconUrl === "string" && changeInfo.favIconUrl !== tab.favIconUrl
          ? { ...tab, favIconUrl: changeInfo.favIconUrl }
          : tab;
      void maybeCacheActiveTabIcon(effectiveTab);
    }
  }

  function handleTabRemoved(tabId) {
    tabStates.delete(tabId);
    for (const [windowId, activeTabId] of activeTabByWindow.entries()) {
      if (activeTabId === tabId) {
        activeTabByWindow.delete(windowId);
      }
    }
    if (blurTarget?.tabId === tabId) {
      clearBlurTimer();
    }
  }

  function scheduleWindowNoneCoalesce() {
    clearWindowNoneTimer();
    const scheduledSeq = focusChangeSeq;
    windowNoneTimer = scheduleTimeout(() => {
      windowNoneTimer = null;
      if (disposed || scheduledSeq !== focusChangeSeq) {
        return;
      }
      focusedNormalWindowId = null;
      emitWindowUnfocused();
    }, windowNoneCoalesceMs);
  }

  async function handleWindowFocusChanged(windowId) {
    if (disposed) {
      return;
    }
    const currentSeq = ++focusChangeSeq;
    if (windowId === windowIdNone) {
      scheduleWindowNoneCoalesce();
      return;
    }

    const win = await safeGetWindow(windowId);
    if (disposed || currentSeq !== focusChangeSeq) {
      return;
    }
    if (!win || win.type !== "normal") {
      const normalWindows = await getNormalWindows(false);
      if (disposed || currentSeq !== focusChangeSeq) {
        return;
      }
      normalWindowCount = normalWindows.length;
      const stillFocused = normalWindows.find((item) => item.focused);
      if (!stillFocused) {
        scheduleWindowNoneCoalesce();
      }
      return;
    }

    clearWindowNoneTimer();
    clearBlurTimer();
    focusedNormalWindowId = win.id;
    await refreshNormalWindowCount();
    if (disposed || currentSeq !== focusChangeSeq) {
      return;
    }

    const activeTab = await safeGetActiveTab(win.id);
    if (disposed || currentSeq !== focusChangeSeq || !activeTab) {
      return;
    }
    activeTabByWindow.set(win.id, activeTab.id);
    const host = win.incognito ? null : getActiveHost(activeTab);
    const tabState = getOrCreateTabState(tabStates, activeTab.id);
    const rawUrl = getTabRawUrl(activeTab);
    if (rawUrl !== undefined) {
      tabState.lastUrl = rawUrl;
    }

    if (win.incognito || host === null) {
      tabState.host = null;
      tabState.pageFocused = false;
      emitTuple({
        window_id: win.id,
        tab_id: activeTab.id,
        window_count: normalWindowCount,
        window_focused: true,
        page_focused: false,
        host: null,
      });
      return;
    }

    queryAndEmitForTab(win.id, activeTab, win);
  }

  async function handleWindowCreated(win) {
    if (disposed || (win && win.type !== "normal")) {
      return;
    }
    await refreshNormalWindowCount();
    if (disposed || !lastState) {
      return;
    }
    emitTuple({
      ...lastState,
      window_count: normalWindowCount,
    });
  }

  async function handleWindowRemoved(windowId) {
    if (disposed) {
      return;
    }
    activeTabByWindow.delete(windowId);
    const normalWindows = await getNormalWindows(false);
    if (disposed) {
      return;
    }
    normalWindowCount = normalWindows.length;
    if (focusedNormalWindowId === windowId) {
      const replacement = normalWindows.find((item) => item.focused);
      if (replacement) {
        handleWindowFocusChanged(replacement.id);
      } else {
        scheduleWindowNoneCoalesce();
      }
      return;
    }
    if (lastState) {
      emitTuple({
        ...lastState,
        window_count: normalWindowCount,
      });
    }
  }

  async function loadStorageConfig() {
    let stored = {};
    if (api?.storage?.local && typeof api.storage.local.get === "function") {
      try {
        stored = (await api.storage.local.get([INSTANCE_ID_STORAGE_KEY, HOST_NAME_STORAGE_KEY])) || {};
      } catch {
        stored = {};
      }
    }
    if (typeof stored[INSTANCE_ID_STORAGE_KEY] === "string" && stored[INSTANCE_ID_STORAGE_KEY].length > 0) {
      instanceId = stored[INSTANCE_ID_STORAGE_KEY];
    } else {
      instanceId = randomId();
      if (api?.storage?.local && typeof api.storage.local.set === "function") {
        try {
          await api.storage.local.set({ [INSTANCE_ID_STORAGE_KEY]: instanceId });
        } catch {
          // Continue with in-memory instance_id if storage write fails.
        }
      }
    }
    const manifest =
      api?.runtime && typeof api.runtime.getManifest === "function" ? api.runtime.getManifest() : null;
    hostCandidates = resolveHostNameCandidates(manifest, stored[HOST_NAME_STORAGE_KEY]);
    hostCandidateIndex = 0;
    hostName = hostCandidates[0];
    preferredHostSeen = false;
    configLoaded = true;
  }

  async function start() {
    if (started || disposed) {
      return;
    }
    started = true;

    addEventListener(api?.runtime?.onMessage, handleRuntimeMessage);
    addEventListener(api?.tabs?.onActivated, handleTabActivated);
    addEventListener(api?.tabs?.onUpdated, handleTabUpdated);
    addEventListener(api?.tabs?.onRemoved, handleTabRemoved);
    addEventListener(api?.windows?.onFocusChanged, handleWindowFocusChanged);
    addEventListener(api?.windows?.onCreated, handleWindowCreated);
    addEventListener(api?.windows?.onRemoved, handleWindowRemoved);

    configReadyPromise = loadStorageConfig();
    await configReadyPromise;
    if (disposed) {
      return;
    }

    connectPort(false);

    if (focusChangeSeq > 0 || activationSeq > 0 || lastState !== null) {
      if (normalWindowCount === 0) {
        await refreshNormalWindowCount();
      }
      return;
    }

    const normalWindows = await getNormalWindows(true);
    if (disposed || focusChangeSeq > 0 || activationSeq > 0 || lastState !== null) {
      return;
    }
    normalWindowCount = normalWindows.length;
    const focused = normalWindows.find((item) => item.focused);
    if (!focused) {
      return;
    }
    focusedNormalWindowId = focused.id;
    const activeTab = Array.isArray(focused.tabs)
      ? focused.tabs.find((item) => item.active)
      : await safeGetActiveTab(focused.id);
    if (disposed || !activeTab || focusChangeSeq > 0 || activationSeq > 0 || lastState !== null) {
      return;
    }
    activeTabByWindow.set(focused.id, activeTab.id);
    queryAndEmitForTab(focused.id, activeTab, focused);
  }

  function dispose() {
    if (disposed) {
      return;
    }
    disposed = true;
    clearBlurTimer();
    clearWindowNoneTimer();
    clearReconnectTimer();
    clearHealthyTimer();
    settleAllPendingRpcs("Disconnected from SwitchInput");
    for (const timer of activeQueryTimers) {
      cancelTimeout(timer);
    }
    activeQueryTimers.clear();
    while (cleanups.length > 0) {
      const cleanup = cleanups.pop();
      cleanup();
    }
    if (activePort && typeof activePort.disconnect === "function") {
      try {
        activePort.disconnect();
      } catch {
        // Ignore disconnect errors on shutdown.
      }
    }
    activePort = null;
  }

  return {
    start,
    dispose,
    sendRpc,
    getState: () => ({
      hostName,
      instanceId,
      seq,
      normalWindowCount,
      focusedNormalWindowId,
      permanentlyDisconnected,
      connected: activePort !== null,
      lastState,
      lastEmittedTuple,
    }),
  };
}
